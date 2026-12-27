#include "../../user/c/common/abi.h"
#include <genrt/parse.h>
#include <stdint.h>

#define CHECK(condition) do { if (!(condition)) return __LINE__; } while (0)

int main(void) {
    errno = EBUSY;
    CHECK(genrt_result(0) == 0 && genrt_result(123) == 123 && errno == EBUSY);
    CHECK(genrt_result(-2) == -1 && errno == ENOENT);
    CHECK(genrt_result(-36) == -1 && errno == ENAMETOOLONG);
    CHECK(genrt_result(-38) == -1 && errno == ENOSYS);
    CHECK(genrt_result(-39) == -1 && errno == ENOTEMPTY);
    CHECK(genrt_result(-75) == -1 && errno == EOVERFLOW);
    CHECK(genrt_result(-95) == -1 && errno == ENOTSUP);
    CHECK(genrt_result(-110) == -1 && errno == ETIMEDOUT);
    CHECK(genrt_open_flags(O_DIRECTORY | O_CLOEXEC) == 02200000);
    CHECK(genrt_open_flags(O_DIRECTORY) == 0200000);
    CHECK(genrt_open_flags(O_CREAT | O_WRONLY | O_APPEND) == 02101);
    CHECK(genrt_open_flags(O_RDWR | O_CREAT | O_TRUNC | O_EXCL) == 01302);
    CHECK(genrt_open_flags(O_NONBLOCK) == 04000);
    CHECK(genrt_status_flags(06002) == (O_RDWR | O_APPEND | O_NONBLOCK));
    CHECK(genrt_errno(GENRT_EAGAIN) == EAGAIN);
    CHECK(genrt_clock_id(CLOCK_MONOTONIC) == 1 && genrt_clock_id(77) < 0);
    CHECK(genrt_sleep_flags(0) == 0 && genrt_sleep_flags(TIMER_ABSTIME) == 1);
    CHECK(genrt_sleep_flags(32) < 0);
    uint64_t value;
    CHECK(genrt_parse_u64_decimal("18446744073709551615", UINT64_MAX, &value) == 0);
    CHECK(value == UINT64_MAX);
    CHECK(genrt_parse_u64_decimal("18446744073709551616", UINT64_MAX, &value) == -GENRT_ERANGE);
    CHECK(genrt_parse_u64_decimal("-1", UINT64_MAX, &value) == -GENRT_EINVAL);
    return 0;
}
