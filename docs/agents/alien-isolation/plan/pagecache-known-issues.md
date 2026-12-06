# 页缓存正确性问题与修复记录

日期：2026-12-07
状态：C1–C6 已修复，`pagecache-gen` 场景通过
范围：`madvise-willneed` 分支合并后记录的剩余正确性问题

相关文档：[`vfs-page-cache.md`](vfs-page-cache.md)、
[`llm-prefetch.md`](llm-prefetch.md)、
[`../testing/llama2-c.md`](../testing/llama2-c.md)

## 1. 结论

原记录中的六个正确性问题均已在 `pagecache-correctness` 分支处理：

| 编号 | 问题 | 处理方式 | 状态 |
|---|---|---|---|
| C1 | 已映射页写失效缺失 | 拒绝 `MAP_SHARED`；写入时退役已映射页，旧映射保留自己的帧，后续读取加载新 generation | 已修复 |
| C2 | `PageInfo.pa` 的 PA/VA 混用 | `PageInfo` 同时返回 `pa` 和 `kva`，VFS 用 `vaddr_to_paddr_in_kernel` 转换物理地址 | 已修复 |
| C3 | VFS 域热替换无屏障 | 换域前调用 `prepare_replace`，有映射页或在途加载时返回 `EBUSY`；替换窗口内禁止新页查找 | 已修复 |
| C4 | `MAP_FIXED` 不撤销旧页表 | 拒绝覆盖已有映射的 `MAP_FIXED`，返回 `EINVAL` | 已修复 |
| C5 | 偏移预留的异常回退 | 用可睡眠的 per-open-file turnstile 串行化整个偏移读写；不再预留后回退 | 已修复 |
| C6 | 特殊文件直接 `File::read/write` 的偏移竞态 | `KernelFile::read/write/seek` 使用同一 turnstile；无任务上下文时退化为无门控 | 已修复 |

对应提交：`f2bb580 Fix the remaining page cache correctness issues`。

## 2. 修复细节

### C1. 已映射页写失效

相关代码：

- `domains/common/vfs/vfs/src/page_cache.rs`
- `domains/common/vfs/vfs/src/lib.rs`
- `domains/common/task/task/src/syscall/mmap.rs`
- `domains/common/syscall/syscall/src/mm.rs`

修复：

- `PageInfo` 和 `CachedPageRef` 携带 `generation`，`put_page` 必须带同一个
  generation；
- 写入或 `truncate` 命中 `map_refs > 0` 的页时，不再跳过，而是把该条目从
  主映射移到 `retired` 表：旧映射继续持有旧帧，主映射删除后后续读取会加载
  新内容；
- 最后一个映射调用 `put_page` 后，退役条目被释放；
- 旧 generation 的 `put_page` 不会误减新页的引用计数；
- 文件映射拒绝 `MAP_SHARED`：共享映射必须观察其他句柄的写入，而退役机制只
  保证新读取看到新内容，旧映射仍是私有副本；
- `sys_mmap` 不再把低位的 `MAP_SHARED`/`MAP_PRIVATE` 位截断掉，任务域能正确
  识别映射类型。

`MAP_PRIVATE` 映射在底层文件被写入后看到旧内容，符合 POSIX 对私有映射的
“未指定”语义；`read()` 一定看到新内容。

### C2. PA/VA 分离

相关代码：

- `domain-lib/interface/src/vfs.rs`
- `domains/common/vfs/vfs/src/lib.rs`
- `domains/common/task/task/src/syscall/mmap.rs`

修复：

- `PageInfo` 增加 `kva`：VFS 域可直接解引用的内核地址；
- `pa` 只用于建立 task PTE，由 `basic::vaddr_to_paddr_in_kernel(kva)` 得到；
- `vfs_read_at` 使用 `kva` 读取页内容；
- `CachedPageRef` 用 `kva` 构造访问切片，`phys_addr()` 返回单独的 `pa`。

当前内核仍是恒等映射，两个值相等；接口和代码路径已不再依赖这个巧合。

### C3. VFS 域热替换屏障

相关代码：

- `domain-lib/interface/src/vfs.rs`
- `domains/common/vfs/vfs/src/page_cache.rs`
- `domains/common/vfs/vfs/src/lib.rs`
- `kernel/src/domain_helper/syscall.rs`

修复：

- 新增 `prepare_replace`/`cancel_replace` 接口；
- `prepare_replace` 在页缓存锁内检查 `map_refs > 0` 和 `Loading` 页，并在
  同一临界区设置 `REPLACING`；
- `get_or_load`/`prefetch` 在页缓存锁内复查 `REPLACING`，替换窗口内返回
  `EBUSY`，不会新 pin 一帧；
- 内核在 `sys_update_domain` 的 VFS 分支先调用 `prepare_replace`，替换失败时
  调用 `cancel_replace` 解除屏障；
- 旧域释放前保证没有任务映射其帧。

VFS 域替换仍在 `disk-load` 场景中通过。

### C4. `MAP_FIXED` 覆盖

相关代码：

- `domains/common/task/task/src/syscall/mmap.rs`
- `domains/common/task/task/src/resource.rs`

修复：

- `MMapInfo::overlaps` 检查新范围是否与已有 `MMapRegion` 相交；
- 同时逐页检查地址空间是否已有 `VmArea`；
- 任一命中返回 `EINVAL`；
- 不再使用只拆分元数据、不撤销旧 PTE 的覆盖分支。

### C5. 偏移并发

相关代码：

- `domains/common/vfs/vfs/src/kfile.rs`
- `domains/common/vfs/vfs/src/lib.rs`

修复：

- `OffsetGate` 用短临界区维护 owner 和等待队列，I/O 期间不持自旋锁；
- `vfs_read`/`vfs_write` 在 turnstile 内完成“取偏移 → I/O → 更新偏移”，
  只按实际字节数推进；
- 短读或错误不再需要回退，也不会与另一次操作预留的范围重叠；
- `dup` 共享同一个 `KernelFile`，因此共享 turnstile 和偏移。

### C6. 特殊文件偏移

修复：

- `KernelFile::read`/`write`/`seek` 也使用同一个 turnstile；
- `vfs_read`/`vfs_write` 对没有偏移门控的特殊文件保持 `File::read/write`
  的原有语义；
- 无任务上下文的内部调用退化为不加门控，不影响 VFS 初始化阶段的读取。

## 3. 当前支持范围

```text
只读 MAP_PRIVATE 文件映射
写已映射文件时，映射保留旧副本，后续 read() 看到新内容
MAP_SHARED 文件映射返回 EINVAL
覆盖已有映射的 MAP_FIXED 返回 EINVAL
有映射页或在途加载时拒绝替换 VFS 域（EBUSY）
恒等映射或带偏移的 direct map（PA/VA 已分离）
```

## 4. 仍未处理

这些不属于本轮正确性问题：

- `MADV_WILLNEED` 仍是同步填充，单次最多 1024 页；
- 匿名映射 `MADV_DONTNEED`、堆/栈 `madvise`、跨 region 和未实现 advice
  继续返回 `EINVAL`；
- `MADV_NORMAL/RANDOM/SEQUENTIAL` 仍只是 no-op 提示；
- fatfs extent 表按簇数缓存，大文件占用内存；
- `prefetch_loads` 同时计入普通 `misses`，命中率口径仍需区分；
- 缺少多线程压力测试覆盖 turnstile、退役页与同时 `WILLNEED`/`DONTNEED`；
- `vfs2` 仍使用默认页缓存接口，返回 `ENOSYS`。

## 5. 验证

- `test-qemu.py pagecache-gen`：通过；
- `/tests/pagecache` 输出：

```text
C_PAGECACHE_OK fresh=B mapped=A after=B
C_PAGECACHE_DONE rc=0
```

- `smp-2`、`pagecache`、`madvise-dontneed`、`madvise-willneed`、
  `fat-write`、`disk-load`、`block-swap`：通过；
- `/tests/hello` 与 llama2.c 生成继续正常。
