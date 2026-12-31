/* Both testfs instances are live until unmount-rollback. */
static int copy_command(const char *path, char **args, int expected) {
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        execve(path, args, NULL);
        _exit(126);
    }
    int status;
    CHECK(waitpid(pid, &status, 0) == pid);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != expected) {
        for (char **arg = args; *arg; arg++) fprintf(stderr, "%s ", *arg);
        fprintf(stderr, "status=%d expected exit=%d\n", status, expected);
        return 1;
    }
    return 0;
}

#define RUN_COPY(code, cmd, ...) \
    CHECK(copy_command("/bin/" cmd, (char *[]){cmd, __VA_ARGS__, NULL}, code) == 0)

static int preserved_file(const char *path) {
    struct stat st;
    CHECK(lstat(path, &st) == 0 && S_ISREG(st.st_mode));
    CHECK((st.st_mode & 0777) == 0675 && st.st_uid == 0 && st.st_gid == 0);
    CHECK(st.st_atime == 123 && st.st_atim.tv_nsec == 456);
    CHECK(st.st_mtime == 789 && st.st_mtim.tv_nsec == 987654321);
    return contents(path, "copy payload\n");
}

static int sbase_copy(void) {
    struct stat before, after;
    const struct timespec times[] = {{123, 456}, {789, 987654321}};
    CHECK(put(A "/input", "copy payload\n") == 0 && chmod(A "/input", 0675) == 0);
    CHECK(utimensat(AT_FDCWD, A "/input", times, 0) == 0);
    RUN_COPY(0, "cp", A "/input", A "/plain");
    CHECK(contents(A "/plain", "copy payload\n") == 0 && stat(A "/plain", &before) == 0);
    RUN_COPY(0, "mv", A "/plain", A "/renamed");
    CHECK(FAILS(lstat(A "/plain", &after), ENOENT) && stat(A "/renamed", &after) == 0);
    CHECK(after.st_ino == before.st_ino && contents(A "/renamed", "copy payload\n") == 0);
    RUN_COPY(0, "cp", "-p", A "/input", A "/preserved");
    CHECK(preserved_file(A "/preserved") == 0);
    CHECK(FAILS(rename(A "/input", B "/moved"), EXDEV));
    RUN_COPY(0, "mv", A "/input", B "/moved");
    CHECK(FAILS(lstat(A "/input", &after), ENOENT) && preserved_file(B "/moved") == 0);

    RUN_COPY(1, "cp", A "/input", A "/absent");
    RUN_COPY(1, "mv", A "/input", A "/absent");
    CHECK(FAILS(lstat(A "/absent", &after), ENOENT));
    RUN_COPY(1, "cp", A "/preserved", "/readonly-copy");
    RUN_COPY(1, "mv", A "/preserved", "/readonly-copy");
    CHECK(FAILS(lstat("/readonly-copy", &after), ENOENT) && preserved_file(A "/preserved") == 0);

    CHECK(FAILS(open(B "/open-error", O_WRONLY), EIO));
    RUN_COPY(1, "mv", A "/preserved", B "/open-error");
    CHECK(preserved_file(A "/preserved") == 0);
    /* B/sub accepts new files but rejects updates to its own attributes. */
    CHECK(FAILS(chmod(B "/sub", 0755), ENOTSUP));
    CHECK(mkdir(A "/from", 0755) == 0 && mkdir(A "/from/sub", 0755) == 0);
    CHECK(put(A "/from/sub/proof", "retained") == 0);
    RUN_COPY(1, "mv", A "/from/sub", B);
    CHECK(contents(B "/sub/proof", "retained") == 0);
    CHECK(contents(A "/from/sub/proof", "retained") == 0);
    return 0;
}

static int sbase_links(void) {
    char link[16];
    struct stat st;
    dev_t disk = makedev(259, 12345);
    CHECK(mkdir(A "/tree", 0755) == 0 && put(A "/tree/file", "data") == 0);
    CHECK(symlink("file", A "/tree/ref") == 0 && symlink("tree", A "/alias") == 0);
    RUN_COPY(0, "cp", "-RP", A "/alias", B "/physical");
    CHECK(readlink(B "/physical", link, sizeof(link)) == 4 && !memcmp(link, "tree", 4));
    RUN_COPY(0, "cp", "-RH", A "/alias", B "/operand");
    CHECK(readlink(B "/operand/ref", link, sizeof(link)) == 4 && !memcmp(link, "file", 4));
    CHECK(contents(B "/operand/ref", "data") == 0);
    RUN_COPY(0, "cp", "-RL", A "/alias", B "/logical");
    CHECK(lstat(B "/logical/ref", &st) == 0 && S_ISREG(st.st_mode));
    CHECK(contents(B "/logical/ref", "data") == 0);
    CHECK(symlink(".", A "/tree/loop") == 0);
    RUN_COPY(1, "cp", "-RL", A "/tree", B "/cycle");
    CHECK(FAILS(lstat(B "/cycle/loop", &st), ENOENT));
    CHECK(fchmodat(AT_FDCWD, A "/tree/ref", 0700, AT_SYMLINK_NOFOLLOW) == 0);
    CHECK(mknod(A "/tree/disk", S_IFBLK | 0600, disk) == 0);
    CHECK(symlink("missing", A "/tree/dangling") == 0);
    RUN_COPY(0, "cp", "-a", A "/tree", B "/archive");
    CHECK(lstat(B "/archive/ref", &st) == 0 && S_ISLNK(st.st_mode) && (st.st_mode & 0777) == 0700);
    CHECK(contents(B "/archive/ref", "data") == 0);
    CHECK(readlink(B "/archive/dangling", link, sizeof(link)) == 7 && !memcmp(link, "missing", 7));
    CHECK(stat(B "/archive/disk", &st) == 0 && S_ISBLK(st.st_mode) && st.st_rdev == disk);
    return 0;
}

static int sbase_depth(void) {
    /* Exactly 24 open directories, then one beyond the copy walk budget. */
    enum { levels = 24 };
    char path[levels * 2 + sizeof("./leaf")] = ".";
    struct stat st;
    struct stats before, after;
    CHECK(stats(&before) == 0);
    CHECK(mkdir(A "/deep", 0755) == 0 && chdir(A "/deep") == 0);
    for (int i = 1; i < levels; i++) {
        strcat(path, "/d");
        CHECK(mkdir(path, 0755) == 0);
    }
    size_t end = strlen(path);
    strcat(path, "/leaf");
    CHECK(put(path, "bottom") == 0);
    RUN_COPY(0, "find", A "/deep", "-name", "leaf", "-exec", "/bin/cp", "{}", B "/found", ";");
    CHECK(contents(B "/found", "bottom") == 0);
    RUN_COPY(0, "cp", "-R", A "/deep", B "/deep");
    CHECK(chdir(B "/deep") == 0 && contents(path, "bottom") == 0 && chdir("/") == 0);
    RUN_COPY(0, "mv", B "/deep", A "/twin");
    CHECK(FAILS(lstat(B "/deep", &st), ENOENT));
    CHECK(chdir(A "/twin") == 0 && contents(path, "bottom") == 0);
    strcpy(path + end, "/d");
    CHECK(mkdir(path, 0755) == 0);
    strcat(path, "/leaf");
    CHECK(put(path, "too deep") == 0 && chdir("/") == 0);
    RUN_COPY(1, "cp", "-R", A "/twin", B "/limit");
    RUN_COPY(1, "mv", A "/twin", B "/over");
    CHECK(chdir(A "/twin") == 0 && contents(path, "too deep") == 0);
    strcpy(path + end, "/leaf");
    CHECK(contents(path, "bottom") == 0);
    CHECK(stats(&after) == 0 && after.live == before.live);
    return 0;
}

#undef RUN_COPY
