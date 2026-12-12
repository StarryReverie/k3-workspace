# swap 后续加固：DONTNEED 与 CLONE_VM

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
记录时间：2026-12-12
相关文档：[`stage7-policy.md`](stage7-policy.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage5-swap.md`](stage5-swap.md)

本文记录阶段 7 合并后的两项 swap 加固：

1. `MAP_SWAP` 区域的 `MADV_DONTNEED`；
2. `CLONE_VM` 线程并发缺页/换出的压力场景。

## 1. MADV_DONTNEED

### 语义

对 `MAP_SWAP` 区域的 `[addr, addr + len)`：

- 已驻留页：撤销 PTE、释放帧，页回到 `Absent`；
- 已换出页：释放 slot，页回到 `Absent`；
- 下一次访问按 `Absent` 重新零填。

不释放 swap object 本身；`munmap` 仍负责销毁对象。

### 接口

`VirtMemDomain` 新增：

```rust
fn discard_swap_pages(
    &self,
    object: SwapObjectId,
    start: u64,
    count: u64,
) -> AlienResult<u64>;
```

返回实际丢弃的页数（驻留 + 已换出）。

### 状态机

```text
Ready   -> Revoking -> (revoke PTE) -> Absent
Swapped -> Revoking -> (free slot)  -> Absent
Absent  -> 不变
```

- 进入时检查 `swap_object.busy`、`Loading`、`Revoking`，冲突返回 `EBUSY`；
- 所有目标页先标 `Revoking`，阻止并发 `get_swap_page`；
- 释放锁后对 `Ready` 页调用 `task.revoke_pages`；
- 重新持锁检查 `map_refs`；任一页仍有映射引用就把整批恢复原状态并返回
  `EBUSY`；
- 成功时取出帧、收集 slot，放锁后再 drop/free。

`get_swap_page` 也增加 `swap_object.busy` 检查，避免与 discard/swap-out
同时进入同一对象。

### 任务侧

`do_madvise_dontneed` 对 `swap_object.is_some()` 的区域走：

```text
计算对象页范围 -> 放掉 mmap 锁 -> discard_swap_pages
```

不在持 `mmap` 锁时做跨域调用。文件区域仍走原来的 unmap + rmap + VFS
invalidate 路径。

### 验证

场景 `swap-dontneed`：

```text
C_SWAPD_OK pages=8 objects_before=0
C_SWAPD_DONE rc=0
```

覆盖：

- 4 个驻留页 `DONTNEED` 后 `swap_resident` 归零，再读回 0；
- 8 个页 `PAGEOUT` 后 `swap_slots_used == 8`；
- 再 `DONTNEED` 后 slot 归零，再读回 0；
- `munmap` 后 `swap_objects` 回到原值。

## 2. CLONE_VM 并发

新增场景 `swap-thread`：

- 两个 `pthread` 线程共享一个 64 页 `MAP_SWAP` 区域；
- 每个线程反复写自己的 32 页；
- 主线程同时循环调用 `MADV_PAGEOUT`；
- `pthread_join` 后逐页校验每个线程的固定 pattern。

```text
C_SWAPTHREAD_OK pages=64 rounds=20 busy=0
C_SWAPTHREAD_DONE rc=0
```

该场景覆盖：

- `CLONE_VM` 下同一地址空间的并发缺页；
- `swap_out` 的 PTE 撤销与线程写并发；
- 换出后重新换入的数据一致性；
- 回收竞争返回 `EBUSY` 时调用方重试。

`busy=0` 表示本次运行没有遇到换出竞争；测试允许 `EBUSY` 并继续，所以下次
运行出现 `busy>0` 也属于通过。

## 3. 回归

```text
PASS proj59 qemu: 26 scenarios
```

新增两个场景，其他 24 个保持通过；llama2.c 输出正常。

日志：`logs/tests/20261212-211707-proj59-swap-dontneed.log`、
`logs/tests/20261212-211707-proj59-swap-thread.log`。

## 4. 限制

- `discard_swap_pages` 遇到在途换出/换入返回 `EBUSY`，用户态需要重试；
- 丢弃是整批保守处理：任一页 revoke 不完整就整批回滚，不做部分成功；
- 没有 discard 事件；策略执行器只能通过统计变化观察；
- `swap-thread` 只有 2 线程、64 页、20 轮，不能替代长时间压力测试；
- 文件写与缺页并发的 `REVOKE-9` 仍未覆盖。
