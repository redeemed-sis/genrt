/* Four CPUs, independent streams on two mounts. No UART traffic is required. */
static int poll_case(void) {
    struct timespec start, end;
    CHECK(poll(NULL, 0, 0) == 0 && clock_gettime(CLOCK_MONOTONIC, &start) == 0);
    CHECK(poll(NULL, 0, 2) == 0 && clock_gettime(CLOCK_MONOTONIC, &end) == 0);
    CHECK((end.tv_sec - start.tv_sec) * 1000000000L + end.tv_nsec - start.tv_nsec >= 2000000);
    CHECK(FAILS(poll(NULL, 33, 0), EINVAL) && FAILS(poll(BAD, 1, -1), EFAULT));
    CHECK(genrt_syscall3(SYS_POLL, 0, 0, 1L << 32) == -GENRT_EINVAL);
    CHECK(genrt_syscall3(SYS_POLL, 0, -1, 0) == -GENRT_EINVAL);

    int control = open(A "/stream-control", O_WRONLY);
    int second = open(B "/stream-control", O_WRONLY);
    CHECK(control >= 0 && second >= 0);
    CHECK(FAILS(open(A "/stream", O_RDWR | O_NONBLOCK), EAGAIN));
    CHECK(write(control, "enable", 6) == 6 && write(second, "enable", 6) == 6);
    int fd = openat(AT_FDCWD, A "/stream", O_RDWR | O_CLOEXEC | O_NONBLOCK);
    int other = open(B "/stream", O_RDWR | O_NONBLOCK);
    int independent = open(A "/stream", O_RDONLY);
    int alias = dup(fd);
    CHECK(fd >= 0 && other >= 0 && independent >= 0 && alias >= 0 && dup2(fd, 25) == 25);
    CHECK(fcntl(fd, F_GETFL) == (O_RDWR | O_NONBLOCK) && fcntl(fd, F_GETFD) == FD_CLOEXEC);
    CHECK(fcntl(alias, F_SETFL, O_WRONLY) == 0 && fcntl(25, F_GETFL) == O_RDWR);
    CHECK(FAILS(fcntl(alias, F_SETFL, O_CREAT), EINVAL) && FAILS(fcntl(-1, F_GETFL), EBADF));
    CHECK(fcntl(25, F_SETFL, O_NONBLOCK) == 0 && fcntl(alias, F_GETFL) == (O_RDWR | O_NONBLOCK));
    char buf[8];
    CHECK(FAILS(read(fd, buf, sizeof(buf)), EAGAIN) && FAILS(write(fd, "1", 1), EAGAIN));
    struct pollfd entries[] = {
        {other, POLLIN, 7}, {fd, POLLIN, 7}, {fd, POLLOUT, 7}, {alias, POLLIN | POLLOUT, 7},
        {25, 0, 7}, {-1, POLLIN, 7}
    };
    CHECK(poll(entries, 6, 0) == 0);
    for (int i = 0; i < 6; ++i) CHECK(!entries[i].revents);
    CHECK(poll(entries, 6, 1) == 0 && write(control, "idle", 4) == 4);
    CHECK(sched_setforkaffinity(1) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(fcntl(alias, F_SETFL, O_NONBLOCK | O_APPEND) == 0);
        /* A pulse only succeeds once both queues have a subscription.
         * Force a spurious wake, then race re-registration with real I/O. */
        for (int round = 0; round < 2; ++round) {
            unsigned tries = 0;
            while (write(control, "pulse", 5) != 5) {
                CHECK(errno == EAGAIN && ++tries < 1000 && !usleep(1000));
            }
        }
        CHECK(write(control, "supply", 6) == 6);
        return 0;
    }
    CHECK(poll(entries, 6, -1) == 3 && !entries[0].revents && entries[1].revents == POLLIN
          && entries[2].revents == POLLOUT && entries[3].revents == (POLLIN | POLLOUT)
          && !entries[4].revents && !entries[5].revents);
    CHECK(wait_ok(child) == 0 && fcntl(fd, F_GETFL) == (O_RDWR | O_APPEND | O_NONBLOCK));
    CHECK(fcntl(independent, F_GETFL) == O_RDONLY && fcntl(fd, F_GETFD) == FD_CLOEXEC
          && !fcntl(25, F_GETFD) && !fcntl(alias, F_GETFD));
    CHECK(FAILS(read(fd, BAD, 3), EFAULT) && read(alias, buf, 1) == 1 && buf[0] == 'a');
    CHECK(write(fd, "long", 4) == 2 && FAILS(write(alias, "!", 1), EAGAIN));
    CHECK(poll(entries, 6, 0) == 2 && entries[1].revents == POLLIN && !entries[2].revents);
    CHECK(read(fd, buf, sizeof(buf)) == 2 && !memcmp(buf, "bc", 2));
    CHECK(FAILS(read(fd, buf, 1), EAGAIN));

    struct pollfd repeated[32];
    for (int i = 0; i < 32; ++i) repeated[i] = (struct pollfd){fd, POLLIN, 1};
    for (int i = 0; i < 16; ++i) CHECK(poll(repeated, 32, 1) == 0);
    CHECK(write(control, "idle", 4) == 4 && write(second, "idle", 4) == 4);
    child = fork();
    CHECK(child >= 0);
    if (!child) {
        unsigned tries = 0;
        while (write(second, "defer", 5) != 5) {
            CHECK(errno == EAGAIN && ++tries < 1000 && !usleep(1000));
        }
        return 0;
    }
    /* No wake after publication: a timeout must perform a final scan. */
    CHECK(poll(entries, 6, 1000) == 1 && entries[0].revents == POLLIN && !wait_ok(child));
    CHECK(write(second, "idle", 4) == 4);
    CHECK(write(second, "error", 5) == 5 && write(control, "hangup", 6) == 6);
    entries[0].events = 0;
    CHECK(poll(entries, 6, 0) == 5 && entries[0].revents == POLLERR
          && entries[4].revents == POLLHUP && !entries[5].revents);
    CHECK(read(fd, buf, 1) == 0 && FAILS(read(other, buf, 1), EIO));
    CHECK(close(fd) == 0 && close(25) == 0 && close(alias) == 0 && close(other) == 0);
    CHECK(close(independent) == 0 && close(control) == 0 && close(second) == 0);

    int file = open(A "/flags", O_RDWR | O_CREAT | O_TRUNC, 0600);
    CHECK(file >= 0 && write(file, "a", 1) == 1 && !lseek(file, 0, SEEK_SET));
    CHECK(!fcntl(file, F_SETFL, O_APPEND | O_NONBLOCK) && write(file, "b", 1) == 1);
    CHECK(!lseek(file, 0, SEEK_SET) && !fcntl(file, F_SETFL, 0) && write(file, "c", 1) == 1);
    CHECK(close(file) == 0 && contents(A "/flags", "cb") == 0);
    return 0;
}
