# 阶段 3：VFS 页缓存接入 revoke

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-12-12
相关文档：[`../plan/memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`../plan/vfs-page-cache.md`](../plan/vfs-page-cache.md)、
[`../plan/pagecache-known-issues.md`](../plan/pagecache-known-issues.md)、
[`stage2-revoke.md`](stage2-revoke.md)

本文记录阶段 3：把阶段 2 的 `task.revoke_pages` 接到 VFS 写路径，退休映射页
后撤销旧 PTE；同时把 fork 的文件页从“复制快照”改为“共享页缓存、按需缺页”。

## 1. 语义变化

阶段 3 之前，写已映射文件只把页移入 `retired`，旧映射保留写入前的副本，
后续 `read()` 看到新内容。阶段 3 起：

```text
write / truncate / unlink / 覆盖 rename
  → 页缓存 retire 旧页
  → task.revoke_pages 撤销所有匹配 PTE
  → map_refs 归零后释放旧帧
  → 下一次访问重新缺页，加载当前文件内容
```

结果：

- 只读 `MAP_PRIVATE` 文件映射在文件被写入后会重缺页并看到新内容，不再
  保留旧副本；
- `truncate` 变短后，越过新 EOF 的旧 PTE 被撤销，访问走缺页 EOF 检查并以
  退出码 139 终止任务，不再静默读旧页；
- `MADV_DONTNEED` 复用同一个失效函数；本进程页先 unmap，通常不触发
  revoke，其他进程仍映射同一页时会被一并撤销（内容未变，只多一次缺页）。

## 2. 接口

### 2.1 VFS

`VfsDomain` 新增：

```rust
fn page_generation_is_current(
    &self,
    key: PageKey,
    page_idx: u64,
    generation: u64,
) -> AlienResult<bool>;
```

缺页路径在安装 PTE 后调用它。若此时页已被写入失效，返回 `false`，缺页路径
撤销刚安装的映射并重试，避免“`get_page` 返回后、插 rmap 前”这段窗口留下
指向旧帧的 PTE。

`page_cache::invalidate` / `invalidate_all` 的行为改为：

1. 持页缓存锁，把映射页移入 `retired` 并标 `revoking`，收集
   `(page index, generation)`；
2. 放锁，逐页调用 `task.revoke_pages(ObjectKey::File(key), idx, 1, gen)`；
3. 重新持锁，删除 `map_refs == 0` 的 retired 页，其余清 `revoking` 以便
   下一次失效重试。

`get_or_load` 在 `pages` 未命中时检查 `retired`：

- 有 retired 且 `map_refs > 0`：不分配新页，自己发起 revoke 后重试；
- 多次 yield 重试仍无法清空时返回 `EBUSY`，宁可让缺页失败也不留下悬空 PTE。

### 2.2 task

`CachedPageRef.key` 从 `PageKey` 扩展为 `ObjectKey`，`put_page` 在 task 侧按
`ObjectKey` 分派；当前只处理 `File`，为阶段 5 的 `Swap` 变体留出入口。

`revoke_pages` 在地址空间锁内 unmap 时会析构 `CachedPageRef`。阶段 3 增加了
全局延迟队列：

```text
defer_puts_begin()
  逐空间加锁、unmap、删 rmap、TLB
defer_puts_end()
  放锁后统一 VfsDomain::put_page
```

正常路径只多一次原子读；延迟队列只在 revoke 和缺页回滚期间生效。

缺页的 `VmSpace::map` 失败时也会在锁内析构 `CachedPageRef`；同一段重试流程
把 `map` 包进延迟队列，`RMAP-8` 记录的低概率 ENOMEM 路径随之关闭。

### 2.3 fork

`fork` 仍用 `clone_vm_space` 复制全部 VmArea，随后按父进程 rmap 里的 VA
把子进程复制出来的文件页 unmap 掉，不登记子进程 rmap 条目。子进程第一次
访问时从共享页缓存缺页，拿到的是同一个帧，`map_refs` 正常计数。

私有 fork 同时复制 `mmap` 元数据；子进程 `munmap` 不再删除父进程的 region。
线程（`CLONE_VM`）仍共享地址空间和元数据。

匿名页不在 rmap 里，因此仍按 fork 语义复制；文件页不再有“私有快照”。

## 3. 锁序

```text
task 缺页:      mmap → address_space → rmap
task revoke:    rmap → 释放 → address_space → (延迟) put_page
VFS 失效:       页缓存锁 → 释放 → task.revoke_pages → 页缓存锁
```

- 不持页缓存锁调用 task；
- 不持地址空间锁调用 VFS（revoke 内 unmap 产生的 `put_page` 进入延迟队列）；
- `get_or_load` 自撤销前先放页缓存锁；
- `prepare_replace` 仍把 `map_refs > 0` 和 `Loading` 视为 busy；revoke 在途时
  retired 页的 `map_refs > 0`，替换会被拒绝。

## 4. 代码落点

| 文件 | 改动 |
|---|---|
| `domain-lib/interface/src/vfs.rs` | `page_generation_is_current` |
| `domains/common/vfs/vfs/src/page_cache.rs` | `revoking`、retired 检查、失效时 revoke、generation 校验、按范围查询 |
| `domains/common/vfs/vfs/src/lib.rs` | 实现 generation 校验；写/truncate/unlink/rename 复用带 revoke 的失效 |
| `domains/common/task/task/src/syscall/mmap.rs` | `CachedPageRef` 用 `ObjectKey`；缺页 generation 校验与重试 |
| `domains/common/task/task/src/vfs_shim.rs` | `ObjectKey` 分派、延迟 `put_page`、`page_is_current` |
| `domains/common/task/task/src/lib.rs` | `revoke_pages` 使用延迟队列，放锁后统一投递 |
| `domains/common/task/task/src/rmap.rs` | `unmap_cloned_file_pages` 替换子进程文件页复制 |
| `domains/common/task/task/src/task.rs` | fork 调用新的 rmap 辅助函数；私有 fork 复制 mmap 元数据 |
| `user/capps/pagecache.c` | 写后 PTE 被撤销、重缺页看到新内容 |
| `user/capps/revoke.c` | 单进程两次写 + fork 后跨进程 revoke |
| `user/capps/truncate-revoke.c` | truncate 后访问旧页以 139 退出 |
| `user/capps/exec-rmap.c` | exec 后 rmap 为空 |
| `user/capps/rmap-fork.c` | 子进程先确认 rmap 为空，再 touch 重缺页 |
| `alien-isolation/scripts/test-qemu.py` | 新增 `pagecache-revoke`、`truncate-revoke`、`exec-rmap` |

## 5. 验证

构建：

```sh
make build PLATFORM=qemu_riscv SMP=2 LOG=WARN
cd domains && cargo domain build-all -l WARN -o /tmp/page-cache-domains
```

回归：

```sh
./scripts/test-qemu.py --build all
```

结果：

```text
PASS proj59 qemu: 17 scenarios
```

新增场景输出：

```text
C_REVOKE_OK mapped=1->0 retired=0 data=D child=ok
C_PAGECACHE_OK fresh=B mapped=B after=B append=AB
C_RMAP_FORK_DONE rc=0 before=1 after=1
C_EXECRMAP_DONE rc=0
TRUNC_RC:139
```

要点：

- `mapped=1->0`：写后页缓存 `mapped` 计数回落，说明 revoke 后引用归零；
- `retired=0`：写返回时没有遗留退休页；
- `data=D child=ok`：父进程第二次写撤销了父子两个地址空间的映射，双方
  重缺页后都看到新内容；
- `TRUNC_RC:139`：truncate 后旧 PTE 已撤销，访问走 EOF 检查；
- `exec-rmap`：旧地址空间的 rmap 在 exec 后清空；
- `revoke.c` 还映射两页、只写第一页，确认失效范围不会多撤销下一页；
- `rmap-fork` 的子进程 touch 后 `munmap`，父进程的映射和后续 `munmap` 不受影响。

`logs/tests/20261212-155040-proj59-*.log`。llama2 仍能正常生成：

```text
Once upon a time, there was a
```

## 6. 限制

暂不修复的问题见
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)
的 `REVOKE-*`、`PAGECACHE-*` 条目。与本阶段直接相关的：

- 每个映射页单独调用一次 `revoke_pages`，大范围 truncate 会产生多次整 TLB
  广播；
- `MADV_DONTNEED` 没有“只作用于调用者”的策略位，可能撤销其他进程的映射；
- revoke 在写者调用栈内同步完成，写和 truncate 的延迟包含 TLB shootdown；
- 缺页多一次 generation 校验跨域调用；
- fork 懒共享依赖 rmap 完整；rmap 条目丢失的文件页仍会被复制成快照；
- 还没有“缺页与写并发”的压力测试，只有 fork 后的跨进程场景。
