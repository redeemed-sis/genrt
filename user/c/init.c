#include <stdio.h>
#include <stdlib.h>
#include <syscall.h>
#include <sys/mount.h>

#include "mount_table.h"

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
    if (mount_filesystems()) return 1;
    char *argv[] = {"shell", NULL};
    execve("/bin/shell", argv, environ);
    dprintf(2, "init: exec /bin/shell failed (%d)\n", -errno);
    return 1;
}
