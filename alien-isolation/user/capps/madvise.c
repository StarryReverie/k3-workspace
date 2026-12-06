/*
 * MADV_DONTNEED test for file-backed mappings.
 *
 * The page cache counters in /proc/pagecache are the observable signal:
 * after faulting a file page, "mapped" must drop by one when DONTNEED
 * unmaps it, and the next access must fault the same byte back in.
 *
 * Anonymous DONTNEED is not supported yet and must fail with EINVAL rather
 * than silently pretending to free anything.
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
    printf("C_MADV_FAIL %s errno=%d (%s)\n", what, err, strerror(err));
    return 1;
}

static unsigned long pagecache_stat(const char *name)
{
    int fd = open("/proc/pagecache", O_RDONLY);
    if (fd < 0)
        return ~0UL;
    char buf[512];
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

    /* mprotect on a lazily mapped file page must not panic the kernel. */
    if (mprotect(map, 4096, PROT_READ) != 0)
        return fail("mprotect-unmapped", errno);

    /* Non-page-aligned file offsets are rejected instead of silently
     * dropping the sub-page part. */
    char *bad = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 1);
    if (bad != MAP_FAILED || errno != EINVAL) {
        if (bad != MAP_FAILED)
            munmap(bad, 4096);
        printf("C_MADV_FAIL unaligned offset rc=%p errno=%d\n", bad, errno);
        return 1;
    }

    char first = map[0];
    unsigned long mapped_before = pagecache_stat("mapped");
    unsigned long pages_before = pagecache_stat("pages");

    if (madvise(map, 4096, MADV_DONTNEED) != 0)
        return fail("madvise-dontneed", errno);

    /* DONTNEED unmapped the page; mprotect must also tolerate that state. */
    if (mprotect(map, 4096, PROT_READ) != 0)
        return fail("mprotect-after-dontneed", errno);

    unsigned long mapped_after = pagecache_stat("mapped");
    unsigned long pages_after = pagecache_stat("pages");

    /* The mapping is still registered, so this faults the page back in. */
    char again = map[0];
    unsigned long pages_refault = pagecache_stat("pages");

    if (munmap(map, 4096) != 0)
        return fail("munmap", errno);
    close(fd);

    /* Anonymous mappings have no zero-fill refault path yet. */
    char *anon = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (anon == MAP_FAILED)
        return fail("anon-mmap", errno);
    anon[0] = 'x';
    int rc = madvise(anon, 4096, MADV_DONTNEED);
    int anon_errno = errno;
    if (munmap(anon, 4096) != 0)
        return fail("anon-munmap", errno);
    if (rc == 0 || anon_errno != EINVAL) {
        printf("C_MADV_FAIL anon rc=%d errno=%d\n", rc, anon_errno);
        return 1;
    }

    printf("C_MADV_OK before=%lu after=%lu pages=%lu/%lu/%lu data=%c%c\n",
           mapped_before, mapped_after, pages_before, pages_after,
           pages_refault, first, again);

    if (mapped_before == 0 || mapped_after + 1 != mapped_before) {
        printf("C_MADV_FAIL mapped before=%lu after=%lu\n", mapped_before,
               mapped_after);
        return 1;
    }
    if (first != 'a' || again != first) {
        printf("C_MADV_FAIL data first=%c again=%c\n", first, again);
        return 1;
    }

    printf("C_MADV_DONE rc=0\n");
    return 0;
}
