/*
 * MADV_WILLNEED test for file-backed mappings.
 *
 * Prefetch fills pages into the VFS page cache without creating a mapping.
 * The counters in /proc/pagecache show whether the page was loaded or was
 * already resident, and a subsequent access must hit rather than miss.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static int fail(const char *what, int err)
{
    printf("C_PREFETCH_FAIL %s errno=%d (%s)\n", what, err, strerror(err));
    return 1;
}

static unsigned long pagecache_stat(const char *name)
{
    int fd = open("/proc/pagecache", O_RDONLY);
    if (fd < 0)
        return ~0UL;
    char buf[768];
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0)
        return ~0UL;
    buf[n] = '\0';
    char *p = strstr(buf, name);
    if (!p)
        return ~0UL;
    p += strlen(name);
    while (*p == ' ')
        p++;
    return strtoul(p, NULL, 10);
}

int main(void)
{
    int fd = open("/tests/hello.txt", O_RDONLY);
    if (fd < 0)
        return fail("open", errno);

    char *map = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
    if (map == MAP_FAILED)
        return fail("mmap", errno);

    unsigned long pages0 = pagecache_stat("pages");
    unsigned long prefetch0 = pagecache_stat("prefetch_pages");
    unsigned long loads0 = pagecache_stat("prefetch_loads");
    unsigned long phits0 = pagecache_stat("prefetch_hits");

    if (madvise(map, 4096, MADV_WILLNEED) != 0)
        return fail("madvise-willneed", errno);

    unsigned long pages1 = pagecache_stat("pages");
    unsigned long prefetch1 = pagecache_stat("prefetch_pages");
    unsigned long loads1 = pagecache_stat("prefetch_loads");
    unsigned long phits1 = pagecache_stat("prefetch_hits");
    unsigned long hits1 = pagecache_stat("hits");
    unsigned long misses1 = pagecache_stat("misses");

    /* The prefetch must have produced the page, either by loading it or by
     * finding it already resident. */
    if (prefetch1 < prefetch0 + 1) {
        printf("C_PREFETCH_FAIL prefetch_pages %lu -> %lu\n", prefetch0,
               prefetch1);
        return 1;
    }
    if ((loads1 - loads0) + (phits1 - phits0) < 1) {
        printf("C_PREFETCH_FAIL loads %lu->%lu hits %lu->%lu\n", loads0,
               loads1, phits0, phits1);
        return 1;
    }

    /* The access should hit the prefetched page. */
    char value = map[0];
    unsigned long hits2 = pagecache_stat("hits");
    unsigned long misses2 = pagecache_stat("misses");
    if (hits2 != hits1 + 1 || misses2 != misses1) {
        printf("C_PREFETCH_FAIL access hits %lu->%lu misses %lu->%lu\n",
               hits1, hits2, misses1, misses2);
        return 1;
    }

    if (munmap(map, 4096) != 0)
        return fail("munmap", errno);
    close(fd);

    /* Anonymous WILLNEED has no backing file and is a valid no-op. */
    char *anon = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (anon == MAP_FAILED)
        return fail("anon-mmap", errno);
    if (madvise(anon, 4096, MADV_WILLNEED) != 0)
        return fail("anon-willneed", errno);
    if (munmap(anon, 4096) != 0)
        return fail("anon-munmap", errno);

    printf("C_PREFETCH_OK pages=%lu/%lu prefetch=%lu/%lu loads=%lu/%lu "
           "hits=%lu/%lu data=%c\n",
           pages0, pages1, prefetch0, prefetch1, loads0, loads1, phits0,
           phits1, value);
    printf("C_PREFETCH_DONE rc=0\n");
    return 0;
}
