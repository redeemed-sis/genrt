#include <stdarg.h>
#include <genrt/errno.h>
#define main init_program_main
#include "../../user/c/init.c"
#undef main

#define CHECK(condition) do { if (!(condition)) return __LINE__; } while (0)

static const char *input;
static const char *hostname_file;
static size_t host_position;
static char hostname[HOST_NAME_MAX + 1];
static size_t input_len, position;
static int opened, read_error, mounts, fail_mount, executed, closed;
static char mounted[2][64];
static unsigned warnings;
static int stderr_only;
static char warning_text[2][256];

int init_test_open(const char *path, int flags) {
    (void)flags;
    if (!strcmp(path, "/etc/hostname")) {
        if (hostname_file) return 4;
        errno = ENOENT;
        return -1;
    }
    if (strcmp(path, "/etc/fstab") != 0 || opened < 0) {
        errno = opened < 0 ? -opened : ENOENT;
        return -1;
    }
    return opened;
}
ssize_t init_test_read(int fd, void *output, size_t length) {
    if (fd == 4) {
        size_t left = strlen(hostname_file) - host_position;
        if (length > left) length = left;
        if (length > 7) length = 7;
        memcpy(output, hostname_file + host_position, length);
        host_position += length;
        return (ssize_t)length;
    }
    if (read_error) { errno = EIO; return -1; }
    if (length > input_len - position) length = input_len - position;
    if (length > 7) length = 7;
    memcpy(output, input + position, length);
    position += length;
    return (ssize_t)length;
}
int init_test_close(int fd) { (void)fd; closed++; return 0; }
int init_test_sethostname(const char *name, size_t len) {
    if (len > HOST_NAME_MAX || !len) { errno = EINVAL; return -1; }
    memcpy(hostname, name, len);
    hostname[len] = 0;
    return 0;
}
int init_test_execve(const char *path, char *const argv[], char *const envp[]) {
    (void)envp;
    if (strcmp(path, "/bin/shell") || strcmp(argv[0], "shell") || argv[1]) return -22;
    executed++;
    errno = ENOENT;
    return -1;
}
int init_test_dprintf(int fd, const char *format, ...) {
    stderr_only &= fd == 2;
    if (strncmp(format, "init: warning:", 14) == 0) {
        if (warnings < 2) {
            va_list args;
            va_start(args, format);
            vsnprintf(warning_text[warnings], sizeof(warning_text[0]), format, args);
            va_end(args);
        }
        warnings++;
    }
    return 0;
}
long genrt_syscall5(long nr, long source, long target, long type, long flags, long data) {
    if (nr != SYS_MOUNT || !source || !type || (flags != 0 && flags != MS_RDONLY)) return -22;
    if (data && (strcmp((char *)type, "tmpfs") || strcmp((char *)data, "size=8192"))) return -22;
    if (mounts < 2) snprintf(mounted[mounts], sizeof(mounted[0]), "%s", (char *)target);
    unsigned attempt = (unsigned)mounts++;
    return fail_mount & (1u << attempt) ? -GENRT_EIO : 0;
}

static void reset(const char *contents) {
    hostname_file = NULL;
    hostname[0] = 0;
    host_position = 0;
    input = contents;
    input_len = strlen(contents);
    position = 0;
    opened = 3;
    read_error = mounts = fail_mount = executed = closed = 0;
    warnings = 0;
    stderr_only = 1;
}

static int parse(const char *input) {
    char text[FSTAB_BYTES_MAX + 1];
    struct mount_table table = {.text = text};
    unsigned line;
    size_t length = strlen(input);
    memcpy(text, input, length + 1);
    return mount_table_parse(&table, length, 1, &line);
}

static int snapshot(void) {
    char *text = malloc(MOUNTS_BYTES_MAX + 1);
    CHECK(text);
    char *out = text;
    for (unsigned i = 0; i < MOUNTS_ENTRIES_MAX; i++) {
        *out++ = '/';
        *out++ = (char)('a' + i);
        for (unsigned j = 2; j < GENRT_PATH_MAX; j++, out += 4) memcpy(out, "\\134", 4);
        *out++ = ' ';
        *out++ = '/';
        *out++ = (char)('A' + i);
        for (unsigned j = 2; j < GENRT_PATH_MAX; j++, out += 4) memcpy(out, "\\040", 4);
        memcpy(out, " vfat ro 0 0\n", 13);
        out += 13;
    }
    *out = 0;
    reset(text);
    struct mount_table table;
    unsigned line;
    CHECK(mount_table_read(&table, 3, 0, &line) == 0 && closed == 1);
    CHECK(table.count == MOUNTS_ENTRIES_MAX);
    const struct mount_entry *match;
    for (unsigned i = 0; i < table.count; i++) {
        const struct mount_entry *entry = &table.entries[i];
        CHECK(strlen(entry->source) == GENRT_PATH_MAX && entry->source[2] == '\\');
        CHECK(strlen(entry->target) == GENRT_PATH_MAX && entry->target[2] == ' ');
        CHECK(mount_table_find(&table, entry->source, &match) == 0 && match == entry);
    }
    free(table.text);
    free(text);

    reset("initramfs / ramfs ro 0 0\n/dev/test /a vfat rw 0 0\n"
          "/dev/test /b vfat ro 0 0");
    CHECK(mount_table_read(&table, 3, 0, &line) == 0 && table.count == 3);
    CHECK(mount_table_find(&table, "/dev/test", &match) == -EBUSY);
    CHECK(mount_table_find(&table, "/b", &match) == 0 && !strcmp(match->options, "ro"));
    free(table.text);
    return 0;
}

int main(void) {
    reset("");
    hostname_file = "raspberrypi-3b";
    CHECK(init_program_main() == 1 && executed && !warnings && closed == 2
          && !strcmp(hostname, hostname_file));
    reset("");
    hostname_file = "first\nsecond\n";
    CHECK(init_program_main() == 1 && executed && !hostname[0] && warnings == 1 && stderr_only);
    reset("# comments\n/dev/disk0p1 /mnt/my\\040disk vfat defaults,rw 0 00\n"
          "/dev/disk0p2 /mnt/unused fat32 ro,noauto 0 0\n"
          "/dev/disk1p3 /mnt/my\\040disk/DATA fat32 ro 0 0\n");
    CHECK(init_program_main() == 1 && mounts == 2 && executed == 1 && closed == 1);
    CHECK(strcmp(mounted[0], "/mnt/my disk") == 0 && strcmp(mounted[1], "/mnt/my disk/DATA") == 0);
    reset(""); opened = -GENRT_ENOENT;
    CHECK(init_program_main() == 1 && executed == 1 && mounts == 0 && closed == 0);
    reset("");
    CHECK(init_program_main() == 1 && executed == 1 && mounts == 0 && closed == 1);
    reset("/dev/disk0p1 /mnt/disk vfat rw 0 0\ninvalid\n");
    CHECK(init_program_main() == 1 && mounts == 0 && executed == 0);
    reset("tmpfs /tmp tmpfs size=8192,rw 0 0\n/dev/disk0p1 /mnt/disk vfat ro 0 0\n");
    fail_mount = 1;
    CHECK(init_program_main() == 1 && mounts == 2 && executed && stderr_only && warnings == 1);
    CHECK(strstr(warning_text[0], "tmpfs on /tmp") && !strcmp(mounted[1], "/mnt/disk"));
    for (int failures = 1; failures <= 3; failures++) {
        reset("/dev/disk0p1 /mnt/disk vfat rw 0 0\n/dev/disk0p2 /mnt/disk/DATA vfat rw 0 0\n");
        fail_mount = failures;
        CHECK(init_program_main() == 1 && mounts == 2 && executed == 1 && closed == 1);
        CHECK(warnings == (failures == 3 ? 2u : 1u) && stderr_only);
        CHECK(strcmp(mounted[0], "/mnt/disk") == 0 && strcmp(mounted[1], "/mnt/disk/DATA") == 0);
        if (failures & 1)
            CHECK(strstr(warning_text[0], "/etc/fstab:1: /dev/disk0p1 on /mnt/disk: "));
        if (failures & 2)
            CHECK(strstr(warning_text[warnings - 1], "/etc/fstab:2: /dev/disk0p2 on /mnt/disk/DATA: "));
        for (unsigned i = 0; i < warnings; i++) CHECK(strstr(warning_text[i], strerror(EIO)));
    }
    reset(""); read_error = 1;
    CHECK(init_program_main() == 1 && closed == 1 && executed == 0);
    /* Sources are VFS paths. Only the kernel can recognize two aliases. */
    CHECK(parse("/dev/controller /a vfat rw 0 0\n/dev/./controller /b vfat ro 0 0") == 0);
    CHECK(parse("/dev/disk32p5 /a vfat rw 0 0") == 0);
    const char *bad[] = {
        "tmpfs /tmp vfat rw 0 0", "/dev/disk0p1 /tmp tmpfs rw 0 0",
        "tmpfs /tmp tmpfs size=0 0 0", "tmpfs /tmp tmpfs size=1G 0 0",
        "/dev/disk0p1 /a vfat size=8192 0 0",
        "/dev/disk0p1 /a ext4 rw 0 0", "/dev/disk0p1 /a vfat rw 0 1",
        "/dev/disk0p1 /a vfat unknown 0 0", "/dev/disk0p1 relative vfat rw 0 0",
        "relative /a vfat rw 0 0", "/dev/disk0p1 /a\\400 vfat rw 0 0"
    };
    for (unsigned i = 0; i < sizeof(bad) / sizeof(bad[0]); i++) CHECK(parse(bad[i]) < 0);
    static char large[FSTAB_BYTES_MAX + 2];
    memset(large, ' ', FSTAB_BYTES_MAX + 1);
    large[FSTAB_BYTES_MAX + 1] = 0;
    reset(large);
    CHECK(init_program_main() == 1 && executed == 0 && mounts == 0);
    char rows[2048] = {0};
    for (unsigned i = 0; i < 17; i++) {
        size_t used = strlen(rows);
        snprintf(rows + used, sizeof(rows) - used, "/dev/disk%up1 /mnt/d%u vfat noauto 0 0\n", i, i);
    }
    CHECK(parse(rows) == -GENRT_EOVERFLOW);
    return snapshot();
}
