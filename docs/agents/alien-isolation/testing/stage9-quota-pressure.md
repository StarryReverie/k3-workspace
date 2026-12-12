# 阶段 9：内存压力与配额

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
记录时间：2026-12-12
相关文档：[`memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage8-rmap-revoke.md`](stage8-rmap-revoke.md)、
[`stage5-swap.md`](stage5-swap.md)

本阶段把“帧耗尽时 panic”改成“域页分配返回失败”，并给 VFS/virtmem
增加低水位回收入口。

## 1. 配额参数

| 常量 | 值 | 作用 |
|---|---|---|
| `FRAME_RESERVE` | 2048 帧（8 MiB） | 保留给 TCB/内核关键分配，域分配不得越过 |
| `DOMAIN_FRAME_PERCENT` | 75% | 单个域最多占用的总帧比例 |
| `FRAME_PRESSURE_HEADROOM` | 512 帧（2 MiB） | VFS/virtmem 低水位回收阈值 |

这三个值在 `domain-lib/config/src/lib.rs`。

`FRAME_RESERVE` 是全局硬边界：`try_alloc_frames` 在分配前检查
`free >= num + FRAME_RESERVE`。`DOMAIN_FRAME_PERCENT` 是域间公平的第一版
保护：所有进程共享 task 域预算，因此它不是按进程的配额。

## 2. 可失败分配

### TCB

新增：

```rust
pub fn try_alloc_frames(num: usize) -> Option<*mut u8>;
pub fn try_alloc_frame_trackers(count: usize) -> Option<FrameTracker>;
```

`alloc_frames` / `alloc_frame_trackers` 保留给内核关键路径，仍然 panic；
`try_*` 供域分配使用。

`CoreFunction` 增加：

```rust
fn try_sys_alloc_pages(&self, domain_id: u64, n: usize) -> Option<*mut u8>;
fn frame_budget(&self, domain_id: u64) -> usize;
```

`sys_alloc_pages` 现在调用 `try_sys_alloc_pages`，失败返回空指针，不再在
TCB 内 panic。`frame_budget` 返回全局剩余帧与域剩余预算的较小值。

### 域侧

`basic::FrameTracker::try_new` 使用 `try_alloc_raw_pages`；`new` 保留原
行为，失败时 panic 并带分配页数。

域堆 `HeapAllocator::alloc` 在 `alloc_pages` 返回空时返回空指针，不再
`assert`。这保证 TCB 不会因为域堆扩张失败而 panic，但普通 `Box`/`Vec`
分配失败仍可能由调用方的分配错误处理器终止域。

### 已接入的路径

| 路径 | 行为 |
|---|---|
| `mmap(MAP_ANONYMOUS)` | 先查 `frame_budget`，再逐页 `try_new`；失败删除 region 并返回 `ENOMEM` |
| `brk` / `extend_heap` | 先查预算；失败不改变 heap，返回 `ENOMEM` |
| ELF 加载 / 用户栈 / trap context | 使用 `try_new` 和 `map_err(ENOMEM)` |
| 任务页表分配器 | `alloc_frame` 返回 `None`，由 `map` 转成 `ENOMEM` |
| VFS 页加载 | `FrameTracker::try_new(1)`；失败返回 `ENOMEM` |
| swap-in / swap 缺页 | `try_new`；`Swapped` 失败时把 slot 放回页状态 |

## 3. 压力回收

### VFS

`load_page` 分配失败前，`get_or_load` 在 cache miss 时调用
`relieve_pressure`：

- `frame_budget < FRAME_PRESSURE_HEADROOM` 时，强制淘汰未映射的
  `Ready`/`Failed` 页；
- 单次最多淘汰 64 页，避免长时间占用页缓存锁；
- 仍然不够时，本次加载返回 `ENOMEM`，下一次缺页继续回收。

### virtmem

`reclaim_resident_inner(force)` 增加 `force` 参数：

- 普通换入达到 resident 上限时用 `force=false`；
- swap-in 分配帧返回 `ENOMEM` 时用 `force=true`，即使还没到 resident
  上限也尝试换出 swap 页；
- 强制回收没有候选时返回 0，由上层返回 `ENOMEM`，不再把“无页可回收”
  当成错误。

## 4. 统计

`/proc/meminfo` 新增：

```text
MemDomains      已归到各域的页
MemKernel       已用页中未归域的部分（内核/页表等）
MemReserved     8 MiB
MemAvailable    可分配给域的帧（free - reserve）
```

`/proc/vmpolicy` 和 `/dev/vmpolicy` 新增：

```text
frame_budget     当前 virtmem 域剩余可分配帧
frame_reserved   FRAME_RESERVE
```

`VirtMemStats` 同步增加 `frame_budget`、`frame_reserved` 字段。

## 5. 验证

新增场景 `mmap-enomem`：

- 读取 `MemTotal/MemReserved/MemAvailable`；
- 请求 2 倍物理内存的匿名映射，必须返回 `ENOMEM`；
- 请求 80% 物理内存的匿名映射，必须被 75% 域预算拒绝，而不是分配器耗尽；
- 随后映射 16 页并读写，确认系统仍可用；
- 失败请求不应改变 `MemAvailable`。

```text
C_FRAMEQ_OK total=2028764 available=1887588 reserved=8192 \
    huge=4294967296 over_domain=1661963468 after=1887580
C_FRAMEQ_DONE rc=0
```

完整回归：

```text
PASS proj59 qemu: 31 scenarios
```

llama2.c：

```text
OUTPUT: Once upon a time, there was a
achieved tok/s: 233.333333
```

日志：`logs/tests/20261212-224330-proj59-*.log`。

## 6. 限制

- 域堆的普通 `Box`/`Vec` 分配失败仍可能触发分配错误终止；本阶段只保证
  页面/swap 分配路径返回 `ENOMEM`。
- `fork`/`clone_vm_space`、`extend_thread_vm_space` 仍使用 panic 版
  `FrameTracker::new`；内存耗尽时 fork 可能 panic。这是后续工作。
- 域预算按域而不是按进程，单个进程可以耗尽整个 task 域预算。
- `try_sys_alloc_pages` 的域预算检查与实际插入不是同一个原子操作，并发
  分配可能少量越界。
- 全局低水位回收已实现，但没有直接制造“多域同时接近耗尽”的压力场景；
  需要可配置全局上限或更小内存的板端/压力测试。
- swap 后端仍是 RAM 槽，回收只释放 virtmem/swap 的驻留帧，不产生真实
  块设备 I/O。
