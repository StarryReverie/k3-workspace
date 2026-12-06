# 页缓存剩余正确性问题

日期：2026-12-07
状态：已记录，未修复
范围：`madvise-willneed` 分支合并后仍存在的正确性问题。下一分支逐项处理，
不阻塞当前只读 `MAP_PRIVATE` 权重路径

相关文档：[`vfs-page-cache.md`](vfs-page-cache.md)、
[`llm-prefetch.md`](llm-prefetch.md)、
[`../testing/llama2-c.md`](../testing/llama2-c.md)

## 1. 结论

当前页缓存、`read()`/mmap 共用、`MADV_DONTNEED` 和 `MADV_WILLNEED` 在
QEMU 的顺序测试中通过，但仍有若干正确性边界没有关闭。

按影响排序：

| 编号 | 问题 | 触发条件 | 影响 | 优先级 |
|---|---|---|---|---|
| C1 | 已映射页写失效缺失 | 文件 mmap 后又被 `write`/`truncate`；或 `MAP_SHARED` 只读映射 | 映射读到旧数据 | 高 |
| C2 | `PageInfo.pa` 的 PA/VA 混用 | 非恒等映射、K3 高地址或 direct map 偏移 | 读错内存或异常 | 高（条件性） |
| C3 | VFS/FS 域热替换无屏障 | 有在途 `get_page` 或已映射页时替换域 | UAF、旧页、`put_page` 打到新域 | 高（条件性） |
| C4 | `MAP_FIXED` 不撤销旧页表 | `MAP_FIXED` 覆盖已有映射 | 旧 PTE 残留，访问旧文件/旧页 | 中高 |
| C5 | 偏移预留的异常回退 | 共享 fd 并发 `read` 与短读/错误/`truncate` | 后续读偏移可能偏差 | 中 |
| C6 | 特殊文件直接 `File::read/write` 的偏移竞态 | 并发共享 fd 读管道/设备 | 偏移重复或丢失 | 低中 |

明确的“不支持”返回 `EINVAL`，不是静默错误，见第 3 节。

## 2. 正确性问题

### C1. 已映射页写失效缺失

相关代码：

- `domains/common/vfs/vfs/src/page_cache.rs`：`invalidate` 只删除
  `map_refs == 0` 的页；
- `domains/common/task/task/src/syscall/mmap.rs`：`do_mmap` 只拒绝
  `PROT_WRITE`，没有拒绝 `MAP_SHARED`；
- `domains/common/vfs/vfs/src/lib.rs`：`vfs_write_at`/`vfs_write` 写后
  调用 `invalidate_file_pages`。

问题：

- 文件被 mmap 后，另一个 fd `write`/`truncate`，已映射页的 `map_refs > 0`，
  `invalidate` 不会删除它们；
- 页缓存没有 `generation` 或反向映射，无法让已映射页失效；
- 只读 `MAP_SHARED` 映射在 Linux 上应观察到文件写入，当前会继续看到旧页。

对纯只读 `MAP_PRIVATE` 权重，POSIX 说底层文件改变后的行为未指定；但
`MAP_SHARED` 只读是明确的语义缺口。

建议：

1. 先明确拒绝 `MAP_SHARED`，只保留 `MAP_PRIVATE`；或
2. 给页加 `generation`，写/`truncate` 递增；缺页时拒绝旧 generation；
   已映射页需要反向映射或 PTE 撤销。

### C2. `PageInfo.pa` 的物理地址/内核虚拟地址混用

相关代码：

- `domain-lib/interface/src/vfs.rs`：`PageInfo { pa, len, key }`；
- `domains/common/vfs/vfs/src/lib.rs`：`vfs_read_at` 用
  `FrameTracker::from_phy_range(pa..)` 解引用；
- `domains/common/task/task/src/syscall/mmap.rs`：task 用 `pa` 建 PTE。

问题：

- `pa` 同时被当作机器物理地址（task PTE）和 VFS 域可直接解引用的地址；
- 当前 QEMU 依赖恒等映射；K3 高地址模式或后续 direct map 有偏移时，
  VFS 把物理地址当虚拟地址解引用会读错内存或触发异常。

建议：

- `PageInfo` 同时返回物理地址和内核虚拟地址；或
- 返回 frame handle，由 VFS 负责映射/拷贝；
- 在文档和代码里固定“物理地址不等于内核虚拟地址”的边界。

### C3. VFS/FS 域热替换无屏障

相关代码：

- `domains/common/vfs/vfs/src/page_cache.rs`：全局静态页缓存；
- `kernel/src/domain` 与 `dvfs`：支持 VFS 域更新；
- `domains/common/task/task/src/vfs_shim.rs`：`put_page` 通过代理调用。

问题：

- 替换 VFS 域时，旧页帧随旧域释放，但 task 仍可能映射着这些帧；
- `CachedPageRef::drop` 的 `put_page` 可能打到新域；
- FS inode id 重新分配后，`PageKey` 可能命中旧页。

当前 `blk-crash`/`block-swap` 只替换块域，没有覆盖 VFS/FS 域替换。

建议：

- P3 的域替换屏障：换域前 drain 在途 `get_page`；
- 失效并回收旧页缓存；
- 或禁止在有活动文件映射时替换 VFS/FS 域。

### C4. `MAP_FIXED` 不撤销旧页表

相关代码：`domains/common/task/task/src/syscall/mmap.rs` 的 `MAP_FIXED`
分支。

问题：

- 该分支只拆分/更新 `MMapRegion` 元数据，没有 unmap 旧范围里已有的 PTE；
- 新映射可能继续看到旧文件/旧页的数据。

这是既有问题，不是本轮引入，但和页缓存叠加后更容易观察到。

建议：

- 覆盖前逐页 `address_space.unmap` 旧范围；
- 或拒绝覆盖已有映射的 `MAP_FIXED`，返回 `EINVAL`。

### C5. 偏移预留的并发短读/错误回退

相关代码：`domains/common/vfs/vfs/src/lib.rs` 的 `vfs_read`/`vfs_write`。

当前实现：

```text
pos_lock 下取 pos、预留 want 字节、更新 pos
释放锁，执行 I/O
短读/错误时在 pos_lock 下回退未使用部分
```

问题：

- 普通静态文件正确；
- 并发 `read` 与 `truncate`、短读或 I/O 错误重叠时，回退计算可能让
  后续读的偏移略有偏差；
- 没有 sleepable 的文件偏移锁，不能在整个 I/O 期间串行化。

建议：

- 实现可睡眠的 per-file offset lock（等待队列 + `wait_now`）；或
- 用显式的 offset reservation 队列，按预留顺序提交结果。

### C6. 特殊文件直接 `File::read/write` 的偏移竞态

相关代码：`domains/common/vfs/vfs/src/kfile.rs` 的 `KernelFile::read`/
`write`。

问题：

- `vfs_read`/`vfs_write` 走预留路径；
- 直接调用 `KernelFile::read`/`write` 的特殊文件路径仍只做
  `meta.pos` 读改写，没有完整串行化；
- 管道/socket 通常不关心偏移，设备文件可能关心。

建议：

- 特殊文件不需要偏移时，明确忽略；
- 需要偏移的设备走同一预留路径，或提供设备自己的并发语义。

## 3. 明确不支持的行为

这些返回错误或按提示忽略，不是静默错误：

- 匿名映射 `MADV_DONTNEED` → `EINVAL`；
- 堆/栈等非 `MMapRegion` 的 `madvise` → `EINVAL`；
- 跨 `MMapRegion` → `EINVAL`；
- `MADV_FREE`、`MADV_PAGEOUT` 等未实现 advice → `EINVAL`；
- `MADV_NORMAL`/`MADV_RANDOM`/`MADV_SEQUENTIAL` 作为纯提示返回 0，
  但范围检查比 Linux 宽松。

## 4. 非正确性问题

- `MADV_WILLNEED` 同步填充，单次最多 1024 页；会阻塞调用线程；
- fatfs extent 表按簇数缓存，大文件占用内存；
- `prefetch_loads` 同时计入普通 `misses`，命中率统计口径需要区分；
- `MADV_NORMAL` 等提示没有影响预读策略；
- 缺少多线程压力测试，`invalidate`/`Loading` 和偏移预留的并发路径
  只做了代码审查和顺序回归。

## 5. 建议修复顺序

1. `MAP_SHARED` 明确拒绝，或实现 `generation` + 反向映射（C1）；
2. 明确 `PageInfo.pa` 的地址语义（C2）；
3. VFS/FS 域替换屏障（C3）；
4. `MAP_FIXED` 撤销旧页（C4）；
5. 可睡眠的文件偏移锁或预留队列（C5）；
6. 特殊文件偏移语义（C6）。

在上述修复完成前，当前分支只对以下范围作正确性承诺：

```text
只读 MAP_PRIVATE 文件映射
恒等映射（PA 可直接作为内核地址使用）
推理过程中不替换 VFS/FS 域
不写已映射文件
```
