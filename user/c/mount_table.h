#pragma once

#include <genrt/limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>

#define FSTAB_PATH "/etc/fstab"
#define MOUNTS_PATH "/proc/mounts"
#define FSTAB_BYTES_MAX 16384u
#define FSTAB_ENTRIES_MAX 16u
#define MOUNTS_ENTRIES_MAX (FSTAB_ENTRIES_MAX + 3u)
/* Two fully octal-escaped paths, plus type, options and record delimiters. */
#define MOUNTS_BYTES_MAX (MOUNTS_ENTRIES_MAX * (8u * GENRT_PATH_MAX + 128u))

struct mount_entry {
    char *source, *target, *type, *options;
    unsigned long flags;
    size_t size;
    unsigned line;
    int noauto;
};

struct mount_table {
    char *text;
    unsigned count;
    struct mount_entry entries[MOUNTS_ENTRIES_MAX];
};

static inline int mount_space(unsigned char c) {
    return c == ' ' || c == '\t' || c == '\r' || c == '\v' || c == '\f';
}

/* Split before decoding so escaped whitespace remains inside one field. */
static inline int mount_decode(char *field) {
    char *out = field;
    while (*field) {
        unsigned value = (unsigned char)*field++;
        if (value == '\\') {
            value = 0;
            for (unsigned i = 0; i < 3; i++) {
                if (*field < '0' || *field > '7') return -EINVAL;
                value = value * 8 + (unsigned)(*field++ - '0');
            }
        }
        if (!value || value > 255) return -EINVAL;
        *out++ = (char)value;
    }
    *out = 0;
    return 0;
}

static inline int mount_option_is(const char *option, size_t length, const char *key) {
    return length == strlen(key) && !memcmp(option, key, length);
}

static inline int mount_options(struct mount_entry *entry, int fstab) {
    const char *option = entry->options;
    int size_seen = 0;
    for (;;) {
        const char *comma = strchr(option, ',');
        size_t length = comma ? (size_t)(comma - option) : strlen(option);
        if (mount_option_is(option, length, "ro")) entry->flags = MS_RDONLY;
        else if (mount_option_is(option, length, "rw")) entry->flags = 0;
        else if (fstab && mount_option_is(option, length, "noauto")) entry->noauto = 1;
        else if (!strcmp(entry->type, "tmpfs") && length > 5 && !memcmp(option, "size=", 5)) {
            if (size_seen) return -EINVAL;
            size_seen = 1;
            entry->size = 0;
            for (size_t i = 5; i < length; i++) {
                unsigned digit = (unsigned)(option[i] - '0');
                if (digit > 9 || entry->size > (SIZE_MAX - digit) / 10) return -EINVAL;
                entry->size = entry->size * 10 + digit;
            }
            if (!entry->size) return -EINVAL;
        } else if (!mount_option_is(option, length, "defaults")) return -EINVAL;
        if (!comma) return 0;
        option = comma + 1;
    }
}

static inline int mount_fat_type(const char *type) {
    return !strcmp(type, "vfat") || !strcmp(type, "fat32");
}

/* Entries borrow fields from the caller-owned text until it is freed. */
static inline int mount_table_parse(struct mount_table *table, size_t length,
                                    int fstab, unsigned *line) {
    table->count = 0;
    *line = 0;
    if (length > (fstab ? FSTAB_BYTES_MAX : MOUNTS_BYTES_MAX)) return -EOVERFLOW;
    if (memchr(table->text, 0, length)) return -EINVAL;
    table->text[length] = 0;
    char *cursor = table->text;
    while (*cursor) {
        char *next = strchr(cursor, '\n');
        if (next) *next++ = 0;
        ++*line;
        char *fields[6];
        unsigned n = 0;
        while (*cursor) {
            while (mount_space((unsigned char)*cursor)) cursor++;
            if (!*cursor || (fstab && *cursor == '#')) break;
            if (n == 6) return -EINVAL;
            fields[n++] = cursor;
            while (*cursor && !mount_space((unsigned char)*cursor)) cursor++;
            if (*cursor) *cursor++ = 0;
        }
        if (n) {
            if (n != 6) return -EINVAL;
            if (table->count == (fstab ? FSTAB_ENTRIES_MAX : MOUNTS_ENTRIES_MAX))
                return -EOVERFLOW;
            for (unsigned i = 0; i < 6; i++)
                if (mount_decode(fields[i])) return -EINVAL;
            struct mount_entry *entry = &table->entries[table->count];
            *entry = (struct mount_entry){
                .source = fields[0], .target = fields[1], .type = fields[2],
                .options = fields[3], .line = *line
            };
            /* Renaming an ancestor may lengthen an existing mount path
             * beyond the syscall input limit. It must still be listable. */
            if (entry->target[0] != '/') return -EINVAL;
            int tmpfs = !strcmp(entry->type, "tmpfs");
            if (fstab) {
                if (!tmpfs && !mount_fat_type(entry->type)) return -ENOTSUP;
                if ((tmpfs ? strcmp(entry->source, "tmpfs") : entry->source[0] != '/')
                    || strlen(entry->source) > GENRT_PATH_MAX || strlen(entry->target) > GENRT_PATH_MAX)
                    return -EINVAL;
            }
            if ((fstab || tmpfs || mount_fat_type(entry->type)) && mount_options(entry, fstab))
                return -EINVAL;
            for (unsigned i = 4; i < 6; i++)
                for (const char *p = fields[i]; *p; p++)
                    if (*p != '0') return -EINVAL;
            table->count++;
        }
        if (!next) break;
        cursor = next;
    }
    return 0;
}

/* Consume and close one open file. Reads are bounded independently of st_size. */
static inline int mount_table_read(struct mount_table *table, int fd, int fstab,
                                   unsigned *line) {
    size_t max = fstab ? FSTAB_BYTES_MAX : MOUNTS_BYTES_MAX;
    size_t used = 0, capacity = 0;
    char *text = NULL;
    int error = 0;
    *line = 0;
    for (;;) {
        if (used == capacity && capacity < max) {
            size_t grown = capacity ? capacity * 2 : 4096;
            if (grown > max) grown = max;
            char *buffer = realloc(text, grown + 1);
            if (!buffer) { error = -ENOMEM; break; }
            text = buffer;
            capacity = grown;
        }
        char extra;
        size_t available = capacity - used;
        if (available > 4096) available = 4096;
        ssize_t done = read(fd, available ? text + used : &extra, available ? available : 1);
        if (done < 0) { error = -errno; break; }
        if (!done) break;
        if ((size_t)done > available) { error = -EOVERFLOW; break; }
        used += (size_t)done;
    }
    if (close(fd) < 0 && !error) error = -errno;
    if (!error) {
        table->text = text;
        error = mount_table_parse(table, used, fstab, line);
    }
    if (error) {
        free(text);
        table->text = NULL;
    }
    return error;
}

/* One literal match across sources and targets, or a negative lookup error. */
static inline int mount_table_find(const struct mount_table *table, const char *path,
                                   const struct mount_entry **match) {
    *match = NULL;
    for (unsigned i = 0; i < table->count; i++) {
        const struct mount_entry *entry = &table->entries[i];
        if (strcmp(path, entry->source) && strcmp(path, entry->target)) continue;
        if (*match) return -EBUSY;
        *match = entry;
    }
    return *match ? 0 : -ENOENT;
}
