/* Manual Pi fixture. Start on CPU0, with the same assembly entry as QEMU. */
#include "affinity.h"
#include "protocol.h"
#include <time.h>

static const char *producer = "pi-fpsimd";
#include "fpsimd.h"

int smp_main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "--fp-exec") == 0) {
        return memcmp(&entry_bank, &zero_bank, sizeof(entry_bank)) == 0 ? 0 : 97;
    }
    gtrt_ready(producer, "pi-fpsimd");
    fp_lifecycle("/bin/fpcheck");
    gtrt_done(producer, "pi-fpsimd");
}
