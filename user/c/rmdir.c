#include "path_command.h"

int main(int argc, char **argv) {
    return path_command("rmdir", argc, argv, rmdir);
}
