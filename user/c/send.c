#include <stdlib.h>
#include "ymodem.h"

static int wait_crc(int uart) {
    for (unsigned i = 0; i < YM_TRIES; ++i) {
        int c = ym_control(uart);
        if (c == YM_CRC) return 0;
        if (c == 'G' || c == YM_NAK) return -ENOTSUP;
        if (c < 0 && c != -ETIMEDOUT) return c;
    }
    return -ETIMEDOUT;
}

/* Retain this packet unchanged across retries; file position advances once. */
static int exchange(int uart, const uint8_t *frame, size_t n, int expect_crc) {
    for (unsigned i = 0; i < YM_TRIES; ++i) {
        int r = ym_write(uart, frame, n);
        if (r < 0) return r;
        r = ym_control(uart);
        if (r == YM_ACK) {
            if (!expect_crc) return 0;
            r = ym_control(uart);
            if (r == YM_CRC) return 0;
        }
        if (r < 0 && r != -ETIMEDOUT) return r;
    }
    return -ETIMEDOUT;
}

static int transfer(int uart, int source, const char *name, unsigned size,
                    struct ym_packet *pkt) {
    uint8_t *data = pkt->bytes + 3;
    size_t namesz = strlen(name);
    if (!namesz || namesz > 255) return -EINVAL;
    memcpy(data, name, namesz);
    int digits = snprintf((char *)data + namesz + 1, YM_LONG - namesz - 1, "%u", size);
    if (digits <= 0) return -EINVAL;
    size_t n = namesz + 2 + (size_t)digits <= YM_SHORT ? YM_SHORT : YM_LONG;
    ym_frame(pkt, 0, n);
    int r = wait_crc(uart);
    if (r < 0) return r;
    r = exchange(uart, pkt->bytes, n+5, 1);
    for (uint8_t seq = 1; r == 0 && size; ++seq) {
        n = size > YM_SHORT ? YM_LONG : YM_SHORT;
        size_t used = size > n ? n : size;
        r = ym_exact(source, data, NULL, used, 0);
        if (r < 0) return r;
        memset(data + used, YM_PAD, n - used);
        ym_frame(pkt, seq, n);
        r = exchange(uart, pkt->bytes, n+5, 0);
        size -= (unsigned)used;
    }
    if (r < 0) return r;
    const uint8_t end = YM_EOT;
    r = exchange(uart, &end, 1, 1);
    if (r < 0) return r;
    memset(data, 0, YM_SHORT);
    ym_frame(pkt, 0, YM_SHORT);
    return exchange(uart, pkt->bytes, YM_SHORT+5, 0);
}

int main(int argc, char **argv) {
    const char *device, *path;
    if (ym_paths(argc, argv, &device, &path)) {
        dprintf(2, "usage: send [-d DEVICE] FILE\n");
        return 1;
    }
    int fd = open(path, O_RDONLY);
    if (fd < 0) { dprintf(2, "send: open failed (%d)\n", -errno); return 1; }
    long size = lseek(fd, 0, SEEK_END);
    int r = size < 0 ? -errno : size > YM_LIMIT ? -EOVERFLOW : (int)lseek(fd, 0, SEEK_SET);
    if (!r) {
        const char *name = path;
        for (const char *p = name; *p; ++p) if (*p == '/') name = p+1;
        struct ym_packet *pkt = calloc(1, sizeof(*pkt));
        if (!pkt) { close(fd); dprintf(2, "send: out of memory\n"); return 1; }
        int uart = ym_open(device);
        if (uart < 0) r = uart;
        else {
            r = transfer(uart, fd, name, (unsigned)size, pkt);
            if (r < 0) ym_cancel(uart);
            int closed = close(uart) < 0 ? -errno : 0;
            if (!r) r = closed;
        }
        free(pkt);
    }
    close(fd);
    if (r < 0) dprintf(2, "send: transfer failed (%d)\n", r);
    return r < 0;
}
