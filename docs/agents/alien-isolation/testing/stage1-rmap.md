# 阶段 1：task 全局 rmap

适用硬件：QEMU `virt`，riscv64，2、8 个 hart
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-12-11
相关文档：[`../plan/memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage0-baseline.md`](stage0-baseline.md)、
[`llama2-c.md`](llama2-c.md)

本文记录阶段 1：在 task 域建立全局 rmap，只登记和注销映射，不改变缺页
与回收行为。revoke 仍留到阶段 2。

## 1. 数据结构

每个地址空间增加稳定标识：

```rust
pub struct AddressSpace {
    pub id: SpaceId,
    pub vm: VmSpace<VmmPageAllocator>,
}
```

`AddressSpace::new` 从全局原子计数分配 `space_id`；`CLONE_VM` 直接共享
同一个 `Arc<Mutex<AddressSpace>>`，因此线程共享 `space_id`。非
`CLONE_VM` 的子进程创建新地址空间和新的 `space_id`。

rmap 是 task 域内的全局表：

```text
by_page: (ObjectKey, page_index) -> Vec<{ space_id, va, generation }>
by_va:   (space_id, va)          -> (ObjectKey, page_index, generation)
```

`ObjectKey` 当前只有 `File(PageKey)`，swap 变体在 virtmem 落地后加入。
`by_va` 用于按地址范围快速注销，`by_page` 供阶段 2 的 revoke 查询。

## 2. 维护点

| 事件 | 处理 |
|---|---|
| 文件缺页 | `do_load_page_fault` 映射成功后按 `(key, page_index)` 登记 `va` 和 `generation` |
| `munmap` | 撤销 PTE 后按 `[start, start+len)` 注销 |
| `madvise(DONTNEED)` | 撤销 PTE 后按 `[addr, end)` 注销 |
| `clone(CLONE_VM)` | 共享地址空间，不复制 rmap |
| `clone` 无 `CLONE_VM` | 克隆页表后复制父空间的 rmap，使用新的 `space_id` |
| `execve` | 新地址空间替换旧地址空间；旧 `AddressSpace` 的 `Drop` 清空旧 rmap |
| 进程/线程退出 | 最后一个 `Arc` 释放时由 `AddressSpace::Drop` 清空 |

`execve` 在释放地址空间锁之后再丢弃旧 `AddressSpace`，避免 rmap 清理在
地址空间锁内执行。非 `CLONE_VM` 的克隆在父地址空间锁内复制 rmap，避免
并发缺页把页表里不存在的页带进子空间。文件缺页在读文件后重新取 `mmap`
锁校验区域，再在地址空间锁内完成 PTE 安装和 rmap 登记，避免 `munmap`
并发删除后才补上登记。

## 3. 观测

`/proc/rmap` 读取当前任务的计数：

```text
space_entries                             1
global_entries                            1
```

`space_entries` 是当前地址空间的 VA 映射数，`global_entries` 是所有地址空间
的 VA 映射数。

## 4. 验证

```sh
./scripts/test-qemu.py --build baseline pagecache pagecache-gen \
    madvise-dontneed rmap-fork
./scripts/test-qemu.py --build smp-8
```

结果：

```text
PASS baseline
PASS pagecache
PASS pagecache-gen
PASS madvise-dontneed
PASS rmap-fork
PASS smp-8
PASS proj59 qemu: 6 scenarios
```

新增检查：

- `pagecache.c` 在文件页缺页后要求 `space_entries == 1`，`munmap` 后要求
  `space_entries == 0`。
- `madvise.c` 在缺页后要求 1，`DONTNEED` 后要求 0，重新缺页后要求 1，
  `munmap` 后要求 0。
- `rmap-fork.c` 在 fork 前记录 global 计数，子进程要求自己的
  `space_entries == 1`，子进程退出后父进程的 global 计数回到 fork 前的值。

日志：
`logs/tests/20261211-103257-proj59-pagecache.log`、
`logs/tests/20261211-103012-proj59-madvise-dontneed.log`、
`logs/tests/20261211-103012-proj59-rmap-fork.log`、
`logs/tests/20261211-103237-proj59-smp-8.log`。

llama2.c 260K 在 2 核 QEMU 复跑，`achieved tok/s: 225.806452`，只用于确认
没有回归。

## 5. 限制

暂不修复的问题统一记录在
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)，
下面只列与本阶段直接相关的条目。

- 尚未实现 revoke；`by_page` 只被查询，不会被 VFS/virtmem 消费。
- 非 `CLONE_VM` 的子进程页表复制的是普通帧，不是 `CachedPageRef`；子空间
  仍登记 rmap，revoke 时会撤销这些 PTE，但 VFS 的 `map_refs` 不计子进程。
  阶段 3 再决定是否需要让子进程重新按页缓存引用复制。
- `execve` 清理没有单独场景；当前由 shell 的 exec 路径间接覆盖。
- `mremap` 未实现，rmap 不处理 VA 移动。
- `madvise(DONTNEED)` 在释放 `mmap` 锁后撤销 PTE；如果同一范围被并发
  `munmap` 后重新 `mmap`，没有像缺页路径那样重新校验 region，暂不在
  阶段 1 处理。
- 只在 QEMU 验证，K3 未跑。
