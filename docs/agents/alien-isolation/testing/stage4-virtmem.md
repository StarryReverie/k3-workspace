# 阶段 4：virtmem 域骨架

适用硬件：QEMU `virt`，riscv64，2 个 hart
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-12-12
相关文档：[`../plan/memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage3-page-cache.md`](stage3-page-cache.md)、
[`../../../../virtmem-domain-design.md`](../../../../virtmem-domain-design.md)

本文记录阶段 4：新建 virtmem 域，注册代理并随系统启动；提供
`get_swap_page`/`put_page` 的 `ENOSYS` 桩、swap 对象元数据表、TCB 配额计数
和事件环；在 `/dev/vmpolicy` 暴露 ABI 版本与计数。

## 1. 域与接口

新增 `VirtMemDomain`：

```rust
fn init(&self) -> AlienResult<()>;
fn abi_version(&self) -> AlienResult<u32>;
fn stats(&self) -> AlienResult<VirtMemStats>;
fn get_swap_page(&self, object: SwapObjectId, page_idx: u64)
    -> AlienResult<SwapPageInfo>;   // 默认 ENOSYS
fn put_page(&self, object: SwapObjectId, page_idx: u64, generation: u64)
    -> AlienResult<()>;             // 默认 ENOSYS
```

辅助类型：

```rust
pub type SwapObjectId = u64;

pub struct SwapPageInfo {
    pub pa: usize,
    pub kva: usize,
    pub len: usize,
    pub object: SwapObjectId,
    pub page_idx: u64,
    pub generation: u64,
}

pub struct VirtMemStats {
    pub frame_total: u64,
    pub frame_used: u64,
    pub domain_pages: u64,
    pub swap_objects: u64,
    pub swap_pages: u64,
    pub events: u64,
    pub event_capacity: u64,
}
```

`SwapPageInfo` 与 VFS `PageInfo` 形状一致，阶段 5 的 task swap 缺页可以直接
复用安装 PTE 的流程。当前 `get_swap_page`/`put_page` 走 trait 默认实现，
返回 `ENOSYS`。

## 2. 域启动

- 新 crate：`domains/common/virtmem/virtmem`（库）和
  `domains/common/virtmem/gvirtmem`（域二进制）。
- `domain-list.toml` 把 `virtmem` 加入 `members` 和 `init_members`。
- `interface::DomainTypeRaw` 新增 `VirtMemDomain = 21`，`DomainType` 新增
  `VirtMemDomain(Arc<dyn VirtMemDomain>)`。
- TCB 在 `logger` 之后创建、初始化并注册 `virtmem`，早于 VFS 初始化；
  `INIT_DOMAIN_LIST` 加入 `("virtmem", DomainTypeRaw::VirtMemDomain)`。
- `kernel/src/domain_proxy/mod.rs` 生成 `VirtMemDomainProxy`。

启动日志：

```text
<register domain>: virtmem
[Domain:3] virtmem init: abi 1
```

## 3. `/dev/vmpolicy`

VFS 的 `init_devfs` 在发现 `virtmem` 域后创建字符设备节点：

```text
/dev/vmpolicy   mode rw-rw-rw-
```

devfs 域的 `rdev2device` 把该 rdev 映射到 `VirtMemPolicyDevice`，读取时向
virtmem 取版本和计数，格式为固定文本：

```text
vmpolicy 1
abi 1
frame_total 507197
frame_used ...
domain_pages 2
swap_objects 0
swap_pages 0
events 1
event_capacity 64
```

- 打开、关闭由 VFS 处理；设备本身无状态。
- `read_at` 按 offset 拷贝，读到末尾返回 0。
- `get_attr` 的 `st_size` 是当前快照长度，`st_rdev` 是设备号。
- 写操作返回 `ENOSYS`；策略 ioctl/计划 ABI 留到后续阶段。

## 4. 配额与事件

### 4.1 配额计数

`stats()` 在取本地状态锁之前读取 TCB：

```text
frame_total   = basic::frame_stats().0   // TCB 管理的全部帧，全局硬上限
frame_used    = basic::frame_stats().1
domain_pages  = basic::domain_pages(virtmem.domain_id())
```

`domain_pages` 是 `DOMAIN_RESOURCE` 对 virtmem 的按域记账（当前主要来自域堆）。
`swap_objects`/`swap_pages` 是 virtmem 自己的对象计数，阶段 4 为 0。

本阶段只读计数，不做配额拒绝；swap-out 在阶段 5 根据这些数字和预算返回
`ENOMEM`。

### 4.2 事件环

virtmem 内部维护容量 64 的 `VecDeque` 事件环和递增 `seq`。初始化时写入一条
`Start` 事件，`/dev/vmpolicy` 的 `events`/`event_capacity` 可观察。swap-in/out、
压力事件在阶段 5 加入同一个环。

## 5. 代码落点

| 文件 | 改动 |
|---|---|
| `domain-lib/interface/src/virtmem.rs` | `VirtMemDomain`、`VirtMemStats`、`SwapPageInfo`、`SwapObjectId` |
| `domain-lib/interface/src/lib.rs` | 新域类型、编号、代理导出 |
| `domains/common/virtmem/virtmem/src/lib.rs` | 域实现、对象元数据、事件环、配额快照 |
| `domains/common/virtmem/gvirtmem/src/main.rs` | 域入口 |
| `domains/domain-list.toml` | `virtmem` 加入 init 成员 |
| `kernel/src/domain/init.rs` | `INIT_DOMAIN_LIST` |
| `kernel/src/domain/mod.rs` | 创建、初始化、注册 virtmem |
| `kernel/src/domain_proxy/mod.rs` | `gen_for_VirtMemDomain!()` |
| `domains/common/vfs/vfs/src/devfs/mod.rs` | 创建 `/dev/vmpolicy` 节点 |
| `domains/fs/devfs/devfs/src/vmpolicy.rs` | 设备读、属性、版本/计数文本 |
| `domains/fs/devfs/devfs/src/lib.rs` | `rdev2device` 分派 |
| `user/capps/vmpolicy.c` | 打开/读取/EOF/关闭回归 |
| `alien-isolation/scripts/test-qemu.py` | 新增 `vmpolicy` 场景 |

## 6. 验证

构建与回归：

```sh
./scripts/test-qemu.py --build all
```

结果：

```text
PASS proj59 qemu: 18 scenarios
```

`vmpolicy` 场景输出：

```text
C_VMPOLICY_OK frame_total=507197 domain_pages=2 passes=2
C_VMPOLICY_DONE rc=0
```

覆盖：

- virtmem 随系统启动，`<register domain>: virtmem` 出现在串口日志；
- `/dev/vmpolicy` 连续打开两次、读取、读到 EOF、关闭都成功；
- 版本为 1，`frame_total`/`domain_pages`/`events`/`event_capacity` 可读；
- 原有 17 个场景无回归。

日志：`logs/tests/20261212-160525-proj59-vmpolicy.log`。

## 7. 限制

暂不修复的问题见
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)
的 `VIRTMEM-*` 条目。这里只列与本阶段直接相关的：

- 配额只读，不拒绝分配；swap-out 的预算执行在阶段 5；
- `/dev/vmpolicy` 只有文本读取，没有 ioctl ABI、事件读取和计划提交；
- 事件环只有一条 `Start`，没有生产者；
- 没有 `/proc/vmpolicy/stats`，统计从设备文本读取；
- `get_swap_page`/`put_page` 返回 `ENOSYS`，task 还没有 swap 缺页路径；
- 只在 QEMU 2 核验证，未做域热替换和 K3 上板。
