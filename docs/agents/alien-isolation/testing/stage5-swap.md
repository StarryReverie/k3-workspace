# 阶段 5：swap 后端与 SwapObject

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-12-12
状态：阶段 5 记录；阶段 6 已把 RAM 后端抽到独立 swap 域，见
[`stage6-swap-domain.md`](stage6-swap-domain.md)
相关文档：[`../plan/memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`../../../../virtmem-domain-design.md`](../../../../virtmem-domain-design.md)、
[`stage4-virtmem.md`](stage4-virtmem.md)

本文记录阶段 5：在 virtmem 内部实现 `SwapObject` 页缓存和 RAM `SwapBackend`，
把 opt-in 的匿名大块 `mmap` 改成按需缺页，接上 `MADV_PAGEOUT` 的
swap-out、缺页 swap-in、slot 配额和对象生命周期。

## 1. 语义

- `mmap(..., MAP_PRIVATE | MAP_ANONYMOUS | MAP_SWAP, -1, 0)` 创建一个
  swap 对象；页面不预分配，第一次访问得到零页。
- `MADV_PAGEOUT` 只接受 `MAP_SWAP` 区域：
  - 撤销范围内所有 PTE；
  - 为每页分配 slot，把帧写入 slot，释放帧；
  - 页面状态变为 `Swapped`；
  - slot 不足时整批返回 `ENOMEM`，不撤销、不丢帧。
- 再次访问 `Swapped` 页：分配帧、读 slot、释放 slot、安装 PTE。
- 私有 `fork()` 遇到 `MAP_SWAP` 区域返回 `EINVAL`；`CLONE_VM` 线程共享
  地址空间和对象。
- `execve` 清空旧 `mmap` 区域，旧地址空间析构时销毁 swap 对象。

普通匿名 `mmap` 仍按原有 eager 语义分配，不经过 swap。

## 2. 接口

`VirtMemDomain` 新增：

```rust
fn create_swap_object(&self, capacity_pages: u64) -> AlienResult<SwapObjectId>;
fn destroy_swap_object(&self, object: SwapObjectId) -> AlienResult<()>;
fn swap_out(&self, object: SwapObjectId, start: u64, count: u64) -> AlienResult<u64>;
```

`get_swap_page`/`put_page` 从 `ENOSYS` 改为真实实现。

`VirtMemStats` 新增 `swap_resident`、`swap_swapped`、`swap_slots_used`、
`swap_slots_total`、`swap_pages_limit`，`/dev/vmpolicy` 文本同步输出。

`ObjectKey` 增加 `Swap(SwapObjectId)`；task 的 rmap 和 `MappedPageRef`
同时覆盖文件页与 swap 页。

## 3. 状态与锁

```text
Absent  --缺页--> Ready          // 零帧
Swapped --缺页--> Ready          // 读 slot，释放 slot
Ready   --PAGEOUT--> Revoking
Revoking --revoke 完成、写 slot--> Swapped
Ready/Swapped --destroy--> 释放帧/slot
```

- 所有对象、页面、后端和计数在 virtmem 的 `Mutex<Option<State>>` 内。
- `swap_out` 分三段：
  1. 持锁：收集 `Ready` 页，预留全部 slot，标记 `Revoking`；
  2. 放锁：逐页 `task.revoke_pages(ObjectKey::Swap, ...)`；
  3. 持锁：写 slot、释放帧、置 `Swapped`。
- `get_swap_page` 看到 `Revoking` 返回 `EBUSY`；task 缺页循环 `yield`
  重试，不安装 PTE。
- `destroy_swap_object` 在 `busy`（swap-out 在途）时返回 `EBUSY`；
  `munmap` 销毁失败时保留对象 id，等地址空间析构再销毁。

## 4. RAM 后端与配额

```rust
struct Backend {
    slots: Vec<FrameTracker>,  // 每个 slot 一页
    free: Vec<u64>,
}
```

- 固定 `RAM_SWAP_SLOTS = 256`（1 MiB），virtmem 初始化时预分配槽帧。
- `resident` 页上限 `SWAP_PAGES_LIMIT = 4096`。
- swap-out 先检查并预留全部 slot，不足整批 `ENOMEM`。
- swap-in 先检查 resident 上限，再分配帧。
- 槽帧走 TCB，计入 virtmem 的 `domain_pages`；`swap_slots_used` 和
  `swap_swapped` 可观察。
- RAM 后端不真正省内存（帧→槽帧），只用于验证机制；真实后端在阶段 6。

## 5. task 侧

| 路径 | 行为 |
|---|---|
| `do_mmap` | 识别 `MAP_SWAP`，创建对象，登记 region 和 `AddressSpace.swap_objects`，不映射 |
| `do_load_page_fault` | region 有 `swap_object` 时走 `load_swap_page`：`get_swap_page` → 重校验 region → 映射 WRITE PTE → rmap `ObjectKey::Swap` |
| `madvise(MADV_PAGEOUT)` | 校验范围在单个 swap region 内，调用 `virtmem.swap_out` |
| `do_munmap` | 解映射、删 rmap、删 region、销毁对象；销毁失败时保留 id 到析构 |
| `execve` | 清空 mmap 区域；旧 `AddressSpace` 析构销毁对象 |
| `clone` | 私有 fork 有 swap region 时返回 `EINVAL` |
| `put_page` | 按 `ObjectKey` 分派到 VFS 或 virtmem；延迟队列继续生效 |

`AddressSpace` 的字段顺序为 `id, vm, swap_objects`，保证页表先释放
`MappedPageRef`，再销毁对象。

## 6. 代码落点

| 文件 | 改动 |
|---|---|
| `domain-lib/interface/src/vfs.rs` | `ObjectKey::Swap` |
| `domain-lib/interface/src/virtmem.rs` | 对象/swap-out 接口和新统计字段 |
| `domains/common/virtmem/virtmem/src/lib.rs` | 对象表、页状态、RAM 后端、配额、事件 |
| `domains/common/task/task/src/virtmem_shim.rs` | task 到 virtmem 的调用 |
| `domains/common/task/task/src/syscall/mmap.rs` | `MAP_SWAP`、swap 缺页、`MADV_PAGEOUT`、munmap 清理 |
| `domains/common/task/task/src/resource.rs` | `MMapRegion.swap_object`、`clear`、`has_swap_region` |
| `domains/common/task/task/src/rmap.rs` | `SwapObjectList`、对象析构 |
| `domains/common/task/task/src/task.rs` | exec 清 mmap |
| `domains/common/task/task/src/syscall/clone.rs` | 私有 fork 拒绝 |
| `domains/fs/devfs/devfs/src/vmpolicy.rs` | 新统计字段 |
| `user/capps/swap.c` | 换出/换入、slot 复用、fork 拒绝 |
| `user/capps/swap-quota.c` | slot 配额 `ENOMEM` |
| `user/capps/swap-lifecycle.c` | exec 清理 |

## 7. 验证

```sh
./scripts/test-qemu.py --build all
```

结果：

```text
PASS proj59 qemu: 21 scenarios
```

新增场景输出：

```text
C_SWAP_OK pages=8 rounds=2
C_SWAP_DONE rc=0
C_SWAPQ_OK slots=256 pages=264
C_SWAPQ_DONE rc=0
C_SWAPL_DONE rc=0
```

覆盖：

- 8 页 `MAP_SWAP` 连续两轮写入 → 换出 → rmap 归零 → 读回校验 → slot 归零；
- 264 页换出超过 256 slot 时返回 `ENOMEM`，数据保留、slot 未占用；
- 恰好 256 页换出成功，读回后 slot 释放；
- `execve` 后新镜像 `swap_objects == 0`、`swap_slots_used == 0`；
- 私有 `fork()` 返回 `EINVAL`；
- 原有 18 个场景和 llama2.c 无回归。

日志：`logs/tests/20261212-165136-proj59-swap*.log`。

## 8. 限制

暂不修复的问题见
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)
的 `VIRTMEM-*`。与本阶段直接相关的：

- RAM 后端用帧保存 slot，不真正减少物理内存占用；
- 只有 `MADV_PAGEOUT` 显式触发，没有压力驱动的自动回收；
- 私有 fork + swap 返回 `EINVAL`，没有对象复制/COW；
- `CLONE_VM` 的并发缺页/换出没有压力测试；
- swap 页的 `MADV_DONTNEED` 仍返回 `EINVAL`；
- slot 容量固定 256，真实 swap 后端在阶段 6；
- swap-in/out 同步完成，没有异步 I/O。
