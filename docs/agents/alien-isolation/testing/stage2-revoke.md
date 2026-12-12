# 阶段 2：task.revoke_pages

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-12-11
相关文档：[`../plan/memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage1-rmap.md`](stage1-rmap.md)、
[`stage0-baseline.md`](stage0-baseline.md)

本文记录阶段 2：在 task 域实现按对象页撤销映射的 `revoke_pages`，并建立
`space_id` 到地址空间的弱引用表。VFS/virtmem 的调用方在阶段 3 接入。

## 1. 接口

```rust
fn revoke_pages(
    object: ObjectKey,
    start: u64,
    count: u64,
    generation: u64,
) -> AlienResult<u64>;
```

`object` 是对象键，`start`/`count` 是对象页范围，`generation` 是页缓存实例的
版本；只有同时匹配版本和物理地址的映射才会被撤销。返回值是实际撤销的虚拟页数。

> 阶段 8 将接口改为一次携带 `(page index, generation)` 列表的批量形式，见
> [`stage8-rmap-revoke.md`](stage8-rmap-revoke.md)。

## 2. 实现

- `AddressSpace` 创建时分配 `space_id`，`new_space` 把 `Weak` 句柄登记到
  task 域的 `SPACES` 表；`AddressSpace::Drop` 注销并清空 rmap。
- `execve` 替换地址空间后调用 `register_space` 登记新 ID；旧 ID 由旧
  `AddressSpace` 的 `Drop` 注销。
- `mappings_for_range` 从 `by_page` 取出对象页范围内的全部映射，复制后释放
  rmap 锁。
- 对每条映射：按 `space_id` 升级弱引用，锁地址空间，`query(va)` 得到物理地址；
  只有物理地址和版本都匹配才 `unmap`，随后按 VA 删除 rmap 条目。
- 撤销成功后本地 `sfence.vma`，再通过 `CoreFunction::remote_sfence_vma` 让
  TCB 用 SBI 向所有 hart 广播整 TLB 刷新。

`unmap` 会丢 `CachedPageRef`，从而调用 VFS `put_page`；当前这一步仍在地址
空间锁内，阶段 3 需要确认 VFS 没有持有页缓存锁再调用 revoke。

## 3. 验证

构建：

```sh
make build PLATFORM=qemu_riscv SMP=2 LOG=INFO
cd domains && cargo domain build-all -l INFO -o /tmp/revoke-domains
```

回归：

```sh
./scripts/test-qemu.py --build baseline pagecache pagecache-gen \
    madvise-dontneed rmap-fork
```

结果：

```text
PASS baseline
PASS pagecache
PASS pagecache-gen
PASS madvise-dontneed
PASS rmap-fork
PASS proj59 qemu: 5 scenarios
```

日志：
`logs/tests/20261211-105523-proj59-baseline.log`、
`logs/tests/20261211-105523-proj59-pagecache.log`、
`logs/tests/20261211-105204-proj59-rmap-fork.log`。

本阶段**没有端到端触发路径**：VFS 还没有在退休映射页时调用
`revoke_pages`，所以上面的回归只证明接口、构建和原有路径没有退化。
真正的撤销路径在阶段 3 的 VFS 集成中验证。

## 4. 限制

暂不修复的问题见
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)
的 `REVOKE-*` 条目。这里只列与本阶段直接相关的：

- 没有直接触发 `revoke_pages` 的测试；阶段 3 接入 `invalidate` 后补。
- `unmap` 在地址空间锁内析构 `CachedPageRef`，会在锁内调用 VFS
  `put_page`；阶段 3 要确认调用方已释放页缓存锁。
- 远程 TLB 刷新是整 TLB 广播，粒度较粗；后续可以按地址范围刷新。
- 版本或物理地址不匹配的映射会被跳过，条目留在 rmap 里，等下一次缺页
  覆盖或地址空间销毁时清理。
- `execve`、热替换和 SMP revoke 没有直接场景，留给阶段 3 和板端回归。
