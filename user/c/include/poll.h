#pragma once

typedef unsigned long nfds_t;

struct pollfd {
    int fd;
    short events;
    short revents;
};

#define POLLIN   0x01
#define POLLOUT  0x04
#define POLLERR  0x08
#define POLLHUP  0x10
#define POLLNVAL 0x20

/* timeout in ms: negative waits indefinitely, zero only observes. */
int poll(struct pollfd *fds, nfds_t nfds, int timeout);
