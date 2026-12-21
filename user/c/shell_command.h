#pragma once

#include <string.h>
#include "shell_input.h"

struct shell_command {
    char **argv;
    size_t capacity;
    const char *output;
    int append;
    int argc;
};

enum shell_parse_result {
    SHELL_PARSE_OK,
    SHELL_PARSE_NO_MEMORY,
    SHELL_PARSE_SYNTAX,
};

/* History already owns its copy. Tokenize the line in place and reuse the
 * pointer table across commands. Reject errors before opening a redirect. */
static enum shell_parse_result shell_parse(char *source, struct shell_command *command) {
    command->argc = 0;
    command->output = NULL;
    command->append = 0;
    int destination = 0;
    while (*source) {
        while (*source == ' ' || *source == '\t') source++;
        if (!*source) break;
        if (*source != '>') {
            char *word = source;
            int digits = 1;
            while (*source && *source != ' ' && *source != '\t' && *source != '>') {
                if (strchr("<|&;\"'\\", *source)) return SHELL_PARSE_SYNTAX;
                if (*source < '0' || *source > '9') digits = 0;
                source++;
            }
            if (digits && *source == '>') return SHELL_PARSE_SYNTAX; // No fd redirects.
            if (destination) {
                command->output = word;
                destination = 0;
            } else {
                if ((size_t)command->argc + 1 >= command->capacity) {
                    size_t capacity = command->capacity ? command->capacity * 2 : 8;
                    char **argv = realloc(command->argv, capacity * sizeof(*argv));
                    if (!argv) return SHELL_PARSE_NO_MEMORY;
                    command->argv = argv;
                    command->capacity = capacity;
                }
                command->argv[command->argc++] = word;
                command->argv[command->argc] = NULL;
            }
            if (!*source) break;
            if (*source != '>') {
                *source++ = '\0';
                continue;
            }
        }
        if (destination || command->output || !command->argc) return SHELL_PARSE_SYNTAX;
        *source++ = '\0';
        if (*source == '>') { command->append = 1; source++; }
        destination = 1;
    }
    return destination ? SHELL_PARSE_SYNTAX : SHELL_PARSE_OK;
}
