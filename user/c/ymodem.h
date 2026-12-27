/* Single-file YMODEM-CRC. Protocol bytes never use the text console. */
#pragma once

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <time.h>

enum {
    YM_SOH = 1, YM_STX = 2, YM_EOT = 4, YM_ACK = 6, YM_NAK = 21,
    YM_CAN = 24, YM_PAD = 26, YM_CRC = 'C', YM_SHORT = 128, YM_LONG = 1024,
    YM_TRIES = 12, YM_LIMIT = 64 * 1024 * 1024,
    YM_READ_MS = 3000, YM_WRITE_MS = 1000, YM_OPEN_MS = 1000,
    YM_UART_MAJOR = 4
};

struct ym_packet {
    uint8_t bytes[3 + YM_LONG + 2];
};

static inline uint16_t ym_crc(const uint8_t *p, size_t n) {
    uint16_t crc = 0;
    while (n--) {
        crc ^= (uint16_t)*p++ << 8;
        for (unsigned bit = 0; bit < 8; ++bit)
            crc = (crc << 1) ^ ((crc & 0x8000) ? 0x1021 : 0);
    }
    return crc;
}

static inline int ym_paths(int argc, char **argv, const char **device, const char **file) {
    if (argc == 2 && strcmp(argv[1], "-d")) {
        *device = "/dev/uart0";
        *file = argv[1];
    } else if (argc == 4 && !strcmp(argv[1], "-d")) {
        *device = argv[2];
        *file = argv[3];
    } else return -EINVAL;
    return 0;
}

static inline int64_t ym_now(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0) return -errno;
    return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static inline int64_t ym_deadline(int ms) {
    int64_t now = ym_now();
    return now < 0 ? now : now + (int64_t)ms * 1000000;
}

/* Round up only the remaining interval, never the deadline itself. */
static inline int ym_wait(int fd, short events, int64_t end) {
    if (end < 0) return (int)end;
    struct pollfd p = {fd, events, 0};
    for (;;) {
        int64_t now = ym_now();
        if (now < 0) return (int)now;
        if (now >= end) return -ETIMEDOUT;
        int ms = (int)((end - now + 999999) / 1000000);
        int n = poll(&p, 1, ms);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) return -errno;
        if (!n) return -ETIMEDOUT;
        if (p.revents & (POLLERR | POLLHUP | POLLNVAL)) return -EIO;
        if (p.revents & events) {
            /* poll may report readiness on its final timeout scan. */
            now = ym_now();
            if (now < 0) return (int)now;
            return now < end ? 0 : -ETIMEDOUT;
        }
    }
}

static inline int ym_open(const char *device) {
    int64_t end = ym_deadline(YM_OPEN_MS);
    if (end < 0) return (int)end;
    int fd = open(device, O_RDWR | O_NONBLOCK);
    if (fd < 0) return -errno;
    /* Never send protocol bytes to an ordinary file or a text terminal. */
    struct stat st;
    int r;
    if (fstat(fd, &st) < 0) r = -errno;
    else if (!S_ISCHR(st.st_mode) || major(st.st_rdev) != YM_UART_MAJOR) r = -EINVAL;
    else r = ym_wait(fd, POLLOUT, end);
    if (r == 0) return fd;
    close(fd);
    return r;
}

/* A zero deadline denotes synchronous file I/O, not a serial timeout.
 * Try nonblocking I/O first, including CAN after a latched receive error. */
static inline int ym_exact(int fd, uint8_t *in, const uint8_t *out, size_t n, int64_t end) {
    if (end < 0) return (int)end;
    while (n) {
        if (end) {
            int64_t now = ym_now();
            if (now < 0) return (int)now;
            if (now >= end) return -ETIMEDOUT;
        }
        ssize_t r = in ? read(fd, in, n) : write(fd, out, n);
        if (r < 0 && errno == EINTR) continue;
        if (r < 0 && end && errno == EAGAIN) {
            int status = ym_wait(fd, in ? POLLIN : POLLOUT, end);
            if (status < 0) return status;
            continue;
        }
        if (r <= 0 || (size_t)r > n) return r < 0 ? -errno : -EIO;
        if (in) in += r;
        else out += r;
        n -= (size_t)r;
    }
    return 0;
}

static inline int ym_write(int fd, const uint8_t *p, size_t n) {
    return ym_exact(fd, NULL, p, n, ym_deadline(YM_WRITE_MS));
}

static inline int ym_put(int fd, uint8_t c) { return ym_write(fd, &c, 1); }

static inline int ym_control(int fd) {
    uint8_t c;
    int64_t end = ym_deadline(YM_READ_MS);
    int r = ym_exact(fd, &c, NULL, 1, end);
    if (r < 0) return r;
    if (c == YM_CAN) {
        r = ym_exact(fd, &c, NULL, 1, end);
        if (r < 0) return r;
        if (c == YM_CAN) return -EIO;
    }
    return c;
}

static inline void ym_cancel(int fd) {
    static const uint8_t cancel[] = { YM_CAN, YM_CAN, YM_CAN, YM_CAN };
    int64_t end = ym_deadline(YM_WRITE_MS);
    /* A receive overrun discovered by poll may still need acknowledging. */
    if (ym_exact(fd, NULL, cancel, sizeof(cancel), end) == -EIO)
        (void)ym_exact(fd, NULL, cancel, sizeof(cancel), end);
}

static inline void ym_frame(struct ym_packet *pkt, uint8_t seq, size_t n) {
    uint8_t *b = pkt->bytes;
    b[0] = n == YM_SHORT ? YM_SOH : YM_STX;
    b[1] = seq;
    b[2] = (uint8_t)~seq;
    uint16_t crc = ym_crc(b + 3, n);
    b[3+n] = crc >> 8;
    b[4+n] = (uint8_t)crc;
}

/* Return packet payload length, zero for bad framing/CRC, or a transport error. */
static inline int ym_body(int fd, struct ym_packet *pkt, int leader) {
    size_t n = leader == YM_SOH ? YM_SHORT : YM_LONG;
    uint8_t *b = pkt->bytes;
    int r = ym_exact(fd, b + 1, NULL, n + 4, ym_deadline(YM_READ_MS));
    if (r < 0) return r;
    if ((b[1] ^ b[2]) != 255 || ym_crc(b+3, n) != ((b[n+3]<<8) | b[n+4]))
        return 0;
    return (int)n;
}

/* Only the size is authoritative. Never use the remote pathname locally. */
static inline int ym_size(const uint8_t *p, size_t n, unsigned *size) {
    size_t i = 0;
    while (i < n && p[i]) ++i;
    if (!i || i == n || ++i == n || p[i] < '0' || p[i] > '9') return -1;
    unsigned value = 0;
    do {
        unsigned d = p[i++] - '0';
        if (value > (YM_LIMIT - d) / 10) return -1;
        value = value * 10 + d;
    } while (i < n && p[i] >= '0' && p[i] <= '9');
    if (i == n || (p[i] != ' ' && p[i] != 0)) return -1;
    *size = value;
    return 0;
}
