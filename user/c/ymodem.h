/* Single-file YMODEM-CRC. Protocol bytes never use the text console. */
#pragma once

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include "syscall.h"

enum {
    YM_SOH = 1, YM_STX = 2, YM_EOT = 4, YM_ACK = 6, YM_NAK = 21,
    YM_CAN = 24, YM_PAD = 26, YM_CRC = 'C', YM_SHORT = 128, YM_LONG = 1024,
    YM_TRIES = 12, YM_LIMIT = 64 * 1024 * 1024,
    YM_READ_MS = 3000, YM_WRITE_MS = 1000, YM_OPEN_MS = 1000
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

static inline int ym_write(int fd, const uint8_t *p, size_t n) {
    while (n) {
        ssize_t r = write(fd, p, n);
        if (r <= 0 || (size_t)r > n) return r < 0 ? -errno : -EIO;
        p += r;
        n -= (size_t)r;
    }
    return 0;
}

static inline int ym_read(int fd, uint8_t *p, size_t n) {
    while (n) {
        ssize_t r = read(fd, p, n);
        if (r <= 0 || (size_t)r > n) return r < 0 ? -errno : -EIO;
        p += r;
        n -= (size_t)r;
    }
    return 0;
}

static inline int ym_put(int fd, uint8_t c) { return ym_write(fd, &c, 1); }

static inline int ym_control(int fd) {
    uint8_t c;
    int r = ym_read(fd, &c, 1);
    if (r < 0) return r;
    if (c == YM_CAN) {
        r = ym_read(fd, &c, 1);
        if (r < 0) return r;
        if (c == YM_CAN) return -EIO;
    }
    return c;
}

static inline void ym_cancel(int fd) {
    static const uint8_t cancel[] = { YM_CAN, YM_CAN, YM_CAN, YM_CAN };
    (void)ym_write(fd, cancel, sizeof(cancel));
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
    int r = ym_read(fd, b + 1, n + 4);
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
