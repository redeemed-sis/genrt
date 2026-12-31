#include <errno.h>
#include <limits.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Picolibc's execvp passes environ here. Search the caller's PATH even
 * when execvpe supplies a different environment for the new image. */
int execvpe(const char *file, char *const argv[], char *const envp[]) {
    if (!*file) {
        errno = ENOENT;
        return -1;
    }
    if (strchr(file, '/')) return execve(file, argv, envp);

    size_t name = strlen(file);
    if (name > NAME_MAX) {
        errno = ENAMETOOLONG;
        return -1;
    }
    const char *path = getenv("PATH");
    if (!path) path = "/bin";

    char *candidate = malloc(PATH_MAX);
    if (!candidate) return -1;
    int error = ENOENT;
    for (;;) {
        size_t dir = strcspn(path, ":");
        size_t prefix = dir + (dir && path[dir - 1] != '/');
        if (prefix + name < PATH_MAX) {
            /* An explicitly empty component denotes the current directory. */
            memcpy(candidate, path, dir);
            if (prefix != dir) candidate[dir] = '/';
            memcpy(candidate + prefix, file, name + 1);
            execve(candidate, argv, envp);
            if (errno == EACCES) error = EACCES;
            else if (errno != ENOENT && errno != ENOTDIR && errno != ENAMETOOLONG) {
                error = errno;
                break;
            }
        }
        if (!path[dir]) break;
        path += dir + 1;
    }
    free(candidate);
    errno = error;
    return -1;
}

/* Picolibc 1.8.12 declares execlp but omits it from the CMake archive. */
int execlp(const char *file, const char *arg, ...) {
    va_list ap;
    size_t count = 0;
    va_start(ap, arg);
    for (const char *p = arg; p; p = va_arg(ap, char *)) {
        /* Even an empty argument needs its pointer and a NUL. */
        if (++count > ARG_MAX / (sizeof(char *) + 1)) {
            va_end(ap);
            errno = E2BIG;
            return -1;
        }
    }
    va_end(ap);

    char **argv = malloc((count + 1) * sizeof(*argv));
    if (!argv) return -1;
    argv[0] = (char *)arg;
    va_start(ap, arg);
    for (size_t i = 1; i < count; i++) argv[i] = va_arg(ap, char *);
    va_end(ap);
    argv[count] = NULL;
    execvp(file, argv);
    int error = errno;
    free(argv);
    errno = error;
    return -1;
}
