#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <syscall.h>
#include <sys/mount.h>

#include "mount_table.h"

static int load_hostname(void) {
    int fd = open("/etc/hostname", O_RDONLY);
    if (fd < 0) return errno == ENOENT ? 0 : -errno;

    /* Leave room for CRLF and one extra byte to detect overlong input. */
    char name[HOST_NAME_MAX + 3];
    size_t len = 0;
    int error = 0;
    while (len < sizeof(name)) {
        ssize_t n = read(fd, name + len, sizeof(name) - len);
        if (n < 0) { error = -errno; break; }
        if (!n) break;
        len += (size_t)n;
    }
    if (close(fd) < 0 && !error) error = -errno;
    if (error) return error;
    if (len && name[len - 1] == '\n') {
        len--;
        if (len && name[len - 1] == '\r') len--;
    }
    if (!len || len > HOST_NAME_MAX || memchr(name, '\n', len) || memchr(name, '\r', len))
        return -EINVAL;
    return sethostname(name, len) < 0 ? -errno : 0;
}

static int mount_filesystems(void) {
    unsigned line;
    int fd = open(FSTAB_PATH, O_RDONLY);
    if (fd < 0 && errno != ENOENT) {
        dprintf(2, "init: open /etc/fstab failed (%d)\n", -errno);
        return 1;
    }
    if (fd < 0) return 0;
    struct mount_table config;
    int error = mount_table_read(&config, fd, 1, &line);
    if (error) {
        dprintf(2, "init: /etc/fstab:%u invalid or unreadable (%d)\n", line, error);
        return 1;
    }
    for (unsigned i = 0; i < config.count; i++) {
        const struct mount_entry *entry = &config.entries[i];
        if (entry->noauto) continue;
        int result = mount(entry->source, entry->target, entry->type, entry->flags, NULL);
        if (result < 0) {
            dprintf(2, "init: warning: /etc/fstab:%u mount %s on %s failed (%d)\n",
                    entry->line, entry->source, entry->target, result);
        }
    }
    free(config.text);
    return 0;
}

int main(void) {
    /* Supply boot defaults here, not in CRT startup: env -i must stay empty. */
    if (setenv("PATH", "/bin", 0) || setenv("HOME", "/", 0) ||
        setenv("USER", "root", 0) || setenv("LOGNAME", "root", 0)) {
        dprintf(2, "init: setting environment failed (%d)\n", -errno);
        return 1;
    }
    int error = load_hostname();
    if (error) dprintf(2, "init: warning: /etc/hostname failed (%d)\n", error);
    if (mount_filesystems()) return 1;
    char *argv[] = {"shell", NULL};
    execve("/bin/shell", argv, environ);
    dprintf(2, "init: exec /bin/shell failed (%d)\n", -errno);
    return 1;
}
