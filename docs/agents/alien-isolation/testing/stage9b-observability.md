# 阶段 9B：可观测性与策略输入

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
记录时间：2026-12-13
相关文档：[`memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage9-quota-pressure.md`](stage9-quota-pressure.md)、
[`stage7-policy.md`](stage7-policy.md)

本阶段补上策略执行器需要的两类输入：

1. File/Anon region 的 resident 统计；
2. VFS 原生的失效事件，以及 `sampling_ms` 事件合并的验证。

## 1. File/Anon 驻留统计

### 接口

`VfsDomain` 新增：

```rust
fn file_page_stats(
    &self,
    inode: InodeID,
    start: u64,
    count: u64,
) -> AlienResult<(u64, u64)>;
```

返回 `(cached, mapped)`：

- `cached`：该页范围在页缓存中持有帧的页数；
- `mapped`：当前仍有至少一个 `get_page` 引用的页数；
- 同时统计 keyed 表和 retired 表。

`page_cache::file_stats` 按 `(PageKey, page_index)` 范围扫描，不修改缓存状态。

### 快照

`policy_snapshot_inner` 改为两段：

1. 在 virtmem `STATE` 锁内收集 region、plan 和 swap 驻留；
2. 释放锁后，对 File region 调用 VFS，对 Anon region 直接使用 region 页数；
3. 最后序列化。

这样避免持 virtmem 锁做跨域 VFS 调用。

| kind | resident | swapped |
|---|---|---|
| `FILE` | 页缓存中该范围的 cached 页数 | 0 |
| `ANON` | `region.pages`（匿名映射按页预分配） | 0 |
| `SWAP` | SwapObject 中 `Ready` 的页数 | SwapObject 中 `Swapped` 的页数 |

File 的 `resident` 表示“页缓存驻留”，不是“当前 PTE 映射数”；执行器可以用 `mapped` 之外的 fault 事件辅助判断。后续若需要严格 Linux `Rss` 语义，可在 ABI 增加字段。

## 2. VFS 原生事件

新增事件号：

```text
VM_POLICY_EVENT_INVALIDATE = 10
VM_POLICY_EVENT_EVICT      = 11
```

`VfsDomain::policy_event` 允许其他域把事件推入执行器队列。VFS 在
`invalidate_range` 完成缓存状态修改后，释放页缓存锁，再对每个共享该
`PageKey` 的 open handle 推送一条 `INVALIDATE`：

```text
type        = VM_POLICY_EVENT_INVALIDATE
region_id   = 0
vma_id      = 0
object_id   = open handle（与 region 快照的 object_id 一致）
offset      = 起始对象页号
pages       = 实际失效条目数
flags       = 0
faults / seq_run / hit / miss / dirty / idle = 0
```

事件结构按 `design.md` 的 104 字节布局；`region_id`/`vma_id` 为 0 表示
object-scoped 事件，`faults/seq_run/hit/miss` 由区域事件携带，
`dirty/idle` 先保留为 0。

该事件不再依赖 task 在调用 VFS 后补发，写/truncate 路径本身就能被执行器看到。

`EVICT` 常量已预留，但页缓存 LRU 淘汰仍只有全局 `evictions` 计数；没有在
淘汰点推送事件，避免在页缓存锁内做跨域调用。这是已知限制。

## 3. sampling 验证

`SETUP.sampling_ms` 会夹到 1000 ms 并随计划下发到 task。文件缺页只有在
`now - last_event_ms >= sampling_ms` 时才发 `FAULT` 事件。

`policy-observability` 用 1 s 采样、16 页连续缺页验证：本次只应看到 1 个
`FAULT` 事件，而不是 16 个。

## 4. 验证

新增场景 `policy-observability`：

- `SETUP`，采样 1000 ms；
- 建 16 页文件映射（从文件第 2 页开始）和 8 页匿名映射；
- 匿名 region 的 resident 必须等于 8；
- `REGION_CREATE` 事件的 `object_id` 必须等于快照 region，`offset` 必须是页号 2，
  `vma_id` 必须等于 `region_id`，`faults/seq_run` 必须为 0；
- 触碰 4 个文件页后，快照里 File region 的 resident 至少为 4；
- 提交文件计划，连续缺页 16 页，`FAULT` 事件数在 `[1, 15]`，offset 在
  文件页 2..18，`faults/seq_run` 必须大于 0；由于 `sampling_ms=1000`，
  扫描前先等待 1100 ms，让订阅者的上一个采样点过期；
- 在文件页 2 写一个字节，必须收到 `INVALIDATE` 事件，且 `object_id` 与
  region 一致、`region_id == vma_id == 0`、`offset == 2`、`pages == 1`。

```text
C_OBS_OK file_region=2 file_resident=4 anon=8 faults=1 invalidates=1 create=1 invalidate_offset=2 sink=0
C_OBS_DONE rc=0
```

原有 `policy-abi`、`policy-prefetch`、`pagecache-revoke` 通过。

## 5. 回归

```text
PASS proj59 qemu: 32 scenarios
```

llama2.c：

```text
OUTPUT: Once upon a time, there was a
achieved tok/s: 411.764706
```

日志：`logs/tests/20261213-011913-proj59-*.log`。

## 6. 限制

- `EVICT` 事件未在 LRU 淘汰点推送；
- File `resident` 是页缓存驻留，不是 PTE 映射数；
- 同一文件的多个 region 按各自 offset/pages 查询缓存，可能重复统计同一页；
- `INVALIDATE` 是 object-scoped 事件，`region_id`/`vma_id` 为 0；执行器按
  `object_id` + 页号匹配 region，必要时换算快照的字节 offset；
- 热替换后的按域统计（`OBS-6`）仍未处理；
- 页缓存/swap/域堆的用途拆分仍未完成（`OBS-2`）。
