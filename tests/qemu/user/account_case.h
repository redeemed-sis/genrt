#pragma once

#include "syscall.h"
#include <grp.h>
#include <pwd.h>
#include <string.h>
#include <sys/stat.h>

#define ACCOUNT_CHECK(condition) do { if (!(condition)) return __LINE__; } while (0)

static int root_identity(void) {
    const char *login = getlogin();
    return getuid() == 0 && geteuid() == 0 && getgid() == 0 && getegid() == 0
        && login && !strcmp(login, "root");
}

static int accounts(void) {
    ACCOUNT_CHECK(root_identity());
    const char *paths[] = {"/etc/passwd", "/etc/group"};
    for (size_t i = 0; i < 2; i++) {
        struct stat st;
        const char *path = paths[i];
        ACCOUNT_CHECK(!stat(path, &st) && S_ISREG(st.st_mode)
                      && st.st_uid == getuid() && st.st_gid == getgid());
        ACCOUNT_CHECK(!access(path, R_OK) && !faccessat(AT_FDCWD, path, R_OK, AT_EACCESS));
        ACCOUNT_CHECK(access(path, W_OK) == -1 && errno == EROFS);
        ACCOUNT_CHECK(faccessat(AT_FDCWD, path, W_OK, AT_EACCESS) == -1 && errno == EROFS);
        ACCOUNT_CHECK(open(path, O_WRONLY) == -1 && errno == EROFS);
    }

    for (int i = 0; i <= OPEN_MAX; i++) {
        struct passwd *pw = getpwuid(getuid());
        ACCOUNT_CHECK(pw && !strcmp(pw->pw_name, "root") && pw->pw_gid == getgid()
                      && !strcmp(pw->pw_dir, "/") && !strcmp(pw->pw_shell, "/bin/shell"));
        pw = getpwnam("root");
        ACCOUNT_CHECK(pw && pw->pw_uid == getuid());
        struct group *gr = getgrgid(getgid());
        ACCOUNT_CHECK(gr && !strcmp(gr->gr_name, "root") && gr->gr_mem && !gr->gr_mem[0]);
        gr = getgrnam("root");
        ACCOUNT_CHECK(gr && gr->gr_gid == getgid());
    }

    errno = 0;
    ACCOUNT_CHECK(!getpwnam("nobody") && !errno);
    ACCOUNT_CHECK(!getpwuid(1) && !errno);
    ACCOUNT_CHECK(!getgrnam("nobody") && !errno);
    ACCOUNT_CHECK(!getgrgid(1) && !errno);
    _Alignas(char *) char buf[128];
    struct passwd pw, *result = &pw;
    ACCOUNT_CHECK(!getpwuid_r(1, &pw, buf, sizeof(buf), &result) && !result);
    // Neither a partial shell path nor a group without room for gr_mem is valid.
    struct group gr, *group = &gr;
    result = &pw;
    ACCOUNT_CHECK(getpwuid_r(0, &pw, buf, sizeof("root:x:0:0:root:/:/bin/"), &result)
                  == ERANGE && !result);
    ACCOUNT_CHECK(getgrgid_r(0, &gr, buf, sizeof("root:x:0:\n"), &group)
                  == ERANGE && !group);
    // A real database open failure is not a missing account.
    for (int fd = 3; fd < OPEN_MAX; fd++) ACCOUNT_CHECK(dup(0) == fd);
    result = &pw;
    ACCOUNT_CHECK(getpwuid_r(0, &pw, buf, sizeof(buf), &result) == EMFILE && !result);
    errno = 0;
    ACCOUNT_CHECK(!getpwuid(0) && errno == EMFILE);
    errno = 0;
    ACCOUNT_CHECK(!getgrnam("root") && errno == EMFILE);
    for (int fd = 3; fd < OPEN_MAX; fd++) ACCOUNT_CHECK(!close(fd));

    pid_t pid = fork();
    ACCOUNT_CHECK(pid >= 0);
    if (!pid) {
        if (!root_identity()) _exit(1);
        char *argv[] = {"api-case", "accounts-after-exec", NULL};
        char *envp[] = {"LOGNAME=nobody", NULL};
        execve("/.__genrt_test__/bin/api-case", argv, envp);
        _exit(2);
    }
    int status;
    ACCOUNT_CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && !WEXITSTATUS(status));
    return 0;
}

#undef ACCOUNT_CHECK
