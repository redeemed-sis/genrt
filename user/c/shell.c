#include "syscall.h"
#include <dirent.h>
#include <limits.h>
#include <sys/utsname.h>
#include <genrt/errno.h>
#include <unistd.h>
#include <stdio.h>
#include <string.h>
#include "file_io.h"
#include "shell_input.h"
#include "shell_command.h"

struct shell_workspace {
    struct shell_command command;
    struct shell_completion completion;
    char path[sizeof("/bin/") + GENRT_NAME_MAX];
    _Alignas(8) char buffer[FILE_IO_SIZE];
    char prompt[128];
    size_t prompt_length;
};

static const char *const builtins[] = {"cd", "exit"};
static struct shell_input input;
static unsigned terminal_columns = 80;
static int terminal_query;
static unsigned terminal_rows = 24;
static size_t view_start;
static struct shell_workspace *work;

static int shell_init(void) {
    work = calloc(1, sizeof(*work));
    if (!work) return 0;
    if (shell_input_init(&input)) return 1;
    free(work);
    return 0;
}

static void shell_destroy(void) {
    shell_input_destroy(&input);
    free(work->command.argv);
    free(work);
}

/* Only bare names need a constructed path. Explicit paths stay in line. */
static const char *bin_path(const char *name) {
    size_t length = strlen(name);
    if (length > GENRT_NAME_MAX) return NULL;
    memcpy(work->path, "/bin/", 5);
    memcpy(work->path + 5, name, length + 1);
    return work->path;
}

static int is_builtin(const char *name) {
    for (size_t i = 0; i < sizeof(builtins) / sizeof(builtins[0]); i++) {
        if (strcmp(name, builtins[i]) == 0) return 1;
    }
    return 0;
}

/* readdir supplies kind but not mode. This readonly runtime executes
 * static ELF images, so omit directories and non-ET_EXEC files. Inspect only
 * ELF identification/type, not architecture-specific registers or machine IDs;
 * execve remains responsible for validating the complete image. */
static int is_command_image(const char *name) {
    enum { ELF_IDENT_SIZE = 16, ELF_TYPE_BYTES = 2, ELF_DATA = 5,
           ELF_LITTLE_ENDIAN = 1, ELF_BIG_ENDIAN = 2, ELF_EXEC = 2 };
    unsigned char header[ELF_IDENT_SIZE + ELF_TYPE_BYTES];
    const char *path = bin_path(name);
    if (!path) return 0;
    int fd = open(path, O_RDONLY);
    if (fd < 0) return 0;
    size_t used = 0;
    while (used < sizeof(header)) {
        ssize_t count = read(fd, header + used, sizeof(header) - used);
        if (count <= 0) break;
        used += (size_t)count;
    }
    close(fd);
    if (used != sizeof(header) || memcmp(header, "\177ELF", 4) != 0) return 0;
    if (header[ELF_DATA] == ELF_LITTLE_ENDIAN) {
        return header[ELF_IDENT_SIZE] == ELF_EXEC && header[ELF_IDENT_SIZE + 1] == 0;
    }
    return header[ELF_DATA] == ELF_BIG_ENDIAN && header[ELF_IDENT_SIZE] == 0
        && header[ELF_IDENT_SIZE + 1] == ELF_EXEC;
}

/* Stream entries without a candidate-count cap. Bare commands retain builtin
 * precedence and ELF filtering; paths use directory kind, never stat or ELF.
 * At most one directory and one candidate-image fd are open; none escape. */
static int scan_completion(const struct shell_completion *completion,
                           struct shell_matches *matches,
                           void (*visit)(const char *name, int directory)) {
    if (completion->commands) {
        for (size_t i = 0; i < sizeof(builtins) / sizeof(builtins[0]); i++) {
            if (shell_completion_add(matches, &input, completion, builtins[i], 0) && visit) {
                visit(builtins[i], 0);
            }
        }
    }
    DIR *dir = opendir(completion->commands ? "/bin" : completion->directory);
    if (!dir) return completion->commands ? 0 : -1;
    int result = 0;
    for (;;) {
        errno = 0;
        struct dirent *entry = readdir(dir);
        if (!entry) {
            if (errno) result = -1;
            break;
        }
        const char *name = entry->d_name;
        size_t length = strlen(name);
        int directory = entry->d_type == DT_DIR;
        int usable = length != 0 && length <= GENRT_NAME_MAX
            && (directory || entry->d_type == DT_REG)
            && strcmp(name, ".") != 0 && strcmp(name, "..") != 0;
        for (size_t i = 0; usable && i < length; i++) {
            if (!shell_name_byte((unsigned char)name[i])) usable = 0;
        }
        if (usable && completion->commands) {
            usable = !directory && !is_builtin(name)
                && strncmp(name, completion->prefix, strlen(completion->prefix)) == 0
                && is_command_image(name);
        }
        if (usable && shell_completion_add(matches, &input, completion, name, directory)
            && visit) {
            visit(name, directory);
        }
    }
    if (closedir(dir) < 0) result = -1;
    return result;
}

/* One printable byte per cell. Never replay control bytes from names on the TTY. */
static void update_prompt(void) {
    char host[HOST_NAME_MAX + 1];
    const char *login = getlogin();
    if (gethostname(host, sizeof(host)) < 0) strcpy(host, "?");
    const char *dir = getcwd(work->buffer, sizeof(work->buffer));
    int n = snprintf(work->prompt, sizeof(work->prompt), "%s@%s:%s# ",
                     login ? login : "?", host, dir ? dir : "?");
    if (n < 0 || (size_t)n >= sizeof(work->prompt) || (unsigned)n >= terminal_columns) {
        strcpy(work->prompt, "# ");
    }
    for (char *p = work->prompt; *p; p++)
        if (*p < ' ' || *p > '~') *p = '?';
    work->prompt_length = strlen(work->prompt);
}

/* Keep the prompt and cursor on screen even for a multi-screen command. */
static size_t view_capacity(void) {
    size_t cells = (size_t)terminal_rows * terminal_columns;
    size_t reserved = work->prompt_length + 1;
    return cells > reserved ? cells - reserved : 1;
}

static void draw_through(size_t end) {
    char saved = input.line[end];
    input.line[end] = '\0';
    printf("%s%s", work->prompt, input.line + view_start);
    input.line[end] = saved;
}

static void redraw_input(void) {
    size_t capacity = view_capacity();
    if (input.length <= capacity) view_start = 0;
    else if (input.cursor < view_start || input.cursor > view_start + capacity) {
        view_start = input.cursor > capacity / 2 ? input.cursor - capacity / 2 : 0;
    }
    size_t end = input.length;
    if (end > view_start + capacity) end = view_start + capacity;

    // Reserve wrapped rows before drawing, then save the possibly scrolled
    // origin again. A saved screen coordinate alone does not track scrolling.
    size_t rows = (work->prompt_length + end - view_start) / terminal_columns;
    printf("\033[u");
    for (size_t row = 0; row < rows; row++) printf("\n");
    if (rows) printf("\033[%zuA", rows);
    printf("\r\033[s\033[J");
    draw_through(end);
    if (input.cursor != end) {
        printf("\033[u");
        draw_through(input.cursor);
    }
}

static void show_prompt(void) {
    update_prompt();
    view_start = 0;
    printf("\r\033[s");
    redraw_input();
}

static void finish_input(void) {
    if (input.length > view_start + view_capacity()) {
        size_t cursor = input.cursor;
        input.cursor = input.length;
        redraw_input();
        input.cursor = cursor;
    } else if (input.cursor != input.length) {
        printf("\033[u");
        draw_through(input.length);
    }
    printf("\n");
}

static void show_candidate(const char *name, int directory) {
    printf("%s%s  ", name, directory ? "/" : "");
}

static void complete_input(void) {
    struct shell_completion *completion = &work->completion;
    if (!shell_input_completion(&input, completion)) return;
    struct shell_matches matches = {0};
    if (scan_completion(completion, &matches, NULL) != 0) return;
    if (shell_input_complete(&input, completion, &matches)) {
        redraw_input();
    } else if (matches.count > 1) {
        finish_input();
        struct shell_matches displayed = {0};
        scan_completion(completion, &displayed, show_candidate);
        printf("\n");
        show_prompt();
    }
}

static void print_file(const char *path) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        dprintf(STDERR_FILENO, "%s: %s\n", path, strerror(errno));
        return;
    }

    if (copy_to_stdout(fd, work->buffer) != 0) dprintf(STDERR_FILENO, "%s: %s\n", path, strerror(errno));
    close(fd);
}

static void run_command(char *line) {
    struct shell_command *command = &work->command;
    enum shell_parse_result parsed = shell_parse(line, command);
    int argc = command->argc;
    char **argv = command->argv;

    if (parsed != SHELL_PARSE_OK) {
        dprintf(STDERR_FILENO, "%s", parsed == SHELL_PARSE_NO_MEMORY
                ? "shell: out of memory\n" : "redirection: malformed or unsupported syntax\n");
        return;
    }
    if (argc == 0) {
        return;
    }
    int print_path = argv[0][0] == '/' && argc == 1 && strncmp(argv[0], "/bin/", 5) != 0;
    if (command->output && (is_builtin(argv[0]) || print_path)) {
        dprintf(STDERR_FILENO, "%s", "redirection: unsupported for built-in command\n");
        return;
    }
    if (strcmp(argv[0], "exit") == 0) {
        exit(0);
    }
    if (strcmp(argv[0], "cd") == 0) {
        if (argc > 2) {
            printf("%s", "cd: usage\n");
            return;
        }
        const char *target = argc == 1 ? "/" : argv[1];
        if (chdir(target) < 0) {
            dprintf(STDERR_FILENO, "cd: %s: %s\n", target, strerror(errno));
        }
        return;
    }

    if (print_path) {
        print_file(argv[0]);
        return;
    }

    const char *path = strchr(argv[0], '/') ? argv[0] : bin_path(argv[0]);
    if (!path || strlen(path) > GENRT_PATH_MAX) {
        printf("%s", "command path too long\n");
        return;
    }

    if (fflush(stdout) != 0) return;
    pid_t pid = fork();
    if (pid < 0) {
        dprintf(STDERR_FILENO, "fork: %s\n", strerror(errno));
        return;
    }
    if (pid == 0) {
        if (command->output) {
            int flags = O_WRONLY | O_CREAT | (command->append ? O_APPEND : O_TRUNC);
            int fd = open(command->output, flags, 0666);
            if (fd < 0) {
                dprintf(STDERR_FILENO, "%s: %s\n", command->output, strerror(errno));
                _exit(126);
            }
            int result = dup2(fd, STDOUT_FILENO);
            int error = errno;
            if (fd != STDOUT_FILENO) close(fd);
            if (result < 0) {
                dprintf(STDERR_FILENO, "redirection: %s\n", strerror(error));
                _exit(126);
            }
        }
        execve(path, argv, environ);
        dprintf(STDERR_FILENO, "%s: %s\n", argv[0], strerror(errno));
        _exit(127);
    }

    int status = 0;
    pid_t waited = waitpid(pid, &status, 0);
    if (waited < 0) {
        dprintf(STDERR_FILENO, "waitpid: %s\n", strerror(errno));
        return;
    }
    if (WIFSIGNALED(status)) {
        printf("%s", "command aborted\n");
    } else if (!WIFEXITED(status)) {
        printf("%s", "command faulted\n");
    }
}

int main(int argc, char **argv) {
    (void)argc;
    (void)argv;

    if (!shell_init()) {
        dprintf(STDERR_FILENO, "shell: out of memory\n");
        return 1;
    }
    if (isatty(STDIN_FILENO) && isatty(STDOUT_FILENO)) {
        puts("\n"
             "                          __\n"
             "   ____ ____  ____  _____/ /_   ___\n"
             "  / __ `/ _ \\/ __ \\/ ___/ __/  |   |\n"
             " / /_/ /  __/ / / / /  / /     |   |\n"
             " \\__, /\\___/_/ /_/_/   \\_______|   |___\n"
             "/____/");
        struct utsname system;
        if (uname(&system) == 0)
            printf("%s %s (%s)\n\n", system.sysname, system.release, system.machine);
    }

    // A raw UART needs no TTY ioctl. Standard ANSI terminals report the
    // clamped bottom-right position; headless/nonresponding peers use 80 cols.
    terminal_query = 1;
    printf("\033[s\033[999;999H\033[6n\033[u");

    for (;;) {
        shell_input_reset(&input);
        show_prompt();

        for (;;) {
            if (fflush(stdout) != 0) return 1;
            char ch;
            ssize_t n = read(STDIN_FILENO, &ch, 1);
            if (n < 0) {
                dprintf(STDERR_FILENO, "shell: read: %s\n", strerror(errno));
                shell_destroy();
                return 1;
            }
            if (n == 0) {
                continue;
            }

            enum shell_input_action action = shell_input_feed(&input, (unsigned char)ch);
            if (action == SHELL_INPUT_GEOMETRY) {
                if (terminal_query) {
                    terminal_columns = input.terminal_columns;
                    terminal_rows = input.terminal_rows;
                    terminal_query = 0;
                    update_prompt();
                    redraw_input();
                }
                continue;
            }
            if (action != SHELL_INPUT_NONE) terminal_query = 0;
            if (action == SHELL_INPUT_SUBMIT) {
                finish_input();
                break;
            }
            if (action == SHELL_INPUT_APPEND) {
                if (input.length > view_start + view_capacity()
                    || (work->prompt_length + input.length - view_start) % terminal_columns == 0) redraw_input();
                else write(STDOUT_FILENO, &ch, 1);
            } else if (action == SHELL_INPUT_ERASE) {
                redraw_input();
            } else if (action == SHELL_INPUT_REDRAW) {
                redraw_input();
            } else if (action == SHELL_INPUT_COMPLETE) {
                complete_input();
            }
        }

        if (input.overflow) {
            dprintf(STDERR_FILENO, "%s", input.overflow == SHELL_LINE_NO_MEMORY
                    ? "shell: out of memory\n" : "line too long\n");
            continue;
        }
        if (input.length == 0) {
            continue;
        }
        shell_input_remember(&input);
        run_command(input.line);
    }
}
