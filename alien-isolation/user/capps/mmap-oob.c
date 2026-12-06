/*
 * File mapping past EOF.
 *
 * The second page starts at offset 4096 while hello.txt is much smaller, so
 * touching it must not install a zero-filled page. The kernel terminates the
 * task with 128+SIGSEGV because signal delivery is not implemented yet; the
 * shell observes exit status 139.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/mman.h>
#include <unistd.h>

#define PAGE 4096

int main(void)
{
    int fd = open("/tests/hello.txt", O_RDONLY);
    if (fd < 0)
        return 2;

    char *map = mmap(NULL, 2 * PAGE, PROT_READ, MAP_PRIVATE, fd, 0);
    if (map == MAP_FAILED)
        return 3;

    /* Page 1 is entirely beyond EOF and must fault. */
    volatile char c = map[PAGE];
    printf("C_OOB_UNEXPECTED %d\n", (int)c);
    return 0;
}
