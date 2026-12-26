#include <stdint.h>
#include <fcntl.h>
/* Manual Pi fixture, uploaded to DATA; never part of a production image. */
#include <unistd.h>
#include "syscall.h"

int main(int argc, char **argv) {
    if (argc != 3 || sched_setforkaffinity(3) != 0) return 2;
    int log = open(argv[2], O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (log < 0) return 3;
    int pid = fork();
    if (!pid) {
        if (dup2(log, 1) != 1 || close(log) || sleep(5)) _exit(4);
        char *args[] = {"rtbench", "-p", "15000", "-n", "10000", "-o", "300", 0};
        execve("/bin/rtbench", args, 0);
        _exit(5);
    }
    close(log);
    if (pid < 0) return 6;
    int receiver = fork();
    if (!receiver) {
        char *args[] = {"recv", argv[1], 0};
        execve("/bin/recv", args, 0);
        _exit(7);
    }
    int a, b;
    if (waitpid(pid, &a, 0) != pid || receiver < 0 ||
        waitpid(receiver, &b, 0) != receiver) return 8;
    return a || b;
}
