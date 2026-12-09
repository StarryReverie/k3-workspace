# Swap 域设计

> 状态：设计讨论稿  
> 范围：AlienOS isolation 分支的交换对象、swap 后端与域边界  
> 相关：`virtmem-domain-design.md`、`design.md`

## 0. 结论

**建议把 swap 设计成独立域，但分两步走：**

1. 先在 `virtmem` 内部实现 `SwapBackend` trait，打通 swap 对象、slot 分配、换入/换出和 PTE/rmap 联动；
2. 接口和语义稳定后，再把 `SwapBackend` 提升为独立的 `swap` domain。

这样做的好处：

- swap 是**机制层**，负责 slot 分配和页 I/O；
- `virtmem` 是**对象/策略层**，负责 swap 对象页缓存、配额、回收决策；
- 依赖方向是 `virtmem -> swap -> block`，sync 版本不新增环；
- 后端（裸块 / swap file）可以替换，不影响 virtmem；
- 故障隔离和热替换更容易。

不建议第一版就单独拆域：swap 逻辑还小，额外 domain、代理跳转、启动顺序和异步完成队列会拖慢验证。

## 1. 职责边界

| 组件 | 职责 |
|---|---|
| **task** | 页表、VMA、全局 rmap、PTE 撤销/安装、TLB、swap entry 侧表 |
| **virtmem** | swap 对象、对象页缓存、slot_map、配额、回收决策、策略槽位 |
| **swap 域** | 交换区管理、slot 分配/释放、slot 读写、flush、统计 |
| **VFS** | 文件页缓存和 read 路径；如果 swap 用文件后端，只提供数据通道 |
| **block 域** | 裸块设备 I/O |

关键规则：

- **swap 域不碰 PTE、VMA、rmap、对象页缓存。**
- **virtmem 不直接操作块设备/文件偏移。**
- **task 不直接读写交换区。**
- swap 域是叶子服务：只被 virtmem 调用，不回调 virtmem/task。

## 2. 为什么适合独立成域

1. **职责单一**
   - swap 域只做“slot → 设备偏移”的映射和页 I/O；
   - virtmem 只做“对象页 → slot”的映射和生命周期；
   - 两者状态机不同，混在一起会让 virtmem 变大。

2. **后端可替换**
   - 裸块分区、swap file、专用设备都可以藏在 swap 域后面；
   - virtmem 只看到 `alloc_slot` / `read_slot` / `write_slot`。

3. **依赖方向干净（sync）**
   ```text
   task -> virtmem -> swap -> block
   ```
   swap 不回调 virtmem/task，sync 版本没有新环。

4. **故障隔离**
   - swap 域崩溃时，virtmem 可以停用 swap、保留脏页；
   - 不会把整个内存框架拖垮。

5. **热替换**
   - swap 域可以替换后端或重建 free list；
   - virtmem 只需重新绑定 proxy。

6. **符合 design.md 的机制/策略分层**
   - 机制：swap 域、block 域；
   - 对象/策略：virtmem；
   - 用户策略：执行器。

## 3. 什么时候不独立

- **MVP 阶段**：swap 代码量小，单独 domain 的代理和启动成本不划算。
- **同步 I/O 阶段**：多一跳可以接受，但先用内部 trait 更容易调通。
- **swap file 走 VFS 时**：会多一条 `swap -> VFS` 依赖；如果 VFS 又通过 devfs 调 task，再 task 调 virtmem，就形成 `virtmem -> swap -> VFS -> devfs -> task -> virtmem` 的依赖环。虽然本项目接受环，但裸块后端可以避免这条链。
- **异步完成之前**：swap 完成通知需要反向路径；先独立域会把完成队列问题提前。

## 4. 接口草案

```rust
pub type SwapSlot = u64;

#[derive(Clone, Copy, Debug)]
pub struct SwapStats {
    pub total_slots: u64,
    pub free_slots: u64,
    pub used_slots: u64,
    pub read_ops: u64,
    pub write_ops: u64,
    pub failed_ops: u64,
}

pub trait SwapDomain: Basic + DowncastSync {
    fn init(&self, backend: SwapBackendInfo) -> AlienResult<()>;

    /// 为一个 swap 对象页分配 slot。
    fn alloc_slot(&self, object_id: u64) -> AlienResult<SwapSlot>;

    /// 释放 slot；必须幂等。
    fn free_slot(&self, slot: SwapSlot) -> AlienResult<()>;

    /// 读一页（4 KiB）。
    fn read_slot(&self, slot: SwapSlot, buf: DVec<u8>) -> AlienResult<DVec<u8>>;

    /// 写一页（4 KiB）。
    fn write_slot(&self, slot: SwapSlot, buf: &DVec<u8>) -> AlienResult<()>;

    fn flush(&self) -> AlienResult<()>;
    fn stats(&self) -> AlienResult<SwapStats>;
}
```

后端信息：

```rust
pub enum SwapBackendInfo {
    RawBlock { device: String, start_block: u64, slot_count: u64 },
    File { path: String, slot_count: u64 }, // 必须绕过 VFS 页缓存
}
```

## 5. 对象与 slot 归属

### virtmem 侧

```rust
struct SwapObject {
    id: u64,
    capacity: u64,
    slot_map: BTreeMap<PageIndex, SwapSlot>,
}
```

- `slot_map` 负责“对象页 → slot”；
- 换出时插入，换入成功后删除；
- 对象销毁时释放所有 slot；
- 配额按对象/区域统计。

### swap 域侧

- 全局 free list / bitmap；
- `slot → 设备/文件偏移`；
- 可选的 `(slot → object_id)` 记录，用于调试/恢复；
- 不解释对象语义，不持有对象页缓存。

### 热替换

- virtmem 热替换：`slot_map` 必须随存储/共享数据转移，否则新 virtmem 不知道哪些 slot 属于哪个对象页；
- swap 域热替换：如果 slot 元数据只在 swap 域内存里，需要重建；
- 建议 `slot_map` 由 virtmem 持有并持久化到共享存储，swap 域只管 free list 和 I/O。

## 6. swap-in / swap-out 流程

### 6.1 swap-out

1. virtmem 选择要换出的匿名对象页；
2. virtmem 调用 `task.revoke_pages(object, idx, gen)` 撤销映射；
3. task 清 PTE、TLB，返回页面帧/句柄；
4. virtmem 分配 slot：`swap.alloc_slot(object_id)`；
5. virtmem 把页写到 slot：`swap.write_slot(slot, page)`；
6. 成功后：
   - `slot_map[page_idx] = slot`；
   - 更新该页的 PTE 侧表为 swap entry；
   - 释放物理帧；
7. 失败时：
   - `swap.free_slot(slot)`；
   - 保留物理页/映射，记录错误；
   - 不把 PTE 留成悬空。

关键点：

- **先撤销 PTE，再写 swap**，避免写回期间用户继续修改；
- **写 swap 成功后才能释放帧**；
- **PTE 必须变成 non-present + swap entry**，或者记录在 task 的侧表里。

### 6.2 swap-in

1. task 缺页，发现 PTE non-present 且侧表有 swap entry；
2. task 调 `virtmem.get_swap_page(object, idx)`；
3. virtmem 查 `slot_map`；
4. `swap.read_slot(slot, buf)`；
5. 分配物理帧，填入数据；
6. 返回帧给 task；
7. task 安装 PTE、TLB；
8. virtmem 删除 `slot_map` 条目，`swap.free_slot(slot)`；
9. 失败时保留 swap entry，返回错误/重试。

### 6.3 PTE swap entry 的表示

两种选择：

- **PTE 保留位**：利用 non-present PTE 的 PPN/RSW 位存 slot/object 信息；
- **task 侧表**：`BTreeMap<(space_id, va), SwapEntry>`，PTE 只保持 non-present。

AlienOS 当前的 `vmspace` 抽象不一定方便写任意 non-present PTE 位，**侧表更简单**。缺点是 task 需要维护一份额外映射；优点是实现可控、可调试。

## 7. 与 task.revoke 的关系

swap-out 和文件页 revoke 共用同一个 task 能力：

```text
owner -> task.revoke_pages(object, start, count, gen)
task:
  查 rmap -> 清 PTE -> TLB -> 收集并 drop 引用 -> owner.put_page
```

区别：

- 文件页 owner = VFS；
- swap 页 owner = virtmem；
- task 的 `CachedPageRef`/`AnonPageRef` 根据 `ObjectKey` 决定 drop 到谁。

这样 swap 不需要自己实现 PTE 撤销，只负责 slot 和 I/O。

## 8. 循环引用与依赖

### 同步版本

```text
task -> virtmem -> swap -> block
task <- virtmem (swap-in/out 回调)
```

- `virtmem -> swap` 单向；
- swap 不回调；
- 没有新增 peer domain 环。

### 异步版本

- swap 完成后要通知 virtmem；
- 直接 `swap -> virtmem` 会多一条反向边；
- 建议用**中立完成队列/共享环**，或接受该环并沿用两阶段协议。

### swap file 通过 VFS

```text
virtmem -> swap -> VFS -> devfs -> task -> virtmem
```

- 如果 swap 文件在 FAT/ramfs 上，正常的文件读不会走 devfs；
- 但依赖图上存在 VFS -> devfs -> task 的边；
- 想更干净就用裸块后端，或确保 swap 文件所在 fs 不回调 task。

## 9. 后端选择

### 裸块 / 专用分区

优点：

- 不经过 VFS，不会把 swap 页放进 VFS 文件页缓存；
- 依赖最短：`swap -> block`；
- 适合 K3 SD 分区或 QEMU 独立块设备。

缺点：

- 需要预留分区/设备；
- 部署和分区管理更复杂；
- K3 SD 写寿命和随机带宽需要评估。

### swap file

优点：

- 部署简单，QEMU 和现有 FAT 环境容易验证；
- 容量调整方便。

缺点：

- **必须绕过 VFS 页缓存**，否则 swap 页会进入文件页缓存，造成双份缓存和错误的回写；
- 需要 VFS 提供 uncached/direct I/O，或 swap 域直接按 extent 访问块层；
- 依赖 `swap -> VFS`，增加环的风险。

**建议**：

- QEMU 正确性验证可以先用 swap file，但必须 bypass page cache；
- K3 上优先评估专用分区/裸块；
- swap 域抽象 `SwapBackend`，让两者可切换。

## 10. 失败与热替换

### swap 域不可用

- virtmem 停止新的 swap-out；
- 保留脏页在内存；
- 已换出的页如果无法读回，受影响进程失败（SIGBUS/EFAULT）；
- 配额紧张时返回 `ENOMEM`。

### swap 域崩溃

- 已换出的页数据丢失，这是 swap 的固有限制；
- virtmem 标记 swap object failed；
- 不再分配新 slot；
- 尽量让未换出的页继续工作。

### swap 域热替换

- slot 内容在设备/文件上仍然存在；
- free list 可以从设备元数据重建，或由 virtmem 提供 slot 使用情况；
- `slot_map` 必须由 virtmem 转移，不能丢。

## 11. 实现顺序

1. **virtmem 内部 `SwapBackend` trait**
   - 先做 swap file 或裸块之一；
   - 实现 `alloc_slot`/`free_slot`/`read_slot`/`write_slot`；
   - 单元测试 slot 分配和页读写。

2. **SwapObject + slot_map**
   - 匿名大块 `mmap` 改为按需缺页；
   - swap-out：task.revoke → 写 slot → 更新 PTE/侧表；
   - swap-in：读 slot → 装 PTE → 释放 slot；
   - 验证多页、跨进程、rmap 一致性。

3. **抽成 swap 域**
   - 接口稳定后提升为 `SwapDomain`；
   - virtmem 绑定 proxy；
   - 加上统计、flush、失败处理。

4. **异步完成**
   - swap 返回完成句柄/队列；
   - virtmem 事件循环处理；
   - 避免阻塞缺页/回收路径。

5. **策略与配额**
   - virtmem 根据配额/策略选择换出对象页；
   - swap 域只执行。

## 12. 验收

- swap-out 后 PTE 不再指向旧帧，旧帧被释放。
- swap-in 后 PTE 指向新帧，数据正确。
- 同一对象页不会同时存在两个有效副本。
- `slot_map` 与 swap 域 free list 一致，无泄漏/重复释放。
- swap 失败时保留可恢复状态，不产生悬空 PTE。
- 多进程/CLONE_VM 下 rmap 撤销正确。
- 配额压力下能换出，压力解除后能换入。
- swap 域崩溃/替换时 virtmem 有明确降级行为。

## 13. 待定决策

1. 后端：swap file vs 裸块/专用分区。
2. swap file 如何绕过 VFS 页缓存（uncached file / extent 直读 / 直接块）。
3. PTE swap entry 用保留位还是 task 侧表。
4. `slot_map` 的持久化/转移方式。
5. 异步完成用共享环还是回调。
6. swap 域的 slot 大小（固定 4 KiB，还是多页块）。
7. 是否支持 swap 优先级、discard/TRIM、压缩。
8. swap 域崩溃时的用户进程语义（SIGBUS/OOM）。

## 附录：与 `virtmem-domain-design.md` 的关系

- `virtmem-domain-design.md` 中的 virtmem 负责 swap 对象页缓存、配额、策略和回收决策；本文档把其中的“swap 后端 + slot 分配 + I/O”拆成独立域。
- task 仍然拥有页表、rmap 和 `revoke_pages`；swap 域不碰 PTE。
- 文件页 revoke 走 `VFS -> task.revoke`；swap 页 revoke 走 `virtmem -> task.revoke`。
- 同步版本的依赖是 `task -> virtmem -> swap -> block`；异步完成需要额外队列，或接受反向边。
