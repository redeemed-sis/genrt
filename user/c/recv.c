#include <stdlib.h>
#include "ymodem.h"

enum rx_state { HEADER, DATA, END_HEADER };

/* YMODEM has no acknowledgement of the final ACK. Keep retries off shell
 * stdin for four 3-second raw read windows. A duplicate never touches disk. */
static int finish(int uart, struct ym_packet *pkt) {
    int r = ym_put(uart, YM_ACK);
    for (unsigned attempt = 0; r == 0 && attempt < 4; ++attempt) {
        int c = ym_control(uart);
        if (c == -ETIMEDOUT) continue;
        if (c < 0) return c;
        if (c != YM_SOH && c != YM_STX) continue;
        int n = ym_body(uart, pkt, c);
        if (n < 0 && n != -ETIMEDOUT) return n;
        if (n > 0 && (pkt->bytes[1] || pkt->bytes[3])) return -ENOTSUP;
        r = ym_put(uart, n > 0 ? YM_ACK : YM_NAK);
    }
    return r;
}

/* Count retries between advances, including duplicates. An ACK is emitted
 * only after the write succeeds; a duplicate never reaches the filesystem. */
static int receive(int uart, const char *path, int *out, struct ym_packet *pkt) {
    enum rx_state state = HEADER;
    unsigned left = 0, failures = 0;
    uint8_t seq = 1;
    int first = 1, prompt = YM_CRC;
    while (failures++ < YM_TRIES) {
        if (prompt) {
            int r = ym_put(uart, (uint8_t)prompt);
            if (r < 0) return r;
        }
        int c = ym_control(uart);
        /* Some lrzsz builds emit an auto-start string before block zero.
         * Do not turn each byte into a fresh 'C': those extra requests can
         * reach the sender after it has advanced into the data phase. */
        if (state == HEADER) {
            unsigned skipped = 0;
            while (c >= 0 && c != YM_SOH && c != YM_STX && c != YM_EOT) {
                if (++skipped > YM_SHORT) return -EINVAL;
                c = ym_control(uart);
            }
        }
        prompt = state == DATA && !first ? YM_NAK : YM_CRC;
        if (c == -ETIMEDOUT) continue;
        if (c < 0) return c;
        if (c == YM_EOT) {
            if (state == HEADER || left) return -EIO;
            if (state == DATA) {
                int r = fsync(*out);
                if (r < 0) return -errno;
                r = close(*out);
                *out = -2; /* Created and closed, but final handshake is pending. */
                if (r < 0) return -errno;
                state = END_HEADER;
                failures = 0;
            }
            int r = ym_put(uart, YM_ACK);
            if (r < 0) return r;
            prompt = YM_CRC;
            continue;
        }
        if (c != YM_SOH && c != YM_STX) continue;
        int n = ym_body(uart, pkt, c);
        if (!n) {
            prompt = YM_NAK;
            continue;
        }
        if (n == -ETIMEDOUT) continue;
        if (n < 0) return n;
        uint8_t id = pkt->bytes[1], *data = pkt->bytes + 3;
        if (state == HEADER) {
            if (id || ym_size(data, (size_t)n, &left)) return -EINVAL;
            int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0600);
            if (fd < 0) return -errno;
            *out = fd;
            state = DATA;
        } else if (state == END_HEADER) {
            if (id || data[0]) return -ENOTSUP;
            return finish(uart, pkt);
        } else if (id == (uint8_t)(seq-1)) {
            int r = ym_put(uart, YM_ACK);
            if (r < 0) return r;
            prompt = first ? YM_CRC : 0;
            continue;
        } else {
            if (id != seq || !left) return -EIO;
            unsigned used = left < (unsigned)n ? left : (unsigned)n;
            int r = ym_exact(*out, NULL, data, used, 0);
            if (r < 0) return r;
            left -= used;
            ++seq;
            first = 0;
        }
        int r = ym_put(uart, YM_ACK);
        if (r < 0) return r;
        prompt = first ? YM_CRC : 0;
        failures = 0;
    }
    return -ETIMEDOUT;
}

int main(int argc, char **argv) {
    const char *device, *path;
    if (ym_paths(argc, argv, &device, &path)) {
        dprintf(2, "usage: recv [-d DEVICE] NEW_FILE\n");
        return 1;
    }
    struct ym_packet *pkt = malloc(sizeof(*pkt));
    if (!pkt) { dprintf(2, "recv: out of memory\n"); return 1; }
    int uart = ym_open(device);
    if (uart < 0) { free(pkt); dprintf(2, "recv: UART unavailable (%d)\n", uart); return 1; }
    int out = -1;
    int r = receive(uart, path, &out, pkt);
    if (r < 0) ym_cancel(uart);
    int closed = close(uart) < 0 ? -errno : 0;
    free(pkt);
    if (!r) r = closed;
    /* Never unlink by name: it may no longer identify our file. */
    if (r < 0) {
        if (out != -1) {
            if (out >= 0) close(out);
            dprintf(2, "recv: inspect possibly incomplete file: %s\n", path);
        }
        dprintf(2, "recv: transfer failed (%d)\n", r);
    }
    return r < 0;
}
