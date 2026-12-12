# 阶段 6：抽取 swap 域

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-12-12
相关文档：[`../plan/memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`../../../../swap-domain-design.md`](../../../../swap-domain-design.md)、
[`stage5-swap.md`](stage5-swap.md)

本文记录阶段 6：把 slot 分配、slot 读写、flush 和统计从 virtmem 搬到独立的
`swap` 域；virtmem 只保留 swap 对象、页状态、配额和与 task 的协作。

## 1. 边界

```text
virtmem:
  SwapObject / SwapPage 状态
  对象容量、resident 上限
  slot_map（page -> slot）
  task.revoke_pages 协作
  /dev/vmpolicy 统计

swap 域:
  slot 空闲表
  slot 帧
  read_slot / write_slot / flush
  slots_total / slots_used
```

swap 域不碰 PTE、rmap、swap 对象策略；virtmem 不直接访问 slot 帧。

## 2. 接口

```rust
pub struct SwapStats {
    pub slots_total: u64,
    pub slots_used: u64,
}

pub trait SwapDomain: Basic + DowncastSync {
    fn init(&self) -> AlienResult<()>;
    fn alloc_slot(&self) -> AlienResult<u64>;
    fn free_slot(&self, slot: u64) -> AlienResult<()>;
    fn write_slot(&self, slot: u64, data: &DVec<u8>) -> AlienResult<()>;
    fn read_slot(&self, slot: u64) -> AlienResult<DVec<u8>>;
    fn flush(&self) -> AlienResult<()>;
    fn stats(&self) -> AlienResult<SwapStats>;
    fn prepare_replace(&self) -> AlienResult<()>;
    fn cancel_replace(&self) -> AlienResult<()>;
}
```

- 数据用 `DVec<u8>` 跨域传递：virtmem 把帧内容拷进 `DVec`，swap 域再拷进
  slot 帧；读方向相反。多一次拷贝，换取不跨域传裸指针。
- RAM 后端仍是 256 slot；`flush` 为空操作。

## 3. 域启动与注册

- 新 crate：`domains/common/swap/{swap,gswap}`。
- `domain-list.toml` 加入 init 成员；`INIT_DOMAIN_LIST` 加入
  `("swap", DomainTypeRaw::SwapDomain)`。
- `DomainTypeRaw::SwapDomain = 22`，内核生成 `SwapDomainProxy`。
- 内核在 logger 之后、virtmem 之前创建并注册 `swap`；virtmem 初始化时
  `basic::get_domain("swap")` 并缓存 proxy。

启动日志：

```text
[Domain:3] swap init: 256 slots
[Domain:4] virtmem init: abi 1, slots 256
```

## 4. virtmem 的跨域改动

- 删除内部 `Backend` 和 slot 帧；`State` 只保留 `Arc<dyn SwapDomain>`、
  对象、resident/swapped 计数和事件。
- `swap_out` 分四段：
  1. 持锁收集 `Ready` 页，标记 `Revoking`，置 `busy`；
  2. **放锁**逐页 `swap.alloc_slot()` 预留 slot；失败则归还并恢复 `Ready`；
  3. **放锁**逐页 `task.revoke_pages`；
  4. 持锁取帧，放锁 `write_slot`，`flush`，再持锁置 `Swapped` 并释放帧。
- `get_swap_page` 的 `Swapped` 分支新增 `Loading`：
  1. 持锁置 `Loading`、取 slot、分配帧；
  2. 放锁 `read_slot`、`free_slot`；
  3. 持锁把数据拷入帧、置 `Ready`。
  `Loading` 期间其他缺页返回 `EBUSY`，task 重试。
- `destroy_swap_object` 持锁移除对象并收集 slot，放锁后逐个
  `free_slot`；有 `Loading/Revoking` 或 `busy` 时返回 `EBUSY`。
- `stats` 先从 swap 域取 slot 计数，再取本地对象/页计数。

## 5. 热替换与降级

- `SwapDomain::prepare_replace` 在 `slots_used != 0` 时返回 `EBUSY`，
  并把 `REPLACING` 置位；`alloc_slot`/`read_slot`/`write_slot` 在锁内复查，
  拒绝替换窗口内的新 I/O。`cancel_replace` 清除标志。
- 内核 `sys_update_domain` 新增 `SwapDomain` 分支：先 `prepare_replace`，
  失败则拒绝替换；成功则 `replace`，失败调用 `cancel_replace`。
- RAM 后端不能把 slot 帧转交给新域，因此有数据时明确拒绝替换，而不是
  静默丢数据。
- virtmem 缓存的是 proxy；替换后调用自动落到新域。swap 域缺失时
  `swap_out`/`get_swap_page` 返回 `ENOSYS`，已驻留页仍可访问。

## 6. 代码落点

| 文件 | 改动 |
|---|---|
| `domain-lib/interface/src/swap.rs` | `SwapDomain`、`SwapStats` |
| `domain-lib/interface/src/lib.rs` | 新域类型、编号、proxy 导出 |
| `domains/common/swap/swap/src/lib.rs` | RAM 后端、slot 空闲表、替换屏障 |
| `domains/common/swap/gswap/src/main.rs` | 域入口 |
| `domains/domain-list.toml` | `swap` 加入 init 成员 |
| `kernel/src/domain/init.rs` | `INIT_DOMAIN_LIST` |
| `kernel/src/domain/mod.rs` | 先注册 swap，再注册 virtmem |
| `kernel/src/domain_proxy/mod.rs` | `gen_for_SwapDomain!()` |
| `kernel/src/domain_helper/syscall.rs` | swap 域替换分支 |
| `domains/common/virtmem/virtmem/src/lib.rs` | 删除内部后端，改用 proxy；`Loading` 状态 |

## 7. 验证

```sh
./scripts/test-qemu.py --build all
```

结果：

```text
PASS proj59 qemu: 21 scenarios
```

阶段 5 的 swap 场景通过新域重跑：

```text
swap init: 256 slots
virtmem init: abi 1, slots 256
C_SWAP_OK pages=8 rounds=2
C_SWAPQ_OK slots=256 pages=264
C_SWAPL_DONE rc=0
```

说明：

- 换出/换入、配额 `ENOMEM`、slot 复用、exec 清理都经过
  virtmem → swap proxy；
- `/dev/vmpolicy` 的 `swap_slots_used/total` 来自 swap 域；
- 原有 18 个非 swap 场景无回归。

日志：`logs/tests/20261212-170750-proj59-swap*.log`。

## 8. 限制

- 只有 RAM 后端；真实块设备 swap 仍未实现；
- slot 数据经过 `DVec` 多一次 4 KiB 拷贝；
- 有 slot 数据时替换返回 `EBUSY`，没有自动迁移 slot_map；
- 没有自动化的 swap 域崩溃/热替换测试（`VIRTMEM-15`）；
- virtmem 和 swap 域各有一个全局锁，跨域调用已移出锁外，但同步 I/O
  仍会串行化同一对象的换出；
- 阶段 5 的 fork/`CLONE_VM`/压力测试缺口仍然存在。
