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

### 3.6 `MADV_DONTNEED`

`sys_madvise` 现在转到 task 域。第一版只实现文件映射的
`MADV_DONTNEED`：

```text
madvise(addr, len, MADV_DONTNEED)
  → 校验 addr 页对齐、范围落在一个 file-backed MMapRegion 内
  → 逐页 address_space.unmap(page)
       → CachedPageRef::drop → VFS put_page
  → ShimFile::invalidate_pages(file_offset, len)
       → VFS 只移除 map_refs == 0 的页
  → 映射区域仍然保留，下次访问重新缺页并从文件加载
```

约束：

- 只支持只读文件映射；
- 匿名映射、跨 region、可写映射返回 `EINVAL`；
- 其他未实现的 advice 继续返回 `EINVAL`，不会静默成功；
- `unmap` 通过 `address_space` 锁与缺页路径串行化，允许并发缺页后重新
  建立映射。

### 3.7 `MADV_WILLNEED`

`MADV_WILLNEED` 把文件页填进 VFS 页缓存，但不建立用户映射：

```text
madvise(addr, len, MADV_WILLNEED)
  → 校验页对齐、范围在一个 MMapRegion 内
  → file.prefetch(file_offset, len)
       → 逐页 get_or_load + put_page
       → 已 Ready 的页记 prefetch_hits
       → 正在 Loading / Failed 的页跳过
  → 返回 0，不改变 VMA
```

细节：

- 匿名映射没有后备文件，`WILLNEED` 返回 0，是一个合法的空操作；
- `MADV_NORMAL`、`MADV_RANDOM`、`MADV_SEQUENTIAL` 作为纯访问模式提示，
  当前接受并返回 0；
- 单次 `prefetch` 最多处理 1024 页（4 MiB），避免同步提示阻塞过久；
- 预取页保持 `map_refs == 0`，可被 LRU 淘汰；
- 统计新增 `prefetch_pages`、`prefetch_loads`、`prefetch_hits`、
  `prefetch_skips`。

### 3.8 匿名页清零

`MAP_ANONYMOUS` 的页框来自空闲页分配器，可能残留上一个所有者的数据。
`do_mmap` 现在在映射前清零，满足匿名映射的零填充语义。

### 3.9 C 程序构建

新增 `user/capps/`：

| 文件 | 内容 |
|---|---|
| `hello.c` | 静态 musl 冒烟测试：时钟、堆、`stat`、`open/read`、匿名页清零 |
| `madvise.c` | 文件映射 `MADV_DONTNEED`、页缓存计数变化与匿名映射 `EINVAL`；含 `mprotect` 与未对齐 offset 检查 |
| `prefetch.c` | 文件映射 `MADV_WILLNEED`、预取统计与后续访问命中 |
| `pagecache.c` | 写入退役已映射页、generation、`O_APPEND`、`MAP_SHARED` 与 `MAP_FIXED` 拒绝 |
| `mmap-oob.c` | 映射越过 EOF 的缺页必须以任务终止收场 |
| `llama2/run.c` | 上游 llama2.c，提交 `350e04fe`，MIT |
| `Makefile` | 交叉编译，`-static`，llama2 目标放宽 C23 之前的隐式声明 |

### 3.10 稳定性修复

- `page_cache::invalidate` 不再删除 `Loading` 页；命中在途加载时设置
  `invalidated`，加载完成后丢弃结果并重试，避免 `unwrap` panic 和 waiter
  永久睡眠；
- `Failed` 页在下一次 `get_or_load` 时移除并重试，LRU 也优先淘汰 `Failed`
  条目；
- `vfs_read`/`vfs_write` 在 `KernelFile` 的 `pos_lock` 下预留偏移范围，
  I/O 期间不持自旋锁；短读或错误时回退未使用的部分；
- `mprotect` 只对已映射页调用 `protect`；未映射文件页只更新 VMA 权限，
  避免把未使用的 PTE 置为 present；
- `mmap` 对文件映射的 `offset` 要求页对齐，和 Linux 一致；
- fatfs 页读取缓存整份 extent 表，顺序访问不再每页从第一个簇扫描；
  写和 `truncate` 会使缓存失效；
- `resident_bytes` 只统计持有帧的页，`prefetch_hits` 会刷新 LRU。

### 3.11 正确性修复

- 页缓存为每个缓存实例分配 generation；写入命中已映射页时把条目移入
  `retired`，旧映射保留旧帧，后续读取加载新内容；
- `PageInfo` 分别返回 `pa` 和 `kva`，VFS 用 `vaddr_to_paddr_in_kernel`
  得到物理地址，不再假设恒等映射；
- 文件映射拒绝 `MAP_SHARED`；`sys_mmap` 不再截断低位映射类型；
- VFS 域替换前检查映射页和在途加载，替换窗口内新页查找返回 `EBUSY`；
- 覆盖已有映射的 `MAP_FIXED` 返回 `EINVAL`；
- `vfs_read`/`vfs_write` 与 `KernelFile::read/write/seek` 使用可睡眠的
  `OffsetGate`，整个 I/O 期间保持偏移串行化。

### 3.12 第二轮正确性修复

- 内核等待队列把等待任务和先到的唤醒放在同一把锁下，关闭
  `wait_now`/`wake_up_wait_task` 的丢失唤醒；
- `unlink` 和覆盖目标的 `rename` 成功后失效目标文件的页缓存；
- 独立 `O_APPEND` 句柄共享追加门，写入前读取当前 `st_size`；
- 整页越过 EOF 的缺页返回 `EFAULT`，trap 终止任务而不是 panic 内核；
- `vfs_read_at` 在至少复制一页后失败时返回短读长度；
- 任务退出时通知 VFS 释放它的 `OffsetGate`；
- `PROT_EXEC` 映射补上 `MAP_FIXED` 同款重叠检查。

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
- 文件映射 `MADV_DONTNEED` 后 `mapped` 从 1 降到 0，`pages` 减少一页；
- 再次访问重新缺页并恢复同一数据，`pages` 回升；
- 匿名映射 `MADV_DONTNEED` 返回 `EINVAL`；
- `test-qemu.py madvise-dontneed` 场景通过；
- 文件映射 `MADV_WILLNEED` 后 `prefetch_loads` 增加，`pages` 增加一页；
- 预取后第一次访问命中，`hits` 增加且 `misses` 不变；
- 匿名映射 `MADV_WILLNEED` 返回 0；
- `test-qemu.py madvise-willneed` 场景通过；
- 未触页的文件映射调用 `mprotect` 不再 panic；
- `MADV_DONTNEED` 后再调用 `mprotect` 不再 panic；
- 非页对齐的文件 `mmap` offset 返回 `EINVAL`；
- 映射页被写入后，映射保留旧字节，后续 `read()` 返回新字节；
- `MAP_SHARED` 文件映射返回 `EINVAL`；
- 覆盖已有映射的 `MAP_FIXED` 返回 `EINVAL`；
- 两个独立 `O_APPEND` 句柄写入后内容为 `AB`，而不是互相覆盖；
- 映射越过 EOF 的页触发任务终止，`OOB_RC:139`；
- `test-qemu.py pagecache-gen` 场景通过；
- `test-qemu.py mmap-oob` 场景通过；
- `test-qemu.py all` 13 个场景通过；
- 写入后重新读取的 `fat-write` 场景通过；
- VFS 域替换的 `disk-load` 场景通过；
- llama2.c 260K 模型生成连贯文本并正常退出。

## 5. 限制

- 文件映射只支持只读 `MAP_PRIVATE`；`MAP_SHARED`、写入、COW 未实现。
- 写已映射文件时，映射保留旧副本；只有后续 `read()` 看到新内容。这是
  `MAP_PRIVATE` 的允许行为。
- `MAP_FIXED` 不能覆盖已有映射，返回 `EINVAL`；不实现部分区域撤销。
- 整页越过 EOF 的缺页以退出码 139 终止任务，真正的 `SIGBUS` 信号尚未实现。
- `truncate` 变短后，已经建立的映射没有反向映射可撤销 PTE；旧页仍可访问，
  只有下一次缺页会检查 EOF。
- 有映射页或在途页加载时，VFS 域替换返回 `EBUSY`；替换窗口内新页查找也
  会短暂返回 `EBUSY`。
- `MADV_DONTNEED` 只支持 file-backed 只读映射；匿名映射和跨 region 返回
  `EINVAL`。
- `MADV_WILLNEED` 是同步填充，且单次最多 1024 页；尚未后台化或 future 化。
- `MADV_NORMAL/RANDOM/SEQUENTIAL` 目前只是接受并返回 0，还没有影响预读策略。
- `invalidate` 遇到 `Loading` 页时只标记、不删除，加载完成后会重试；写与
  加载的极端并发下可能产生额外一次读盘。
- 偏移用可睡眠的 `OffsetGate` 按打开文件描述串行化；同 fd 的并发读写不再
  重叠，代价是这些操作不能并行。
- fatfs extent 表按文件缓存；大文件会占用与簇数成正比的内存，写和
  `truncate` 会使其失效。
- `PageInfo` 已区分 `pa` 和 `kva`，但当前内核仍是恒等映射，尚未在非恒等
  direct map 上实测。
- 指令缺页仍按未处理异常 panic；只读数据映射不受影响。
- 没有反向映射，缓存淘汰无法取消用户映射；`DONTNEED` 依靠调用者自己的
  VMA 逐页 unmap，不需要全局 rmap。
- `vfs2` 只继承默认实现，页缓存接口返回 `ENOSYS`。
- 统计是全局快照，还没有按文件或按进程拆分。
- QEMU 的 `tok/s` 不可作为性能数据，需在板端重新测量。

## 6. 下一步

1. 把 `MADV_WILLNEED` 的同步填充改成后台任务，避免阻塞调用线程。
2. 增加预取命中率和在途页数，接入用户态策略守护进程。
3. 增加并发压力测试：`WILLNEED`/`read` 与 `DONTNEED`/`write`/`truncate`
   并发执行，覆盖等待队列、退役页、`invalidated` 和 `OffsetGate` 路径。
4. 实现信号投递与页缓存反向映射：`truncate` 时撤销旧 PTE，越界访问返回
   真正的 `SIGBUS`。
5. 评估匿名映射 `DONTNEED`：逐页匿名 `VmArea` + 零页重填。
6. 在非恒等 direct map 配置上验证 `PageInfo.pa`/`kva` 分离。
7. 在 K3 板端跑同一二进制，测量真实加载时间与吞吐。
8. 用 stories15M 验证更大的映射与更明显的缺页开销。
