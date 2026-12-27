#include "mount_command.h"
#include <sys/stat.h>

static int mount_one(const char *source, const char *target, const char *type,
                     unsigned long flags) {
    int result = mount(source, target, type, flags, NULL);
    if (result < 0) {
        dprintf(2, "mount: %s on %s: %s\n", source, target, mount_error(result));
        return 1;
    }
    return 0;
}

static int mount_list(const char *type) {
    struct mount_table active;
    if (mount_load("mount", MOUNTS_PATH, 0, &active)) return 1;
    int status = 0;
    for (unsigned i = 0; i < active.count; i++) {
        const struct mount_entry *entry = &active.entries[i];
        if (type && strcmp(entry->type, type)) continue;
        if (printf("%s on %s type %s (%s)\n", entry->source, entry->target,
                   entry->type, entry->options) < 0) {
            status = 1;
            break;
        }
    }
    if (fflush(stdout) == EOF) status = 1;
    if (status) dprintf(2, "mount: cannot write mount list\n");
    free(active.text);
    return status;
}

static int same_object(const char *a, const char *b) {
    if (!strcmp(a, b)) return 1;
    struct stat left, right;
    return !stat(a, &left) && !stat(b, &right)
        && left.st_dev == right.st_dev && left.st_ino == right.st_ino;
}

static int same_mount(const struct mount_entry *a, const struct mount_entry *b) {
    return (!strcmp(a->type, b->type) || (mount_fat_type(a->type) && mount_fat_type(b->type)))
        && same_object(a->source, b->source) && same_object(a->target, b->target);
}

static int mount_all(const struct mount_table *config, const char *type) {
    struct mount_table active;
    if (!config->count) return 0;
    if (mount_load("mount", MOUNTS_PATH, 0, &active)) return 1;
    int applied[FSTAB_ENTRIES_MAX] = {0};
    int status = 0;
    for (unsigned i = 0; i < config->count; i++) {
        const struct mount_entry *entry = &config->entries[i];
        if (entry->noauto || (type && strcmp(entry->type, type))) continue;
        int satisfied = 0;
        for (unsigned j = 0; !satisfied && j < active.count; j++) {
            const struct mount_entry *current = &active.entries[j];
            unsigned long flags = 0;
            if (same_mount(entry, current)
                && !mount_options(current->options, &flags, NULL)
                && flags == entry->flags) satisfied = 1;
        }
        for (unsigned j = 0; !satisfied && j < i; j++)
            if (applied[j] && same_mount(entry, &config->entries[j])
                && entry->flags == config->entries[j].flags) satisfied = 1;
        if (!satisfied) {
            int failed = mount_one(entry->source, entry->target, entry->type, entry->flags);
            applied[i] = !failed;
            status |= failed;
        }
    }
    free(active.text);
    return status;
}

int main(int argc, char **argv) {
    const char *type = NULL, *options = NULL;
    unsigned long flags = 0;
    int all = 0, option;
    opterr = 0;
    while ((option = getopt(argc, argv, "at:o:")) != -1) {
        if (option == 'a' && !all) all = 1;
        else if (option == 't' && !type && *optarg) type = optarg;
        else if (option == 'o' && !options) options = optarg;
        else goto usage;
    }
    int operands = argc - optind;
    if (operands > 2 || (all && (operands || options))
        || (!operands && options) || (operands == 2 && !type)) goto usage;
    if (options && mount_options(options, &flags, NULL)) {
        dprintf(2, "mount: invalid options: %s\n", options);
        return 2;
    }
    if (!all && !operands) return mount_list(type);
    if (operands == 2) return mount_one(argv[optind], argv[optind + 1], type, flags);

    struct mount_table config;
    if (mount_load("mount", FSTAB_PATH, 1, &config)) return 1;
    int status = 1;
    if (all) {
        status = mount_all(&config, type);
    } else {
        const char *path = argv[optind];
        const struct mount_entry *entry;
        int found = mount_table_find(&config, path, &entry);
        if (found)
            dprintf(2, "mount: %s: %s in %s\n", path,
                    found == -ENOENT ? "not found" : "ambiguous match", FSTAB_PATH);
        else
            status = mount_one(entry->source, entry->target, type ? type : entry->type,
                               options ? flags : entry->flags);
    }
    free(config.text);
    return status;

usage:
    dprintf(2, "usage: mount [-t TYPE] | mount -a [-t TYPE]\n"
               "       mount [-t TYPE] [-o OPTIONS] SOURCE_OR_TARGET\n"
               "       mount -t TYPE [-o OPTIONS] SOURCE TARGET\n");
    return 2;
}
