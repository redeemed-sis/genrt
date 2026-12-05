#include <sys/stat.h>
#include "path_command.h"

static int create_dir(const char *path) { return mkdir(path, 0777); }

int main(int argc, char **argv) {
    return path_command("mkdir", argc, argv, create_dir);
}
