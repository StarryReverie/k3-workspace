# 内存对象与页面管理实施顺序

日期：2026-12-11
状态：阶段 0–10 已完成（阶段 10 待合并）；工作记录，不作为对外正式文档；异步运行时暂缓
范围：`design2.md`、`virtmem-domain-design.md`、`swap-domain-design.md` 的机制落地顺序，
从 task rmap 到策略执行器。异步完成队列、跨域 future 与 swap 异步回写不在本期

相关文档：[`design2.md`](../../../../design2.md)、
[`virtmem-domain-design.md`](../../../../virtmem-domain-design.md)、
[`swap-domain-design.md`](../../../../swap-domain-design.md)、
[`vfs-page-cache.md`](vfs-page-cache.md)、
[`pagecache-known-issues.md`](pagecache-known-issues.md)、
[`policy-executor.md`](policy-executor.md)、
[`../testing/stage10-board-acceptance.md`](../testing/stage10-board-acceptance.md)、
[`llm-prefetch.md`](llm-prefetch.md)

## 1. 结论

实施顺序按正确性依赖排列，不按功能分组：

```text
基线 → task rmap → task.revoke_pages → VFS 页缓存
     → virtmem 骨架 → swap 后端与 SwapObject
     → swap 域抽取（可选） → 策略 ABI 与控制面
     → 配额与可观测性 → 实际策略执行器 → 上板验收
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
| 7 | 策略 ABI 与控制面 | 4、5 | `/dev/vmpolicy` 完整；事件、计划、默认行为；执行器失效回默认行为（实际执行器在阶段 9C） |
| 8 | rmap/revoke 正确性收口 | 2、3、7 | TLB 语义有结论；stale rmap 条目清理并计数；文件写与缺页并发压力通过 |
| 9 | 内存压力与配额 | 5、7、8 | 全局帧配额与优雅 `ENOMEM`；压力回收响应全局压力；无数据丢失 |
| 9B | 可观测性与策略输入 | 7、9 | 文件/匿名 region 驻留统计可从 `/dev/vmpolicy` 读到；VFS 事件可用；统计口径一致 |
| 9C | 实际策略执行器 | 7、9B | 事件驱动的执行器闭环；合成负载与 llama2 有可测收益；失效后回默认行为 |
| 10 | 上板验收 | 9、9B、9C | K3 1/2/8 核、TLB 语义、长时间压力与执行器负载通过 |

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

### 阶段 7：策略 ABI 与控制面

状态：已完成，记录见 [`../testing/stage7-policy.md`](../testing/stage7-policy.md)。
事件 ABI 已按 `design.md` 对齐为 104 B（`faults/seq_run/hit/miss/dirty/idle`
等字段），`vma_id` 暂等于 `region_id`。

- `/dev/vmpolicy` 完整实现：`SETUP`、`SUBMIT`、`CANCEL`、`SNAPSHOT`、`KEEPALIVE`、`STATS`。
- 事件来自 task、VFS、virtmem；计划在 virtmem 协调，文件页计划交给 VFS，swap 页计划留在 virtmem。
- 默认行为：文件缺页 `task -> VFS`（默认不预取），swap 缺页 `task -> virtmem`；
  执行器失效后回默认行为。
- 示例策略：Sequential、Resident、Default；阶段 7 只验证计划参数的效果
  （文件预取、swap 驻留），真实的事件驱动执行器在阶段 9C。
- `CANCEL` 第一版只实现 `KEEP_PAGES`；`DRAIN`/`REBIND`/`DROP_*` 后续补。

出口条件：控制面能注册、提交计划、取消并恢复；计划参数效果可测；
真实执行器在阶段 9C 验收。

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

### 阶段 9：内存压力与配额

状态：已完成，记录见 [`../testing/stage9-quota-pressure.md`](../testing/stage9-quota-pressure.md)。

- TCB 全局帧硬上限：分配失败返回错误而不是 panic；接口按 `VIRTMEM-1` 落地。
- VFS/virtmem 预算与全局配额联动：swap resident/slot 之外的池耗尽也能触发回收或
  优雅失败。
- 压力回收响应全局帧压力，而不是只看 swap resident 上限（`VIRTMEM-22`）。
- 统计口径按用途拆分（`OBS-1/2`），为策略执行器提供可信输入。

出口条件：帧耗尽路径返回 `ENOMEM`；压力下有回收、无数据丢失；分配器不再
因用户可控内存耗尽而 panic。

### 阶段 9B：可观测性与策略输入

状态：已完成，记录见 [`../testing/stage9b-observability.md`](../testing/stage9b-observability.md)。

- 文件/匿名 region 的 resident/swapped 统计（`VIRTMEM-27`），让执行器只靠
  `/dev/vmpolicy` 就能做决策。
- VFS 原生事件上报（`VIRTMEM-23`），不再由 task 事后补发。
- 事件种类覆盖 `REGION_CREATE/DESTROY`、`FAULT`、`PREFETCH`、`SWAP_IN/OUT`、
  `PRESSURE`；校验 `sampling_ms` 的事件合并效果。
- VFS 失效事件由 VFS 原生推送；热替换后的按域统计（`OBS-6`）仍留在 known issues。

出口条件：`/dev/vmpolicy` 快照与 `/proc/pagecache`、`/proc/rmap` 的对应计数
一致；执行器不需要读旁路 procfs 就能判断文件页/swap 页驻留。

### 阶段 9C：实际策略执行器

状态：已完成，详细设计见 [`policy-executor.md`](policy-executor.md)，
测试记录见 [`../testing/stage9c-policy-executor.md`](../testing/stage9c-policy-executor.md)。

- 用户态 Rust 策略运行时，`Policy` / `PolicyFactory` / `PolicyRegistry`；
  第一版 in-process agent，只作用于自己的 pid/地址空间。
- `SETUP` 直接建立按 pid 的 `FAULT` 订阅，不依赖 `depth=0` 计划。
- 随应用启动，轮询/读取事件；agent 固定到独立 hart，避免和单线程工作负载
  抢同一个核。
- 按 region 维护访问历史，检测顺序/随机模式，动态提交/取消 Sequential 计划。
- 根据 swap 事件与驻留统计维护 Resident 计划，冷区域回默认行为。
- `KEEPALIVE`、epoch、租约失效与执行器退出恢复。
- 合成顺序/随机/混合负载、llama2 模型 mmap、MAP_SWAP 热冷区域四类验收。

出口条件：执行器能根据事件完成“提交 → 观察 → 取消/切换”的闭环；顺序阶段
预取命中上升、随机阶段不做大量无效预取；llama2 输出一致且稳态不退化；
执行器退出后计划在租约内失效。

### 阶段 10：上板验收

状态：**已完成，待合并**，测试记录见
[`../testing/stage10-board-acceptance.md`](../testing/stage10-board-acceptance.md)。

- K3 1/2/8 核启动、shell、存储回归。
- 确认板端固件的 RFENCE 完成语义；若不同步，补完成屏障（`REVOKE-3` 的
  板端结论）。
- 长时间压力：文件写/缺页、swap、执行器负载。
- 全局配额、优雅 `ENOMEM`、执行器退出的板端行为。
- 与 QEMU 对照 llama2 输出、吞吐和内存统计。

出口条件：板端无 panic、无泄漏；压力后 rmap/swap/配额计数回到基线；
执行器负载下数据正确；llama2 输出一致。

板端结果：K3 1/2/8 核 shell 通过，`mem-suite-2`、`policy-suite-2`、
`storage-read` 和 `smp8-stress` 通过；K3 固件 RFENCE 同步语义仍待确认，
记录在 `REVOKE-11`。

## 4. Gate 与待定决策

| Gate | 位置 | 不通过时的处理 |
|---|---|---|
| A | 阶段 2 之后 | 暂停 VFS 改造，先修 rmap/revoke 与 SMP TLB |
| B | 阶段 3 之后 | 不进入 swap；先修页缓存正确性与热替换 |
| C | 阶段 5 之后 | 不进入策略；先修 swap 数据一致性与 slot 泄漏 |
| D | 阶段 9C 之后 | 不进入上板；先补执行器闭环、统计口径或失效恢复 |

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
- 系统级/跨进程策略执行器：阶段 9C 先做 in-process agent；要服务其他进程需要
  新的 ABI、capability 和跨地址空间事件，单独立项。
- `CANCEL` 的 `DRAIN`、`DROP_CLEAN`、`DROP_ALL_CLEAN`；阶段 9C 只依赖
  `KEEP_PAGES`。
- 默认文件预取：仍关闭，只有执行器显式提交 Sequential 计划才预取。
