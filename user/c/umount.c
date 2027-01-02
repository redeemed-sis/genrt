#include "mount_command.h"

int main(int argc, char **argv) {
    int end = argc > 1 && !strcmp(argv[1], "--") ? 2 : 1;
    if (argc != end + 1 || (end == 1 && argv[end][0] == '-')) {
        dprintf(2, "usage: umount TARGET_OR_DEVICE\n");
        return 2;
    }
    const char *operand = argv[end];
    struct mount_table active;
    if (mount_load("umount", MOUNTS_PATH, 0, &active)) return 1;
    const struct mount_entry *entry;
    int found = mount_table_find(&active, operand, &entry);
    int result = 1;
    if (found == -EBUSY) {
        dprintf(2, "umount: %s: ambiguous mount\n", operand);
    } else if (!found && !strcmp(operand, entry->source) && !strcmp(entry->type, "tmpfs")) {
        dprintf(2, "umount: tmpfs: specify the mountpoint\n");
    } else {
        /* Let the kernel resolve mountpoint spellings not present in the table. */
        int raw = found == 0 && !strcmp(operand, entry->source)
            ? genrt_umount_source(entry->target, entry->source) : umount(operand);
        if (raw < 0) dprintf(2, "umount: %s: %s\n", operand, mount_error(raw));
        else result = 0;
    }
    free(active.text);
    return result;
}
