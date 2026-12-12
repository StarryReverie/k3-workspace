# VFS 文件页缓存重构规划

日期：2026-12-06
状态：P0–P3 已落地；P4 的 `MADV_DONTNEED`/`MADV_WILLNEED` 已完成；页缓存正确性问题 C1–C6 已在 `pagecache-correctness` 分支修复；阶段 3 起映射页失效改为 retire + `task.revoke_pages`，本文的 retire-only 描述保留为历史记录，见 [`../testing/stage3-page-cache.md`](../testing/stage3-page-cache.md)
范围：把文件页缓存从 task 域收敛到 VFS 域，让 `read()`、mmap 与预取共用同一份
4 KiB 页；`cache_blk` 退回元数据缓存；块层补多块读。可写映射、COW 与写回
放在后续阶段

相关文档：[`llm-prefetch.md`](llm-prefetch.md)、
[`../testing/llama2-c.md`](../testing/llama2-c.md)、
[`../setup/k3-storage.md`](../setup/k3-storage.md)

## 1. 结论

重构前，`llama` 分支上已经有两层文件数据缓存：

- `cache_blk` 的块缓存：64 MiB，按 512 B 扇区组织；
- task 域的页缓存：4 KiB，按 `(inode, page)` 组织，服务文件 mmap。

同一个文件页可能同时存在于两层，预取填一页会污染两层，写路径也没有统一的
失效点。本次重构把它收敛为：

```text
VfsDomain 页缓存（唯一副本，inode + page -> 4 KiB 帧）
  └─ Arc<dyn VfsFile>
       ├─ read_page 默认实现：走 read_at，适用于所有文件系统
       └─ fatfs 覆盖：解析簇链，走块层多块读
            └─ BlkDeviceDomain::read_blocks（抽象块层）
                 └─ cache_blk（元数据/小读）→ 驱动
```

关键边界：

- **VFS 不感知 FAT**。它只调用 `VfsFile::read_page`，fatfs 在自己的实现里
  解析簇链。
- **VFS 不感知块设备**。它不持有块号，也不直接调用 `cache_blk`。
- **task 不拥有文件页**。task 只拿物理地址做非 owning 映射，引用计数留在
  VFS。

## 2. 现状与问题

| 层 | 现状 | 位置 |
|---|---|---|
| task 页缓存 | `(inode, page)` → 4 KiB `FrameTracker`，状态 `Loading/Ready/Failed` | `domains/common/task/task/src/page_cache.rs` |
| mmap 缺页 | `get_or_load` 后映射缓存帧 | `domains/common/task/task/src/syscall/mmap.rs` |
| VFS 读 | `vfs_read_at` 直接调 `VfsFile::read_at`，没有页缓存 | `domains/common/vfs/vfs/src/lib.rs` |
| 块缓存 | 512 B 扇区 LRU，缺页时串行读 8 次；预算 64 MiB | `domains/drivers/cache_blk/cache_blk/src/lib.rs` |
| 桥接 | `FsShimInode` 把 `VfsFile` 调用转发到 `FsDomain` | `domains/common_lib/vfs_common/src/shim.rs` |

问题：

1. mmap 的页最终来自 `read_at`，数据先进入 `cache_blk`，再拷进 task 帧，
   同一页两份。
2. `read()` 只走 `cache_blk`，mmap 只走 task 页缓存，两者互不共享。
3. 预取填页会同时污染两层缓存，淘汰策略互相独立。
4. 写路径只更新 `cache_blk`，已映射的 task 页会变旧。
5. `cache_blk` 的文件数据页会挤掉 FAT 元数据，目录操作变慢。

## 3. 接口变更

### 3.1 VfsDomain

在 `domain-lib/interface/src/vfs.rs` 增加：

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PageKey {
    pub fs: u64,      // 文件系统域名哈希
    pub inode: u64,   // 文件系统域内的 inode
}

#[derive(Clone, Copy, Debug)]
pub struct PageInfo {
    pub pa: usize,
    pub len: usize,
    pub key: PageKey,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PageCacheStats {
    pub pages: u64,
    pub mapped: u64,
    pub loading: u64,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub invalidations: u64,
    pub prefetch_pages: u64,
    pub prefetch_loads: u64,
    pub prefetch_hits: u64,
    pub prefetch_skips: u64,
    pub resident_bytes: u64,
}

pub trait VfsDomain {
    fn get_page(&self, inode: InodeID, page_idx: u64) -> AlienResult<PageInfo>;
    fn put_page(&self, key: PageKey, page_idx: u64) -> AlienResult<()>;
    fn invalidate(&self, inode: InodeID, offset: u64, len: usize) -> AlienResult<()>;
    fn prefetch(&self, inode: InodeID, offset: u64, len: usize) -> AlienResult<usize>;
    fn page_cache_stats(&self) -> AlienResult<PageCacheStats>;
}
```

`PageInfo` 只携带物理地址、长度和缓存键，不携带指针；帧由 VFS 持有，task
只做非 owning 映射。

### 3.2 文件抽象

在 `vfscore::VfsFile` 增加带默认实现的 `read_page`、`read_uncached` 和
`page_cacheable`：

```rust
fn read_page(&self, offset: u64, buf: DVec<u8>) -> VfsResult<(DVec<u8>, usize)> {
    self.read_at(offset, buf)
}

fn read_uncached(&self, offset: u64, buf: DVec<u8>) -> VfsResult<(DVec<u8>, usize)> {
    self.read_at(offset, buf)
}

fn page_cacheable(&self) -> bool {
    true
}
```

- ramfs、devfs 不实现，直接用默认值；
- fatfs 覆盖 `read_page`，避免走块缓存的数据 LRU；
- procfs 覆盖 `page_cacheable` 返回 `false`，动态内容不进页缓存；
- VFS 页缓存只调 `file.read_page`，不关心底下是什么文件系统。

`domain-lib/interface/src/fs.rs` 的 `FsDomain` 增加同样的默认方法，由
`FsShimInode` 转发，保持跨域调用。

### 3.3 块层

在 `domain-lib/interface/src/block.rs` 增加：

```rust
fn read_blocks(&self, start: u32, count: u16, buf: DVec<u8>) -> AlienResult<DVec<u8>>;
```

`cache_blk` 的条目已经是单个 4 KiB 页；文件数据页填充走 `read_uncached`，
不进入数据 LRU，元数据继续走缓存。

“是否保留数据页”的决定放在文件系统实现里，不下沉到 VFS，也不让 VFS 判断
文件系统类型。

## 4. 页缓存内部

```rust
struct CachedPage {
    state: PageState,        // Loading / Ready / Failed
    frame: Option<FrameTracker>,
    map_refs: usize,         // get_page 后尚未 put_page 的引用数
    waiters: Vec<usize>,
    last_used: u64,
    invalidated: bool,
    generation: u64,         // 退役后区分新旧缓存实例
}

struct PageCache {
    pages: BTreeMap<(PageKey, u64), CachedPage>,
    retired: BTreeMap<(PageKey, u64, u64), CachedPage>,
    clock: u64,
    next_generation: u64,
}
```

规则：

- 键为 `(PageKey, page index)`；`PageKey` 由 FS 域名哈希和 FS inode 组成，
  同一文件的不同 VFS 句柄共享缓存；
- `get_page` 命中：`map_refs += 1`，返回 `kva` 和 `generation`；
- 未命中：插入 `Loading`，放锁，调用 `read_page`，完成后置 `Ready` 并唤醒
  waiter；
- 同页并发缺页：后到者登记 waiter，不重复读盘；
- `put_page`：按 `(key, page, generation)` 递减 `map_refs`，不释放、不睡眠；
- 淘汰：`Ready && map_refs == 0`，按 LRU；
- 预算当前为 32 MiB（8192 页），后续做成可配置；
- 写入命中已映射页时，把条目移入 `retired`：旧映射继续持有旧帧，主映射删除
  后后续读取加载新 generation；最后一个映射 `put_page` 后释放退役帧；
- `PageInfo` 分别返回 `pa`（建立 PTE）和 `kva`（VFS 读取）；当前恒等映射下
  两者相等，但 `pa` 不再被当作可解引用地址使用。

### 4.1 统计

页缓存维护 `pages/mapped/loading/hits/misses/evictions/invalidations/
resident_bytes`，通过 `VfsDomain::page_cache_stats` 返回，并由
`/proc/pagecache` 以固定宽度文本导出。`procfs` 的文件通过
`VfsFile::page_cacheable` 返回 `false`，避免动态内容被缓存后读不到新计数。

`RootShimDentry::find` 现在会把查到的子 dentry 放进自己的缓存。此前同一
路径每次打开都会得到新的 FS inode id，导致 `PageKey` 不稳定，同一文件的
第二次 `read()` 仍然未命中。

### 4.2 并发与失败处理

- 内核等待队列把“等待任务”和“先到的唤醒”放在同一把锁下；唤醒早于
  `wait_now` 时记入 pending，等待者下次进入 `wait_now` 立即返回，不会丢失；
- `invalidate` 遇到 `Loading` 页时只设置 `invalidated`，不删除条目；
  加载完成后丢弃结果、唤醒 waiter 并重试；
- `Failed` 页在下一次 `get_or_load` 时移除并重试，LRU 优先淘汰 `Failed`；
- `vfs_read`/`vfs_write` 用可睡眠的 `OffsetGate` 串行化整个“取偏移 → I/O →
  更新偏移”，I/O 期间不持自旋锁，短读按实际字节数推进，不再预留后回退；
- 写入退役已映射页，旧 generation 的 `put_page` 不会误减新页引用；
- VFS 域替换前 `prepare_replace` 检查映射页和在途加载；`REPLACING` 在页缓存
  锁内设置和复查，替换窗口内新页查找返回 `EBUSY`；
- `MAP_FIXED` 覆盖已有映射返回 `EINVAL`，不留下旧 PTE；
- 文件映射拒绝 `MAP_SHARED`；
- `mprotect` 只对已映射页调用 `protect`，避免把未使用 PTE 置为 present；
- `mmap` 的文件 offset 必须页对齐；
- fatfs 缓存整份 extent 表，顺序读取 O(N) 而不是每页 O(N) 扫描；
- `resident_bytes` 只统计持有帧的页，`prefetch_hits` 刷新 LRU。

## 5. 各路径

### mmap

```text
缺页
  → vfs.get_page(inode, page_idx)
  → PageInfo { pa, kva, len, key, generation }
  → CachedPageRef { pa, kva, key, page_idx, generation }
  → 非 owning 映射
```

`CachedPageRef::drop` 调 `vfs.put_page(key, page_idx, generation)`，覆盖
`munmap` 和进程退出。`pa` 只用于 PTE，`kva` 用于内核直接访问。

### read

```text
sys_read
  → vfs_read_at
  → 逐页 get_page
  → 拷贝到用户缓冲
  → put_page（临时引用）
```

普通 read 仍有一次“页缓存 → 用户缓冲”的拷贝，这是 POSIX 语义；mmap 才是
零拷贝。

### write（仍不支持共享映射）

- `write` 走原路径，完成后失效范围内页；
- 未映射页直接删除；已映射页移入 `retired`，旧映射保留旧副本；
- `truncate` 对文件的所有页做同样处理；
- `unlink` 和覆盖目标的 `rename` 在成功后失效目标文件的页；
- 独立 `O_APPEND` 句柄共享追加门，并在写前读取当前 `st_size`；
- mmap 只允许 `PROT_READ` 和 `MAP_PRIVATE`；
- 整页越过 EOF 的缺页返回 `EFAULT`，trap 终止任务；已有映射的 PTE 尚未
  在 `truncate` 时撤销；
- `MAP_SHARED` 返回 `EINVAL`，因为旧映射无法观察其他句柄的写入；
- 第二阶段再做脏页、写回与共享映射。

### madvise

文件映射的 `MADV_DONTNEED`：

```text
madvise(addr, len, MADV_DONTNEED)
  → 校验 addr 页对齐、范围落在一个 file-backed MMapRegion 内
  → 逐页 address_space.unmap(page)
       → CachedPageRef::drop → VFS put_page
  → ShimFile::invalidate_pages(file_offset, len)
       → VFS 只移除 map_refs == 0 的页
  → 映射区域保留，下次访问重新缺页
```

`MADV_WILLNEED`：

```text
madvise(addr, len, MADV_WILLNEED)
  → 校验页对齐、范围在一个 MMapRegion 内
  → file.prefetch(file_offset, len)
       → 逐页 get_or_load + put_page
       → 不建立用户映射
```

- `DONTNEED` 只支持只读文件映射；匿名映射、跨 region 返回 `EINVAL`；
- `WILLNEED` 对匿名映射返回 0（没有后备文件，合法空操作）；
- `NORMAL/RANDOM/SEQUENTIAL` 是纯提示，当前接受并返回 0；
- 其他 advice 显式返回 `EINVAL`，不静默成功；
- 不需要全局 rmap：`DONTNEED` 只影响调用者自己的地址空间；
- `WILLNEED` 单次最多 1024 页，避免同步提示阻塞过久；
- 匿名映射 `DONTNEED` 要等“逐页匿名 VmArea + 零页重填”单独实现。

### prefetch

```text
prefetch(inode, offset, len)
  → 逐页检查状态
       Ready  → prefetch_hits
       Loading/Failed → prefetch_skips
       其他 → 调用 get_or_load 填充，记 prefetch_loads
  → 不建立用户映射，不保留 map_refs
```

`prefetch` 仍同步执行；后续再改成后台任务或 future。`/proc/pagecache`
增加 `prefetch_pages/prefetch_loads/prefetch_hits/prefetch_skips`。

## 6. 分阶段

| 阶段 | 内容 | 状态 | 验收 |
|---|---|---|---|
| P0 | 块层 `read_blocks` 多块读；`cache_blk` 4 KiB 条目 | 已完成 | 一次 4 KiB 读只发一次设备请求 |
| P1 | VFS 页缓存、`get_page/put_page`、mmap 接入、删除 task 页缓存 | 已完成 | llama2 正常；同一页只有一份；退出递减引用 |
| P1b | fatfs 覆盖 `read_page`；块层 uncached 填充 | 已完成 | mmap 页不再进入 `cache_blk` 数据 LRU |
| P2 | `read()` 走页缓存；写路径失效 | 已完成（只读阶段） | read 与 mmap 看到同一份数据 |
| P3 | 统计、淘汰、进程退出、域热替换屏障 | 已完成 | 反复 map/exit，缓存有界且可观测 |
| P4 | `prefetch`、`madvise`、事件环 | `DONTNEED`/`WILLNEED` 已完成；后台预取与事件环待做 | 命中率与加载时间可测 |

实现提交：

- `2015ee5`：页缓存移到 VFS，mmap 接入；
- `3bc3a4a`：fatfs `read_page` + 块层 `read_uncached`；
- `5752df8`：`read()` 走页缓存；
- `95d8c60`：块层一次读整页；
- `7a80a4c`：拒绝可写文件映射；
- `00c8dbc`：页缓存统计与 `/proc/pagecache`；
- `2c25008`：文件映射 `MADV_DONTNEED`；
- `c2a4ec5`：合并 `MADV_WILLNEED`、预取统计、`invalidate`/`Loading`
  竞态、失败页重试、偏移预留、`mprotect`、offset 对齐和 fatfs extent
  缓存修复；
- `f2bb580`：C1–C6 正确性修复（generation 与退役页、PA/VA 分离、域替换
  屏障、`MAP_FIXED` 拒绝覆盖、可睡眠偏移串行化、特殊文件偏移）；
- `1f4f345`：等待队列 pending 唤醒，关闭丢失唤醒；
- `70ab3ae`：`unlink`/覆盖 `rename` 失效页缓存；
- `cca3095`：`O_APPEND` 按当前 EOF 追加；
- `4397eed`：映射越过 EOF 终止任务，不再返回零页；
- `ccba808`：部分读失败返回已复制长度；
- `529df21`：任务退出释放偏移门；
- `d6a66b6`：`PROT_EXEC` 映射补重叠检查。

P0 和 P1 可以并行；P1b 完成后，`cache_blk` 才真正降级为元数据缓存。

## 7. 代码落点

| 文件 | 改动 |
|---|---|
| `domain-lib/interface/src/vfs.rs` | `PageKey`、`PageInfo`、`PageCacheStats`、`get_page/put_page/invalidate/prefetch/page_cache_stats` |
| `domain-lib/interface/src/task.rs` | `do_madvise` |
| `domain-lib/interface/src/fs.rs` | `read_page/read_uncached/page_cacheable` 默认实现 |
| `rvfs-ref/vfscore-ref` | `VfsFile::read_page/read_uncached/page_cacheable` 默认实现 |
| `domains/common_lib/vfs_common/src/shim.rs` | `FsShimInode` 转发与 dentry 缓存 |
| `domains/common/vfs/vfs/src/page_cache.rs` | 页缓存、generation/退役页、预取、统计、替换屏障 |
| `domains/common/vfs/vfs/src/lib.rs` | 实现新接口、PA/VA 转换、替换屏障 |
| `domains/common/vfs/vfs/src/kfile.rs` | 页缓存键、`OffsetGate` 与位置串行化 |
| `domains/common/task/task/src/syscall/mmap.rs` | `get_page`、`CachedPageRef`、`do_madvise` |
| `domains/common/task/task/src/vfs_shim.rs` | 包装 `get_page/put_page/invalidate/prefetch` |
| `domains/common/task/task/src/page_cache.rs` | 删除 |
| `domain-lib/interface/src/block.rs` | `read_blocks` |
| `domains/drivers/cache_blk` | 4 KiB 条目、uncached 入口 |
| `rvfs-ref/fat-vfs-ref` | fatfs 覆盖 `read_page` |
| `domains/fs/procfs/procfs/src/pagecache.rs` | `/proc/pagecache` 统计文件 |
| `domains/common/syscall/syscall/src/task/resource.rs` | `madvise` 转发 |
| `user/capps/madvise.c` | `MADV_DONTNEED` 回归程序 |
| `user/capps/prefetch.c` | `MADV_WILLNEED` 回归程序 |
| `user/capps/pagecache.c` | generation、`O_APPEND`、`MAP_SHARED` 与 `MAP_FIXED` 回归程序 |
| `user/capps/mmap-oob.c` | 映射越过 EOF 的任务终止回归程序 |
| `kernel/src/task/scheduler.rs` | 等待队列 pending 唤醒 |
| `kernel/src/trap/mod.rs` | 缺页无法解析时终止任务 |

`vfs2` 先给默认实现返回 `ENOSYS`，避免破坏现有磁盘加载测试。

## 8. 风险

| 风险 | 处理 |
|---|---|
| `put_page` 在 Drop 里执行 | 只做短临界区递减，不分配、不睡眠、不释放帧 |
| VFS 域热替换 | `prepare_replace` 在有映射页或在途加载时返回 `EBUSY`；窗口内禁止新查找 |
| 锁顺序 | 页缓存锁、FS 锁、块层锁固定顺序；填充不持页缓存锁读盘 |
| 等待唤醒 | 等待队列与 pending 集合同锁；先到的唤醒不会丢失 |
| 偏移门退出 | `do_exit` 通知 VFS 释放 tid，owner 转交下一个 waiter |
| `O_APPEND` | 独立句柄共享追加门，写前读取 `st_size` |
| 映射越过 EOF | 整页在 EOF 后返回 `EFAULT`；任务以退出码 139 结束 |
| `truncate` 后旧映射 | 尚无反向映射可撤销 PTE；只有下一次缺页检查 EOF |
| 部分读错误 | 至少复制一页后返回短读长度 |
| `invalidate` 与 `Loading` | `Loading` 页设置 `invalidated`，加载后重试，不删除 waiter |
| 失败页 | `Failed` 页下一次访问移除并重试，LRU 优先淘汰 |
| 偏移并发 | `OffsetGate` 覆盖整个偏移读写，可睡眠；`dup` 共享；不回退预留 |
| 已映射页写 | 旧页移入 `retired`，旧映射保留旧副本，新读取加载新 generation |
| `put_page` generation | 只递减匹配 generation 的条目，旧映射不能影响新页 |
| `mprotect` 未映射页 | 只对 `query` 成功的页调用 `protect`，VMA 权限先更新 |
| `mmap` offset | 文件映射要求页对齐 |
| `MAP_FIXED` | 覆盖已有映射返回 `EINVAL`；不做部分区域撤销 |
| `MAP_SHARED` | 文件映射返回 `EINVAL` |
| fatfs extent 内存 | extent 表按簇数增长；大文件需评估上限或分段加载 |
| `PageInfo.pa` | 只用于 PTE；内核访问统一走 `kva`，不再依赖恒等映射 |
| 填充仍有一份拷贝 | 接受；`read_page` 只解决块缓存重复，不承诺零拷贝 |
| 写一致性 | 写与 `truncate` 退役已映射页；`unlink`/覆盖 `rename` 失效目标页 |
| `DONTNEED` 范围 | 只支持 file-backed 只读映射；匿名、跨 region、其他 advice 返回 `EINVAL` |
| `WILLNEED` 阻塞 | 同步填充，单次上限 1024 页；后续改后台任务或 future |
| 预算与 OOM | 当前超预算且无可淘汰页时允许继续增长，后续再定 `ENOMEM` 策略 |
| VFS 域堆 | 帧用 `FrameTracker`，不要塞进域堆 `DVec` |
| `vfs2` | 默认 `ENOSYS`，后续按需补 |

C1–C6 的修复细节、验证和剩余非正确性问题记录在
[`pagecache-known-issues.md`](pagecache-known-issues.md)。

## 9. 待定决策

1. 页缓存预算：当前仍是 32 MiB（8192 页），是否提高到 128 MiB 或按 RAM
   比例配置。
2. 统计粒度：当前是全局快照，是否按文件、按进程或按映射拆分。
3. `cache_blk` 预算：文件数据页已不再进入 LRU，但 64 MiB 的块缓存仍然
   只为元数据服务，后续可以缩小。
4. `vfs2` 是否同步实现页缓存；当前只继承默认实现，新接口返回 `ENOSYS`。
5. 写路径放在比赛后还是毕设内完成；当前只失效未映射页。
6. 匿名映射 `MADV_DONTNEED`：是否投入“逐页匿名 VmArea + 零页重填”。
7. `madvise` 的优先级和事件环格式。

## 10. 暂不做

- 可写 mmap、COW 与脏页写回；
- 页缓存跨进程共享之外的复杂回收策略；
- 预取策略守护进程（P4 只做内核入口与统计）；
- `cache_blk` 的异步化与多队列；
- NVMe 与 TCM 路径。
