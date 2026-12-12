# 阶段 8：rmap/revoke 正确性收口

适用硬件：QEMU `virt`，riscv64，1/2/4/8 个 hart
适用系统：AlienOS `isolation`
记录时间：2026-12-12
相关文档：[`memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage7-policy.md`](stage7-policy.md)、[`swap-hardening.md`](swap-hardening.md)

本阶段处理四个会破坏正确性的问题：

| 编号 | 处理结果 |
|---|---|
| `REVOKE-3` | 确认 OpenSBI RFENCE 同步语义，检查 SBI 返回值，按批广播 |
| `REVOKE-4` | 精确删除 PA/generation 不匹配的 rmap 条目，增加计数 |
| `RMAP-11` | 评估页表扫描方案；不可行，改为父页表校验 + rmap 完整性前提 |
| `REVOKE-9` | 新增文件写与缺页并发的压力场景 |

## 1. TLB 刷新语义

### 结论

QEMU `virt` 使用 `-bios default`，日志显示固件为 **OpenSBI v1.8.1**。
该版本的 RFENCE 实现是同步的：

1. `sbi_tlb_request()` 调用 `sbi_ipi_send_many(..., tlb_event, tinfo)`；
2. `sbi_ipi_send_many()` 在发送完 IPI 后调用 `sbi_ipi_sync()`；
3. TLB 事件的 `sync` 回调是 `tlb_sync()`，它忙等每个目标 hart 把
   per-hart 计数减到零。

因此 `sbi_remote_sfence_vma()` 返回 `SBI_SUCCESS` 时，所有目标 hart 已经执行
完 `sfence.vma`。这比 SBI 规范文字更强：规范只保证“IPI 已发送”，所以换成
只排队 IPI 的固件时，这个假设不成立。

### 代码

- `kernel/src/domain_helper/syscall.rs`：检查 `SbiRet.error`，失败时打印
  `remote sfence.vma failed` 并返回 `false`；
- `domain-lib/corelib`：`remote_sfence_vma()` 改为返回 `bool`；
- `task::revoke_pages`：广播失败时计入 `tlb_failures` 并返回 `EIO`，调用方
  不会把失败当成已完成。

没有增加额外的 IPI ack 协议。上板固件若不是 OpenSBI 1.x 的同步实现，必须
先验证或补完成屏障；`/proc/rmap` 的 `tlb_failures` 是运行时信号。

## 2. 批量 revoke

`TaskDomain::revoke_pages` 的签名从“一个页范围 + 一个 generation”改为：

```rust
fn revoke_pages(
    &self,
    object: ObjectKey,
    pages: DVec<(u64, u64)>, // (page index, generation)
) -> AlienResult<u64>;
```

实现先按 `(page_idx, generation)` 去重，再按地址空间分组，每个地址空间只取一次
锁；全部 PTE 处理完后只做一次本地 `sfence.vma` 和一次 SBI 广播。

调用方：

- VFS `invalidate_range` / `get_or_load`：一次失效产生的所有 retired 页合并成
  一个 `DVec`；
- virtmem `swap_out_inner`：本次换出的全部页合并成一次调用；
- virtmem `discard_swap_pages_inner`：本次丢弃的驻留页合并成一次调用。

大范围写或 truncate 不再按页广播。

## 3. stale rmap 清理

`revoke_pages` 对每个映射做三态处理：

| 条件 | 动作 |
|---|---|
| PTE 不存在，或 PA 与 rmap 记录不同 | 只删除 rmap 条目，不动 PTE |
| PTE 匹配且 `mapping.generation <= requested` | 撤销 PTE，删除 rmap 条目 |
| PTE 匹配且 `mapping.generation > requested` | 保留；这是更新的活映射 |

旧 generation 仍映射同一 PA 时也撤销：该帧已经不可能再从缓存取到，留着
PTE 只会在帧被复用后读到错误内容。

删除使用 `rmap::remove_exact()`，只在 `by_va` 仍记录同一 generation 时删除，
并按 `(space, va, generation)` 清理 `by_page`。不能用 `remove_range`，否则会
误删同一 VA 上后来建立的新映射。

`/proc/rmap` 新增三行：

```text
stale_removed          # 当前地址空间累计
stale_removed_global   # 所有地址空间 + 已销毁空间的累计
tlb_failures
```

`stale_removed` 属于读者当前的地址空间，`execve` 替换地址空间后从零开始；
`stale_removed_global` 跨进程累计，包括地址空间销毁后才清理的条目。
`tlb_failures` 统计固件拒绝的广播。

## 4. fork 懒共享

### 页表扫描方案不可行

私有 fork 的 `clone_vm_space()` 会把所有已映射页复制成匿名帧。要直接识别
文件页，需要在 `VmSpace` 里看到每个 `PhysPage` 的对象身份，但：

- `PhysPage` trait 只有 `phys_addr` 和字节访问，没有对象 key；
- `VmArea::mapper()` 是 `pub(super)`；
- `VmSpace::area_iter()` 只暴露 `VmAreaType` 的 size/permission，不暴露 VA
  范围或页对象。

所以不修改 `vmspace` 依赖就无法做“扫描父页表兜底”。

### 采用方案

保留 rmap 作为唯一来源，并加两道保险：

1. `unmap_cloned_file_pages()` 只处理 `ObjectKey::File` 条目，并重新查询父
   页表；只有父 PTE 仍指向记录的 PA 时才撤销子进程副本；
2. 父 PTE 不匹配的条目按 stale 清理，避免旧条目影响后续 fork。

rmap 条目完整性现在是 fork 懒共享的硬前提：缺页安装 PTE 和 `rmap::insert`
在同一地址空间锁内完成，`munmap`、`revoke`、`execve`、进程退出都会删除条目。
若 rmap 整体丢失，页表扫描方案无法发现，这是本阶段保留的限制。

## 5. 压力测试

### `revoke-stress`

`user/capps/revoke-stress.c`：

- 16 页文件映射，`PROT_READ`、`MAP_PRIVATE`；
- 预缺页后启动 2 个读者线程，反复读整段映射；
- 主线程 40 轮整文件改写，交替写 `A`/`B`；
- 读者只接受 `A` 或 `B`，不允许撕裂值；
- 结束后写 `Z`，逐页校验全部为 `Z`；
- 检查 `/proc/rmap` 的 `space_entries` 回到基线、`tlb_failures == 0`，
  且 `stale_removed_global >= stale_removed`。

```text
C_RSTRESS_OK pages=16 rounds=40 readers=2 base=0 stale=0 stale_global=0
C_RSTRESS_DONE rc=0
```

### SMP 变体

- `swap-thread-smp4` / `swap-thread-smp8`：共享 `MAP_SWAP` 区域在两个线程写、
  主线程 `MADV_PAGEOUT`；
- `revoke-stress-smp4`：文件写与缺页压力放到 4 个 hart。

```text
C_SWAPTHREAD_OK pages=64 rounds=20 busy=0   (smp=4)
C_SWAPTHREAD_OK pages=64 rounds=20 busy=0   (smp=8)
C_RSTRESS_OK pages=16 rounds=40 readers=2 base=0 stale=0 stale_global=0   (smp=4)
```

`busy` 允许大于零，测试只要求最终内容一致。

## 6. 回归

```text
PASS proj59 qemu: 30 scenarios
```

完整回归日志：`logs/tests/20261212-220341-proj59-*.log`。

关键场景输出：

```text
C_RSTRESS_OK pages=16 rounds=40 readers=2 base=0 stale=0 stale_global=0
C_RSTRESS_OK pages=16 rounds=40 readers=2 base=0 stale=0 stale_global=0   (smp=4)
C_SWAPTHREAD_OK pages=64 rounds=20 busy=0                   (smp=4)
C_SWAPTHREAD_OK pages=64 rounds=20 busy=0                   (smp=8)
```

llama2.c 260K 输出正常：

```text
OUTPUT: Once upon a time, there was a
achieved tok/s: 388.888889
```

## 7. 限制

- SBI 同步结论只对 OpenSBI 1.x 成立；K3 固件需单独确认；
- rmap 丢失仍无法通过页表扫描发现，只能依赖插入/删除路径的完整性；
- `stale_removed` 是地址空间生命周期内的累计值，`execve` 后重新计数；地址空间
  销毁后才清理的条目只计入 `stale_removed_global`；
- `revoke-stress` 是短压力（16 页 × 40 轮），不能替代长时间老化测试；
- `mremap` 仍未实现，rmap 的 VA 迁移问题仍在 known issues 中；
- 批量接口一次最多处理一个失效批次，超大 `invalidate_all` 会分配同样大的
  `DVec`。
