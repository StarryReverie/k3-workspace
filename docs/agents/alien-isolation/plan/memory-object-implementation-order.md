# 内存对象与页面管理实施顺序

日期：2026-12-11
状态：阶段 0–8 已实现；工作记录，不作为对外正式文档；异步运行时暂缓
范围：`design2.md`、`virtmem-domain-design.md`、`swap-domain-design.md` 的机制落地顺序，
从 task rmap 到策略执行器。异步完成队列、跨域 future 与 swap 异步回写不在本期

相关文档：[`design2.md`](../../../../design2.md)、
[`virtmem-domain-design.md`](../../../../virtmem-domain-design.md)、
[`swap-domain-design.md`](../../../../swap-domain-design.md)、
[`vfs-page-cache.md`](vfs-page-cache.md)、
[`pagecache-known-issues.md`](pagecache-known-issues.md)、
[`llm-prefetch.md`](llm-prefetch.md)

## 1. 结论

实施顺序按正确性依赖排列，不按功能分组：

```text
基线 → task rmap → task.revoke_pages → VFS 页缓存
     → virtmem 骨架 → swap 后端与 SwapObject
     → swap 域抽取（可选） → 策略 ABI 与执行器
```

原则：

1. 先做能证明“撤销后没有悬空 PTE”的底座，再做回收、swap 和策略。
2. 每个阶段都能单独验收；前一阶段不通过，不进入下一阶段。
3. 先在 QEMU 单核验证正确性，再做多核，最后上 K3；性能结论只取板端数据。
4. 不修改 `design.md` 的目标与访存分析；本文只记录落地顺序。

## 2. 阶段总表

| 阶段 | 内容 | 依赖 | 出口条件 |
|---|---|---|---|
| 0 | 基线固化与观测 | 无 | QEMU/K3 基线、llama2.c 260K 输出一致；页状态、按域帧记账计数可用；rmap/revoke 计数随阶段 1、2 加入 |
| 1 | task 全局 rmap | 0 | `space_id` 分配；文件缺页注册；`munmap`/`madvise`/`exit`/`execve`/`clone` 维护；fork/clone 后一致 |
| 2 | `task.revoke_pages` | 1 | 查 rmap、清 PTE、TLB、drop 引用；撤销后无悬空 PTE，`map_refs` 归零 |
| 3 | VFS 页缓存改造 | 2 | `Retired/Revoking` 状态；`get_or_load` 检查退休页；`invalidate` 扫描两侧；映射页走 revoke |
| 4 | virtmem 域骨架 | 3 | 新域可启动；`get_swap_page` 返回 `ENOSYS`；配额记账与 `/dev/vmpolicy` 桩可用 |
| 5 | swap 后端与 SwapObject | 4 | `slot_map`、swap-out/in、匿名大块按需缺页、PTE 侧表；数据正确、slot 无泄漏 |
| 6 | 抽取 swap 域（可选） | 5 | 接口稳定后把 slot/IO 搬入独立域；同一组 swap 测试通过 proxy 重跑 |
| 7 | 策略 ABI 与执行器 | 4、5 | `/dev/vmpolicy` 完整；事件、计划、默认行为；执行器失效回默认行为 |
| 8 | rmap/revoke 正确性收口 | 2、3、7 | TLB 语义有结论；stale rmap 条目清理并计数；文件写与缺页并发压力通过 |

## 3. 阶段说明

### 阶段 0：基线固化与观测

- 固定 QEMU 1/2/8 核与 K3 2/8 核的启动、shell、存储与 llama2.c 260K 场景。
- 扩展现有统计：VFS 页状态、`map_refs`、按域帧记账；rmap 条目数和 revoke 次数随阶段 1、2 加入。
- 不改变行为；先记录冷/热 cache 的加载时间、缺页次数和吞吐。

出口条件：同一输入下输出与当前基线一致，统计字段能复现。

### 阶段 1：task 全局 rmap

- 每个 `VmSpace` 分配稳定的 `space_id`；`CLONE_VM` 共享。
- rmap 的键为 `(ObjectKey, page_index)`，值为映射列表 `(space_id, va, generation)`。
- 文件缺页成功映射后注册；`munmap`、`madvise(DONTNEED)`、`exit`、`execve`、`clone` 时维护。
- 先只做注册、注销和查询，不改变缺页与回收行为。

出口条件：rmap 在 fork/clone/munmap/exit/execve 后一致；文件页重复映射的条目数量正确。

### 阶段 2：task.revoke_pages

- 两阶段：先查 rmap 并释放 rmap 锁，再按地址空间清 PTE、收集引用，最后 drop。
- 接口形状按 `virtmem-domain-design.md` 的 `revoke_pages(object, start, count, generation)`；
  阶段 8 改为一次调用携带 `(page index, generation)` 列表。
- 先单核用本地 `sfence.vma` 验证；多核补远程 fence/IPI，再进入阶段 3 的 SMP 测试。
- 不持 `address_space` 锁 drop 引用，不持页缓存锁调用 task。

出口条件：撤销后没有悬空 PTE；映射引用正确归零；并发 revoke 与缺页无死锁。

### 阶段 3：VFS 页缓存改造

状态：已完成，记录见 [`../testing/stage3-page-cache.md`](../testing/stage3-page-cache.md)。

- `get_or_load` 检查 `Retired/Revoking`；`invalidate` 同时扫描 `pages` 与 `retired`。
- 已映射页先调用 `task.revoke_pages`，等 `map_refs == 0` 后释放。
- `CachedPageRef` 的键从 `PageKey` 扩展为 `ObjectKey`，为 swap 页 drop 到 virtmem 留接口。
- 保留现有热替换屏障；进入替换前拒绝新查找，等映射页和在途加载结束。

出口条件：`pagecache-known-issues.md` 的回归全部通过；llama2.c 260K 输出正确；
write/truncate 后旧 PTE 不再指向旧页。

### 阶段 4：virtmem 域骨架

状态：已完成，记录见 [`../testing/stage4-virtmem.md`](../testing/stage4-virtmem.md)。

- 新建 virtmem 域并注册 proxy；先只提供 `get_swap_page`/`put_page` 桩，返回 `ENOSYS`。
- 建立 swap 对象元数据、配额计数和事件源；`/dev/vmpolicy` 先做打开、关闭和版本查询。
- 把 TCB 的全局帧硬上限与按域记账接进来；VFS 文件页预算留在 VFS。

出口条件：新域随系统启动，现有场景无回归；设备节点可打开，配额计数可读。

### 阶段 5：swap 后端与 SwapObject

状态：已完成，记录见 [`../testing/stage5-swap.md`](../testing/stage5-swap.md)。

- 先在 virtmem 内部实现 `SwapBackend`，用 RAM 后端跑通 `alloc_slot`/`free_slot`/`read_slot`/`write_slot`。
- 匿名大块 `mmap` 改为按需缺页并 opt-in 绑定 swap 对象；栈、堆、小对象保持常驻。
- swap-out：`task.revoke_pages` → 分配 slot → 写 slot → 更新 `slot_map` 与 PTE 侧表 → 释放帧。
- swap-in：读 slot → 分配帧 → 安装 PTE → 删除 `slot_map` → 释放 slot。
- 失败时保留可恢复状态：不释放帧，不留悬空 PTE；slot 释放幂等。

出口条件：swap-out/in 后数据正确；`slot_map` 与 free list 一致；多进程与 `CLONE_VM`
下撤销正确；配额不足返回 `ENOMEM`。

### 阶段 6：抽取 swap 域（可选）

状态：已完成，记录见 [`../testing/stage6-swap-domain.md`](../testing/stage6-swap-domain.md)。

- 接口稳定后，把 slot 分配、slot 读写、flush 和统计搬入独立 swap 域。
- virtmem 通过 proxy 调用；swap 不碰 PTE、rmap 和对象策略。
- 热替换时 `slot_map` 由 virtmem 转移，free list 可重建。

出口条件：阶段 5 的测试通过 proxy 重跑；swap 域崩溃或替换时 virtmem 有明确降级行为。

### 阶段 7：策略 ABI 与执行器

状态：已完成，记录见 [`../testing/stage7-policy.md`](../testing/stage7-policy.md)。

- `/dev/vmpolicy` 完整实现：`SETUP`、`SUBMIT`、`CANCEL`、`SNAPSHOT`、`KEEPALIVE`、`STATS`。
- 事件来自 task、VFS、virtmem；计划在 virtmem 协调，文件页计划交给 VFS，swap 页计划留在 virtmem。
- 默认行为：文件缺页 `task -> VFS`，swap 缺页 `task -> virtmem`；执行器失效后回默认行为。
- 示例策略：Sequential、Resident、Default；先验证文件页预取，再验证 KV 换出。

出口条件：策略执行器能注册、提交计划、取消并恢复；文件预取命中率可测；KV 换出在配额压力下生效。

阶段 7 合并后的 swap 加固（`MAP_SWAP` 的 `MADV_DONTNEED`、`CLONE_VM`
并发场景）见 [`../testing/swap-hardening.md`](../testing/swap-hardening.md)。

### 阶段 8：rmap/revoke 正确性收口

状态：已完成，记录见 [`../testing/stage8-rmap-revoke.md`](../testing/stage8-rmap-revoke.md)。

- 确认 OpenSBI 1.x 的 RFENCE 在返回前等待所有目标 hart 完成，并检查 SBI
  错误；失败计入 `/proc/rmap` 的 `tlb_failures`。
- `revoke_pages` 改为批量 `(page index, generation)` 列表，一次失效只广播一次。
- PA/generation 不匹配时精确删除 rmap 条目，不再留在表里等下次缺页覆盖。
- 保留 rmap 作为 fork 懒共享的唯一来源；父页表校验防止 stale 条目误删子页。
- 新增 `revoke-stress`，并把 `swap-thread`、`revoke-stress` 放到 4/8 核。

出口条件：30 个 QEMU 场景通过；压力后 rmap 回到基线；`tlb_failures` 为 0。

## 4. Gate 与待定决策

| Gate | 位置 | 不通过时的处理 |
|---|---|---|
| A | 阶段 2 之后 | 暂停 VFS 改造，先修 rmap/revoke 与 SMP TLB |
| B | 阶段 3 之后 | 不进入 swap；先修页缓存正确性与热替换 |
| C | 阶段 5 之后 | 不进入策略；先修 swap 数据一致性与 slot 泄漏 |

进入阶段 5 前需要定下：

1. swap 后端：裸块/专用分区，还是绕过 VFS 页缓存的 swap file。
2. PTE swap entry：non-present PTE 保留位，还是 task 侧表；当前倾向侧表。
3. 配额执行点：TCB 硬上限加域预算，还是每次分配查询。
4. swap 域抽取时机：本期做，还是先留在 virtmem 内部。

## 5. 可并行的工作

- `/dev/vmpolicy` 的设备节点、`ioctl` 与 `poll` 可以在阶段 4 期间开发。
- `SwapBackend` 的 RAM 实现可以在阶段 2 之后开始，不依赖 virtmem 域。
- 统计与回归脚本贯穿各阶段，不单独占里程碑。
- 文档维护：阶段完成后补对应记录，不改 `design.md` 的既定目标。

## 6. 暂不做

- 异步完成队列、跨域 future、swap 异步回写；`llm-prefetch.md` 第 3 部分继续搁置。
- 可写文件页缓存、COW、共享可写映射、`mremap`。
- swap 压缩、discard/TRIM、swap 优先级。
- 策略执行器的动态加载；本期仍是静态编译。
