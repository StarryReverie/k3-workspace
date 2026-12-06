# llama2.c on AlienOS

日期：2026-12-06
状态：QEMU 2 核跑通；文件 mmap 为只读、按需映射

## 1. 结论

AlienOS 现在可以运行静态 musl 的 C 程序，并用只读文件 `mmap` 加载
llama2.c 的 checkpoint。TinyStories 260K 在 QEMU 上完成生成，输出连贯：

```text
Once upon a time, there was a
achieved tok/s: 233.333333
```

`achieved tok/s` 的绝对值只反映 QEMU 的软件计时，不作为性能结论。

## 2. 构建与运行

C 程序由 `alien-isolation/user/capps/Makefile` 构建，工具链来自 dev shell
的 `riscv64-linux-musl-gcc`，全部静态链接：

```sh
nix develop -c make -C alien-isolation/user/capps OUT=build/capps
```

`build-qemu.sh` 已接入这条构建路径，并把 `hello`、`llama2`、可选的
`model.bin` 与 `tok512.bin` 放进 FAT 根目录。模型文件不纳入版本库，放在
`alien-isolation/user/capps/models/` 即可被自动打包。

运行：

```sh
/tests/llama2 /tests/model.bin -z /tests/tok512.bin -n 8 -i Once
```

## 3. 内核改动

### 3.1 只读文件映射

`do_mmap` 以前无论是否传入 fd，都会分配匿名页框并一次性映射全部页。现在：

- 带 fd 的映射只登记 `MMapRegion`，不分配页框；
- 缺页时 `do_load_page_fault` 计算文件偏移，通过 VFS 页缓存
  `get_page` 取得一页，映射为单页 `VmArea`；
- 文件尾不足一页的部分补零；
- 映射仍按 `prot` 设置权限，当前只验证 `PROT_READ`。

读文件前会释放 `mmap` 锁，避免在缺页路径上持自旋锁睡眠。

### 3.2 VFS 页缓存

页缓存位于 `domains/common/vfs/vfs/src/page_cache.rs`，不再放在 task 域：

- 键为 `(PageKey, page index)`；`PageKey` 由文件系统域名哈希和 FS inode
  组成，同一文件的不同打开句柄共享缓存；
- 页大小 4 KiB，缓存持有 `FrameTracker`；
- 状态为 `Loading/Ready/Failed`，同一页并发缺页时后到的任务睡眠，
  加载完成后统一唤醒，不会重复读盘；
- 用户映射使用非 owning 的 `CachedPageRef`，缓存页就是映射页，不再复制
  第二份；
- 预算 32 MiB（8192 页）；只淘汰 `Ready` 且 `map_refs == 0` 的页，
  已映射的权重页保持常驻；
- `CachedPageRef::drop` 调用 `put_page`，因此 `munmap` 和进程退出都会
  释放映射引用。

`read()` 也走同一份页缓存：从缓存帧拷贝到用户缓冲，普通读仍有一次拷贝，
mmap 才是零拷贝。只有 regular file 有页缓存身份；字符设备、块设备和目录
继续走各自的读路径。

### 3.3 页填充不进入块缓存

`cache_blk` 仍保留 FAT 元数据缓存，但文件数据页的填充走
`read_uncached`：

```text
VFS get_page 缺页
  → KernelFile::read_page
    → FsShimInode::read_page
      → fatfs FatFsFileInode::read_page
        → file.extents() 解析簇链
          → 块设备 read_uncached
            → cache_blk 命中则用缓存，未命中直接读设备且不插入 LRU
```

因此同一个文件页只在 VFS 页缓存中保留一份。`cache_blk` 只服务 FAT 表、
目录项和非页缓存路径的小读。

### 3.4 块层多块读

`BlkDeviceDomain` 和 `ShadowBlockDomain` 增加 `read_blocks(start, count, data)`。
默认实现按 512 B 循环；virtio 和 NVMe 覆盖为一次多扇区请求，SD 卡保留
逐块循环。`cache_blk` 填充一个 4 KiB 页时只调用一次上层接口。

### 3.5 页缓存统计

VFS 页缓存维护以下计数器：

- `pages`：缓存中的页数，包括正在加载的页；
- `mapped`：仍有 `get_page` 引用的页数；
- `loading`：正在填充的页数；
- `hits` / `misses`：`get_page` 命中和未命中；
- `evictions`：LRU 淘汰的页数；
- `invalidations`：写或 `truncate` 失效的页数；
- `resident_kib`：当前页数对应的常驻内存。

通过 `/proc/pagecache` 以固定宽度文本导出：

```text
pages                                   1370
mapped                                     0
loading                                    0
resident_kib                            5480
hits                                    4104
misses                                  1370
evictions                                  0
invalidations                              0
```

`procfs` 的文件是动态内容，因此 `VfsFile::page_cacheable` 返回 `false`，
不会被 VFS 页缓存缓存；否则第二次读取会看到旧计数。

### 3.6 匿名页清零

`MAP_ANONYMOUS` 的页框来自空闲页分配器，可能残留上一个所有者的数据。
`do_mmap` 现在在映射前清零，满足匿名映射的零填充语义。

### 3.7 C 程序构建

新增 `user/capps/`：

| 文件 | 内容 |
|---|---|
| `hello.c` | 静态 musl 冒烟测试：时钟、堆、`stat`、`open/read`、匿名页清零 |
| `llama2/run.c` | 上游 llama2.c，提交 `350e04fe`，MIT |
| `Makefile` | 交叉编译，`-static`，llama2 目标放宽 C23 之前的隐式声明 |

## 4. 已验证

- 静态 musl ELF 的加载、auxv、TLS、堆扩展；
- `clock_gettime(CLOCK_MONOTONIC)`、`stat`、`open/read`；
- 1 MiB `calloc` 返回全零；
- 文件 `mmap(MAP_PRIVATE, PROT_READ)` 按需取页，权重读取正确；
- 文件页二次映射命中页缓存（`mmap=aa`），`munmap` 正常释放；
- `read()` 与 mmap 走同一份 VFS 页缓存；
- `/proc/pagecache` 能读到命中、未命中、淘汰和常驻页数；
- `test-qemu.py pagecache` 场景通过；
- 同一文件第二次 `read()` 命中页缓存；
- 写入后重新读取的 `fat-write` 场景通过；
- llama2.c 260K 模型生成连贯文本并正常退出。

## 5. 限制

- 文件映射只支持只读 `MAP_PRIVATE`；`MAP_SHARED`、写入、COW 未实现。
- 页缓存没有 generation；写路径只失效未映射页，已映射页在只读阶段不会
  观察到写入。
- 指令缺页仍按未处理异常 panic；只读数据映射不受影响。
- 没有反向映射，缓存淘汰无法取消用户映射。
- `vfs2` 只继承默认实现，页缓存接口返回 `ENOSYS`。
- 统计是全局快照，还没有按文件或按进程拆分。
- QEMU 的 `tok/s` 不可作为性能数据，需在板端重新测量。

## 6. 下一步

1. 实现 `madvise(WILLNEED/DONTNEED)`，把 VFS 页缓存作为预取落点。
2. 增加预取统计：预取页数、预取命中、在途页数。
3. 为写路径补 generation 和已映射页失效，再考虑脏页与写回。
4. 在 K3 板端跑同一二进制，测量真实加载时间与吞吐。
5. 用 stories15M 验证更大的映射与更明显的缺页开销。
