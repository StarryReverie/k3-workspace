# Build static musl C programs for AlienOS.
#
# The cross compiler comes from the repo dev shell:
#   nix develop -c make -C alien-isolation/user/capps OUT=<dir>
#
# Output binaries are statically linked so the guest only needs the Linux
# syscall ABI, not a dynamic loader.

CC ?= riscv64-linux-musl-gcc
CFLAGS ?= -static -O2 -Wall -Wextra -fno-strict-aliasing
LDLIBS ?= -lm
OUT ?= build

APPS := hello llama2 madvise mmap-oob pagecache prefetch

all: $(addprefix $(OUT)/,$(APPS))

$(OUT)/%: %.c
	@mkdir -p $(OUT)
	$(CC) $(CFLAGS) -o $@ $< $(LDLIBS)

# Upstream run.c predates C23: it relies on int8_t being visible and on an
# implicit declaration of encode(). Keep the source untouched and relax the
# compiler instead.
$(OUT)/llama2: llama2/run.c
	@mkdir -p $(OUT)
	$(CC) $(CFLAGS) -std=gnu11 -include stdint.h \
		-Wno-implicit-function-declaration -o $@ $< $(LDLIBS)

clean:
	rm -f $(addprefix $(OUT)/,$(APPS))

.PHONY: all clean
