/*
 * Minimal static-musl smoke test for AlienOS.
 *
 * Exercises the paths a C LLM runtime depends on: clock, heap, file open,
 * read, and stat. Prints a single C_HELLO_* line so the serial test can
 * match it without parsing per-syscall noise.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static int fail(const char *what, int err)
{
    printf("C_HELLO_FAIL %s errno=%d (%s)\n", what, err, strerror(err));
    return 1;
}

int main(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0)
        return fail("clock_gettime", errno);

    unsigned char *heap = malloc(1 << 20);
    if (!heap)
        return fail("malloc", errno);
    memset(heap, 0x5a, 1 << 20);
    unsigned long heap_sum = 0;
    for (size_t i = 0; i < (1 << 20); i += 4096)
        heap_sum += heap[i];

    /* 1 MiB is above musl's mmap threshold, so this also checks that
     * MAP_ANONYMOUS pages are zero-filled by the kernel. */
    unsigned char *zero = calloc(1 << 20, 1);
    if (!zero)
        return fail("calloc", errno);
    size_t dirty = 0;
    for (size_t i = 0; i < (1 << 20); i++)
        dirty += zero[i] != 0;

    struct stat st;
    int have_stat = stat("/tests/hello.txt", &st) == 0;
    int stat_err = errno;

    int fd = open("/tests/hello.txt", O_RDONLY);
    if (fd < 0)
        return fail("open", errno);

    char buf[64] = {0};
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    int read_err = errno;
    close(fd);
    if (n < 0)
        return fail("read", read_err);

    while (n > 0 && (buf[n - 1] == '\n' || buf[n - 1] == '\r'))
        buf[--n] = '\0';

    /* Map the same page twice: the second fault must come from the page
     * cache, and munmap must release both mappings. */
    int mfd = open("/tests/hello.txt", O_RDONLY);
    if (mfd < 0)
        return fail("mmap-open", errno);
    char *map = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, mfd, 0);
    if (map == MAP_FAILED)
        return fail("mmap", errno);
    char first = map[0];
    if (munmap(map, 4096) != 0)
        return fail("munmap", errno);
    map = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, mfd, 0);
    if (map == MAP_FAILED)
        return fail("mmap2", errno);
    char second = map[0];
    if (munmap(map, 4096) != 0)
        return fail("munmap2", errno);
    close(mfd);
    if (first != 'a' || second != first)
        return fail("mmap-data", EIO);

    printf("C_HELLO_OK sec=%ld nsec=%ld heap=%#lx dirty=%zu stat=%d size=%ld read=%ld mmap=%c%c \"%s\"\n",
           (long)ts.tv_sec, (long)ts.tv_nsec, heap_sum, dirty, have_stat,
           have_stat ? (long)st.st_size : -1L, (long)n, first, second, buf);
    if (!have_stat) {
        printf("C_HELLO_STAT_ERR errno=%d (%s)\n", stat_err, strerror(stat_err));
        return 1;
    }
    if (dirty != 0) {
        printf("C_HELLO_DIRTY %zu bytes of anonymous memory were not zero\n",
               dirty);
        printf("C_HELLO_DONE rc=1\n");
        return 1;
    }
    printf("C_HELLO_DONE rc=0\n");
    return 0;
}
