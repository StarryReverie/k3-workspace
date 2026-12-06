/*
 * Page cache generation and mapping-policy test.
 *
 * A write to a file whose page is currently mapped must not free the mapped
 * frame (the mapping would become a use-after-free), but a later read through
 * the page cache must still observe the new contents. The cache retires the
 * old page: the mapping keeps its copy, new readers load a fresh generation.
 *
 * This test also checks two policy decisions:
 *   - MAP_SHARED file mappings are rejected with EINVAL, because a private
 *     retired page cannot observe writes made through the file;
 *   - MAP_FIXED may not replace an existing mapping, because the address
 *     space has no way to unmap a partial area and release its page refs.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define PAGE 4096

static int fail(const char *what, int err)
{
    printf("C_PAGECACHE_FAIL %s errno=%d (%s)\n", what, err, strerror(err));
    return 1;
}

int main(void)
{
    const char *path = "/tests/pcache.tmp";
    char *buf = malloc(PAGE);
    if (!buf)
        return fail("malloc", errno);
    memset(buf, 'A', PAGE);

    int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (fd < 0)
        return fail("open-create", errno);
    if (write(fd, buf, PAGE) != PAGE)
        return fail("write", errno);

    char *map = mmap(NULL, PAGE, PROT_READ, MAP_PRIVATE, fd, 0);
    if (map == MAP_FAILED)
        return fail("mmap", errno);
    if (map[0] != 'A') {
        printf("C_PAGECACHE_FAIL initial map[0]=%c\n", map[0]);
        return 1;
    }

    /* Rewrite the first byte through the same open file description. The
     * mapping still pins the old page, so the cache must retire it instead of
     * freeing it. pwrite/pread are not implemented, so use lseek. */
    if (lseek(fd, 0, SEEK_SET) != 0)
        return fail("lseek-write", errno);
    if (write(fd, "B", 1) != 1)
        return fail("write-one", errno);

    char fresh = 0;
    if (lseek(fd, 0, SEEK_SET) != 0)
        return fail("lseek-read", errno);
    if (read(fd, &fresh, 1) != 1)
        return fail("read-one", errno);
    if (fresh != 'B') {
        printf("C_PAGECACHE_FAIL stale read=%c\n", fresh);
        return 1;
    }

    /* The private mapping keeps the pre-write copy. This is the observable
     * side of retiring a mapped page rather than reusing its frame. */
    char mapped = map[0];

    if (munmap(map, PAGE) != 0)
        return fail("munmap", errno);

    /* After the last reference is gone, the retired frame may be freed; the
     * cache still has to return the new contents. */
    char after = 0;
    if (lseek(fd, 0, SEEK_SET) != 0)
        return fail("lseek-after-unmap", errno);
    if (read(fd, &after, 1) != 1)
        return fail("read-after-unmap", errno);
    if (after != 'B') {
        printf("C_PAGECACHE_FAIL stale after unmap=%c\n", after);
        return 1;
    }

    /* Shared file mappings would need write-through visibility. */
    char *shared = mmap(NULL, PAGE, PROT_READ, MAP_SHARED, fd, 0);
    if (shared != MAP_FAILED || errno != EINVAL) {
        if (shared != MAP_FAILED)
            munmap(shared, PAGE);
        printf("C_PAGECACHE_FAIL shared rc=%p errno=%d\n", shared, errno);
        return 1;
    }

    /* MAP_FIXED over a live mapping must not silently leave the old PTEs. */
    char *area = mmap(NULL, PAGE, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (area == MAP_FAILED)
        return fail("anon-mmap", errno);
    char *fixed = mmap(area, PAGE, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    if (fixed != MAP_FAILED || errno != EINVAL) {
        if (fixed != MAP_FAILED)
            munmap(fixed, PAGE);
        printf("C_PAGECACHE_FAIL fixed rc=%p errno=%d\n", fixed, errno);
        return 1;
    }
    if (munmap(area, PAGE) != 0)
        return fail("anon-munmap", errno);

    close(fd);
    if (unlink(path) != 0)
        return fail("unlink", errno);

    /* Two independent O_APPEND handles must place their data at the current
     * EOF, not at the offset captured when each was opened. */
    const char *append_path = "/tests/pappend.tmp";
    int a1 = open(append_path, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND, 0600);
    if (a1 < 0)
        return fail("append-open-1", errno);
    int a2 = open(append_path, O_WRONLY | O_APPEND);
    if (a2 < 0)
        return fail("append-open-2", errno);
    if (write(a1, "A", 1) != 1)
        return fail("append-write-1", errno);
    if (write(a2, "B", 1) != 1)
        return fail("append-write-2", errno);
    close(a1);
    close(a2);

    int ar = open(append_path, O_RDONLY);
    if (ar < 0)
        return fail("append-read-open", errno);
    char appended[2] = {0, 0};
    ssize_t an = read(ar, appended, sizeof(appended));
    close(ar);
    if (unlink(append_path) != 0)
        return fail("append-unlink", errno);
    if (an != 2 || appended[0] != 'A' || appended[1] != 'B') {
        printf("C_PAGECACHE_FAIL append n=%ld data=%c%c\n", (long)an,
               appended[0], appended[1]);
        return 1;
    }

    free(buf);

    printf("C_PAGECACHE_OK fresh=%c mapped=%c after=%c append=%c%c\n", fresh,
           mapped, after, appended[0], appended[1]);
    printf("C_PAGECACHE_DONE rc=0\n");
    return 0;
}
