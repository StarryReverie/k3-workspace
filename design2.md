# AlienOS 虚拟内存对象与页面管理设计（更新稿）

> 本文件是 `design.md` 的更新稿，不修改 `design.md` 本身。  
> `design.md` 的目标、访存分析、策略 ABI 继续有效；本文件按 AlienOS 现有域结构，重新定义机制归属、页缓存、rmap/revoke、swap、配额和策略落点。  
> 相关：`design.md`、`virtmem-domain-design.md`、`swap-domain-design.md`、`docs/agents/alien-isolation/`。

## 0. 与 `design.md` 的关系

`design.md` 保留不变。`design2.md` 是它的实现映射修订版，主要修订：

1. **术语**：swap 不是 cache；page cache 只指文件页缓存；统一层叫“内存对象/对象页生命周期”。
2. **域归属**：页表/VMA/rmap/revoke 在 task；文件页缓存在 VFS；swap 对象页/策略/配额在 virtmem；slot/IO 在 swap；物理帧在 TCB。
3. **rmap/revoke**：rmap 放在 task，按 `(ObjectKey, page_index)` 索引；页缓存 owner 释放已映射页前调用 `task.revoke_pages`。
4. **状态机拆分**：文件页、swap 页、映射状态分别实现，不强行统一成一个 `PageState`。
5. **匿名内存**：改为 opt-in，不再把所有匿名页统一按常驻写回模板处理。
6. **swap 域**：独立出 swap 机制域（或先在 virtmem 内部做 `SwapBackend`）；swap file 必须绕过 VFS 页缓存。
7. **循环引用**：接受 VFS ↔ task、virtmem ↔ task 的受控环，用两阶段状态机和锁规则管理。
8. **配额/事件/策略**：明确 TCB、VFS、virtmem、task 各自承担的部分。

## 1. 设计目标与原则

### 1.1 目标

边缘设备部署 LLM 时，权重和 KV cache 往往超过物理内存。目标是：

- 在内存受限时，按对象类型和策略管理权重页、KV 页的加载、驻留、回收和换出；
- 文件对象和交换对象共用一套对象页接口、配额接口和策略接口；
- 缺页/回收由 task/VFS/virtmem 即时处理，策略由用户态执行器异步调整；
- 预取、写回、换出走异步数据路径，降低缺页次数和读尾延迟。

### 1.2 原则

1. **机制与策略分离**
   - 机制：TCB、task、VFS、virtmem、swap、fs/block；
   - 策略：用户态执行器。
2. **没有单一全局页缓存**
   - 文件页缓存归 VFS；
   - swap 对象页缓存归 virtmem；
   - 映射状态和 rmap 归 task；
   - 物理帧归 TCB。
3. **页缓存 owner 不释放仍有映射的页**
   - 释放前必须调用 `task.revoke_pages`。
4. **状态机按类型实现**
   - 文件页、swap 页、映射状态分别建模。
5. **接受受控环**
   - VFS ↔ task、virtmem ↔ task 允许双向调用；
   - 用两阶段状态机和“不持锁跨域”保证安全。
6. **匿名内存 opt-in**
   - 栈、堆、小对象默认常驻；
   - KV cache、大块激活、显式提示的大块分配才纳入 swap。
7. **术语精确**
   - 文件页缓存是 cache；
   - swap 是 backing store，不是 cache。

## 2. 访存特征（摘要）

> 完整的访存分析见 `design.md`，本节只保留影响实现的结论。

- **预填充**：计算量大，权重以顺序读为主，KV 集中写入。
- **解码**：每 token 读取全部历史 KV，访存占比高，受内存带宽和存储延迟限制。
- **权重**：按层顺序读取，只读，可重读；适合文件页缓存 + 顺序预取。
- **KV cache**：规模随上下文线性增长；每 token 约 `n_layers * 2 * n_kv_heads * head_dim * bytes`；全量换出到 SD 不可行，需要按策略驻留。
- **专家权重**：稀疏、局部性，按路由结果加载。
- **页对齐**：4 KiB 页，张量首尾可能跨页；预取/换出要按整页覆盖。
- **硬件**：K3 SD 随机带宽明显低于顺序带宽；TLB 覆盖范围影响大模型缺页开销。

## 3. 现有系统与缺口

### 3.1 现状

| 能力 | 当前实现 | 位置 |
|---|---|---|
| 物理帧分配 | bitmap 分配器、`FrameTracker` | `base/mem/src/frame.rs` |
| 内核页表 | `KERNEL_SPACE`、恒等映射、MMIO | `base/mem/src/vmm.rs` |
| 用户地址空间 | `Task.address_space`、`VmSpace` | task 域 |
| 文件页缓存 | `PageKey { fs, inode } + page_idx`，4 KiB | VFS 域 |
| 文件缺页 | task → VFS `get_page` → `CachedPageRef` → PTE | task/VFS |
| 匿名内存 | `mmap`/`brk` 时一次性分配并常驻 | task 域 |
| 块缓存 | 4 KiB LRU + dirty 列表 | `cache_blk` |
| 统计 | `/proc/pagecache` | VFS |
| 预取 | 同步 `MADV_WILLNEED` | VFS |
| rmap | 无 | — |
| swap | 无 | — |
| 策略控制 | 无 | — |

### 3.2 当前限制

- 文件映射只支持**只读私有** `MAP_PRIVATE`；不支持 `MAP_SHARED` 和 `PROT_WRITE`。
- `mremap` 未实现。
- 信号未实现；文件映射越过 EOF 返回 `EFAULT`，不是 `SIGBUS`。
- 已映射文件页被 `map_refs` 钉住，不能回收。
- 匿名页没有按需缺页、没有 swap。
- 文件写路径是“直接写文件 + invalidate”，不是写页缓存。
- 跨 hart TLB shootdown 尚未实现（当前只有本地 `sfence_vma_all`）。

### 3.3 缺口

| 能力 | 缺口 |
|---|---|
| 权重按需加载 | rmap、revoke、已映射页回收 |
| 页缓存回收 | 脏页写回（swap/未来文件）、swap 对象 |
| KV cache | 按需缺页、交换对象、写回/换入 |
| 访问观测 | 区域聚合、采样、事件 |
| 策略控制 | `/dev/vmpolicy`、注册/计划/取消 |
| swap | swap 域、slot 分配、swap I/O |
| 并发 | rmap 锁、address_space 锁、TLB shootdown |

## 4. 总体架构

### 4.1 域与职责

| 组件 | 职责 | 不负责 |
|---|---|---|
| **TCB** | 全局帧分配、内核页表、TLB shootdown、全局硬上限、trap | 文件/swap 页缓存、策略 |
| **task 域** | VMA、用户页表、缺页入口、ELF/栈/brk、**全局 rmap**、PTE 撤销、用户内存访问 | 文件/swap 页缓存、策略 |
| **VFS 域** | 命名空间、文件对象、**文件页缓存**、`read()`/`write()`、失效通知 | swap、匿名页、rmap |
| **virtmem 域** | **swap 对象页缓存**、配额预算、回收决策、策略槽位、`/dev/vmpolicy` | 文件页缓存、页表、rmap |
| **swap 域** | slot 分配/释放、slot 读写、flush、统计 | PTE、rmap、对象策略 |
| **fs/block** | 文件格式、块缓存、设备 I/O | VM 策略 |
| **策略执行器** | 事件消费、路由、计划提交 | 机制实现 |

### 4.2 架构图

```mermaid
flowchart LR
    app["应用<br/>llama2.c / llama.cpp"]

    subgraph task["task 域"]
        vma["VMA"]
        pte["用户页表"]
        rmap["全局 rmap"]
        fault["缺页 / revoke"]
    end

    subgraph vfs["VFS 域"]
        fpc["文件页缓存"]
        file["文件对象 / read 路径"]
    end

    subgraph vm["virtmem 域"]
        spc["swap 对象页缓存"]
        policy["配额 / 回收决策 / 策略槽位"]
    end

    subgraph sw["swap 域"]
        slot["slot 分配"]
        sio["swap I/O"]
    end

    blk["block / fs"]
    tcb["TCB<br/>帧 / 页表根 / TLB"]
    exe["用户态策略执行器"]

    app -->|mmap / 缺页| task
    fault -->|文件缺页| fpc
    fault -->|swap 缺页| spc
    fpc --> file
    file --> blk
    spc --> slot
    slot --> sio
    sio --> blk
    fpc -->|revoke| rmap
    spc -->|revoke| rmap
    rmap --> pte
    task --> tcb
    vm --> tcb
    exe -->|事件 / 计划| vm
```

### 4.3 关键数据流

**read：**

```text
syscall -> VFS.read -> 文件页缓存 -> fs -> blk
（不经过 virtmem）
```

**文件缺页：**

```text
task -> VFS.get_page
  -> 文件页缓存命中/加载
  -> task 安装 PTE
  -> task 记录 rmap
```

**swap 缺页：**

```text
task -> virtmem.get_swap_page
  -> swap.read_slot
  -> task 安装 PTE
  -> task 记录 rmap
```

**文件页 revoke：**

```text
VFS -> task.revoke_pages(file_object, idx, gen)
  -> task 清 PTE + TLB
  -> task drop CachedPageRef -> VFS.put_page
  -> VFS 等 map_refs == 0 后释放
```

**swap 页 revoke：**

```text
virtmem -> task.revoke_pages(swap_object, idx, gen)
  -> task 清 PTE + TLB
  -> task drop AnonPageRef -> virtmem.put_page
  -> virtmem 等 map_refs == 0 后写回/释放
```

### 4.4 循环引用与锁规则

本设计**不追求 peer domain 无环**，接受：

- `VFS -> task.revoke` 和 `task -> VFS.get_page/put_page`；
- `virtmem -> task.revoke` 和 `task -> virtmem.get_swap_page/put_page`；
- 如策略/配额需要，VFS ↔ virtmem 也可能存在调用环。

规则：

1. **强引用环**
   - 域是单例，容器持有 proxy，只替换不销毁；
   - `replace()` 走 RCU/write lock；
   - 强引用环不会 use-after-free，但会增加资源统计和热替换复杂度；不再新增无必要的环。

2. **同步调用环**
   - **任何跨域调用前释放本地锁，返回后再加锁**；
   - 不允许“持页缓存锁 → 调 task → 拿页缓存锁”；
   - 不允许“持 address_space 锁 → 调 VFS/virtmem → 拿 address_space 锁”。

3. **两阶段状态机**
   - `Retired / Revoking`、`Loading / Ready`、`Swapped` 等状态在释放锁前设置；
   - 跨域调用返回后收尾；
   - 失败时保留可恢复状态，不产生悬空 PTE。

4. **热替换 barrier**
   - VFS/virtmem 替换前等待在途 revoke；
   - 替换期间不允许新的 revoke 进入；
   - `free_domain_resource` 只在确认无在途引用后执行。

## 5. 内存对象与页面管理

### 5.1 对象与页

- 页大小：4 KiB。
- 对象键：

```rust
enum ObjectKey {
    File(FileObjectId),   // (fs, inode, generation)
    Swap(SwapObjectId),
}
```

- 页索引：对象内页号。
- 文件对象由 VFS 提供；交换对象由 virtmem 提供。
- 映射由 task 的 VMA 持有，PTE 指向对象页的物理帧。

### 5.2 三类结构

```rust
// VFS：文件页缓存
struct FilePage {
    key: FileObjectKey,
    index: PageIndex,
    state: FilePageState,      // Loading/Ready/Failed/Retired/Revoking
    generation: u64,
    frame: FrameTracker,
    map_refs: u32,
}

// virtmem：swap 对象页
struct SwapPage {
    object_id: SwapObjectId,
    index: PageIndex,
    slot: Option<SwapSlot>,
    state: SwapPageState,      // Absent/Loading/Ready/Dirty/Writeback/Failed
    generation: u64,
    frame: Option<FrameTracker>,
    map_refs: u32,
}

// task：映射记录
struct Mapping {
    object: ObjectKey,
    index: PageIndex,
    generation: u64,
    space_id: u64,
    va: usize,
}
```

不再使用单一的 `CachedPage` 表示所有页。

### 5.3 状态机

**文件页（VFS）：**

```text
Absent -> Loading -> Ready
Loading -> Failed
Ready -> Retired -> Revoking -> Free
Retired -> Free
```

**swap 页（virtmem）：**

```text
Absent -> Loading -> Ready -> Dirty -> Writeback -> Ready
Loading -> Failed
Ready/Dirty -> Retired -> Free
```

**映射（task）：**

```text
NotMapped -> Mapped -> Revoking -> NotMapped | Swapped
Swapped -> Loading -> Mapped
```

### 5.4 文件对象

- 只读，当前用于模型权重。
- `read_page` 由 VFS 调用 fs 实现。
- `write_page` 返回不支持。
- 文件页加载后是干净页。
- 写文件路径：写文件 → invalidate → `task.revoke_pages`。
- 当前只支持只读私有映射；共享/可写文件映射后续再做。
- 文件删除/覆盖/truncate：VFS 失效相关页，已映射页走 revoke。

### 5.5 交换对象

- 可写，当前用于 KV cache 和大块匿名内存。
- virtmem 持有 `SwapObject { id, capacity, slot_map }`。
- swap 域持有 free list 和 slot → 设备偏移。
- 页第一次写入变脏；回收时写回 swap，页恢复干净；再次访问从 swap 读回。
- 交换区不可用时，脏页继续占用内存；配额不足返回失败。
- 匿名页是否进入 swap 由 opt-in 决定，不是所有匿名页默认换出。

### 5.6 对象生命周期

- 文件对象生命周期由 VFS 和 inode 引用决定。
- 交换对象由 virtmem 创建/销毁；销毁时释放所有 slot。
- 对象销毁前必须先 revoke 所有映射；否则保留为 retired，直到映射释放。
- `generation` 标识对象页版本；旧映射释放旧 generation，不能误伤新页。

## 6. 页面加载、回收与 revoke

### 6.1 缺页

**文件缺页：**

1. task 查 VMA，得到 `FileObjectId + offset`；
2. task 调 VFS `get_page`；
3. VFS 命中或加载页；
4. task 安装 PTE；
5. task 记录 rmap `(ObjectKey, index) -> (space_id, va, generation)`。

**swap 缺页：**

1. task 查 VMA，发现 `Swapped` 或 swap entry；
2. task 调 virtmem `get_swap_page`；
3. virtmem 读 slot，分配帧；
4. task 安装 PTE；
5. task 记录 rmap。

**匿名缺页（opt-in）：**

- 首次访问分配帧，加入 virtmem 的 swap 对象；
- 未启用 swap 的匿名页保持常驻。

### 6.2 预取

- 文件预取仍由 VFS 执行，策略提供深度/范围。
- 预取页放入页缓存，不建立 PTE。
- swap 预取由 virtmem 决策，swap 域执行读 slot。
- 预取失败不阻塞缺页；记录统计。

### 6.3 回收与配额

**配额分层：**

| 层 | 职责 |
|---|---|
| TCB | 全局帧硬上限、按域页记账 |
| VFS | 文件页缓存预算、文件页淘汰 |
| virtmem | swap 对象/区域预算、swap 页回收 |
| 策略执行器 | 通过计划调整预算/优先级 |

- 全局配额限制总帧数；区域配额是策略选择。
- 配额计算计入在途加载页、写回页、页表页。
- 配额不足时先回收干净页；脏 swap 页先写回。
- 不把 swap 页放进 VFS 文件页缓存。

**回收顺序：**

1. 未映射的干净文件页 → 直接释放；
2. 未映射的干净 swap 页 → 直接释放；
3. 已映射页 → `owner -> task.revoke_pages`；
4. 脏 swap 页 → 写回 swap 后再释放；
5. 配额仍不足 → 返回 `ENOMEM`。

### 6.4 rmap

- rmap 在 task 域，全局维护：

```rust
rmap: BTreeMap<(ObjectKey, PageIndex), Vec<Mapping>>
```

- 文件页和 swap 页都使用同一套 rmap。
- key 是对象页，不是物理页；swap-in 后物理帧可以变化。
- 维护点：
  - 文件/swap 缺页映射成功：插入；
  - `munmap` / `madvise(DONTNEED)`：删除；
  - `exit` / `execve`：清掉该 `space_id` 的所有条目；
  - `clone(CLONE_VM)`：共享 `space_id` 和 rmap；
  - `clone` 非 `CLONE_VM`：新 `space_id`，复制页表时建立新条目；
  - `mprotect`：不改；
  - `mremap`：未实现，实现时更新 va。

### 6.5 revoke 协议

页缓存 owner（VFS 或 virtmem）在释放已映射页前：

```text
1. 加页缓存锁：
     把页从 pages 移到 retired，标 Revoking
     收集 (object, idx, generation)
   解锁

2. task.revoke_pages(batch)        // 不持锁

3. task：
     加 rmap 锁，找到所有映射
     释放 rmap 锁
     对每个 address space：
       加 address_space 锁，清 PTE，收集 CachedPageRef/AnonPageRef
       释放 address_space 锁
       TLB shootdown
       drop 引用 -> owner.put_page

4. owner：
     加页缓存锁
     map_refs == 0 的页释放，删除 retired
     唤醒等待者
```

规则：

- **只 unmap，不 remap**；下一次缺页自然加载新页。
- `get_or_load` 必须检查 `retired/revoking`；旧页仍映射时不能分配新页。
- 不持页缓存锁调用 task；不持 address_space 锁 drop 引用。
- 失败时保留 `Revoking`，不释放旧页，返回 `EBUSY`/重试。
- 不允许 snapshot 语义：旧 PTE 必须被撤销，不能继续指向 owner 不再更新的旧页。

### 6.6 写路径与 truncate

- 当前 `vfs_write`：写文件 → invalidate → `task.revoke_pages` → 下次缺页加载新页。
- 不在本阶段实现可写文件页缓存（write-through + dirty/writeback）。
- 如果以后支持共享可写映射，再考虑写穿透页缓存。
- truncate 超出新 EOF：必须 revoke PTE；缺页返回 `SIGBUS`/`EFAULT`。
- 文件删除/覆盖：invalidate + revoke；旧映射不能继续指向旧页。

### 6.7 并发与 TLB

- 锁顺序：
  - 页缓存锁只用于页缓存状态，不跨域；
  - rmap 锁只用于 rmap，不跨域；
  - address_space 锁只用于 PTE，不跨域；
  - block 锁只在 I/O 路径。
- 不持锁跨域调用。
- 清 PTE 后必须 TLB shootdown；SMP 下跨 hart。
- 当前只有本地 `sfence_vma_all`，需要补远程 fence/IPI。

## 7. 交换对象与 swap 域

### 7.1 职责

| 组件 | 职责 |
|---|---|
| virtmem | swap 对象、`slot_map`、配额、回收决策 |
| swap 域 | free list、slot 分配/释放、slot 读写、flush、统计 |

### 7.2 接口

```rust
pub type SwapSlot = u64;

pub trait SwapDomain: Basic + DowncastSync {
    fn init(&self, backend: SwapBackendInfo) -> AlienResult<()>;
    fn alloc_slot(&self, object_id: u64) -> AlienResult<SwapSlot>;
    fn free_slot(&self, slot: SwapSlot) -> AlienResult<()>;
    fn read_slot(&self, slot: SwapSlot, buf: DVec<u8>) -> AlienResult<DVec<u8>>;
    fn write_slot(&self, slot: SwapSlot, buf: &DVec<u8>) -> AlienResult<()>;
    fn flush(&self) -> AlienResult<()>;
    fn stats(&self) -> AlienResult<SwapStats>;
}
```

### 7.3 后端

- **裸块/专用分区**：不经过 VFS，依赖 `swap -> block`，最干净。
- **swap file**：必须绕过 VFS 页缓存，否则 swap 页会进入文件页缓存，造成双份缓存和错误回写；需要 uncached/direct I/O 或 extent 直读。
- 建议先在 virtmem 内部做 `SwapBackend`，稳定后抽成 swap 域。

### 7.4 swap-out / swap-in

**swap-out：**

1. virtmem 选页；
2. `task.revoke_pages` 撤销映射；
3. `swap.alloc_slot`；
4. `swap.write_slot`；
5. 更新 `slot_map` 和 PTE 侧表；
6. 释放物理帧。

**swap-in：**

1. task 缺页，发现 swap entry；
2. `virtmem.get_swap_page`；
3. `swap.read_slot`；
4. 分配帧，安装 PTE；
5. 删除 `slot_map`，`swap.free_slot`。

### 7.5 PTE swap entry

两种选择：

- non-present PTE 保留位存 slot/object；
- task 侧表 `(space_id, va) -> SwapEntry`。

AlienOS 当前 `vmspace` 抽象不一定方便写任意 non-present PTE 位，**侧表更简单**；缺点是 task 多一份映射。

### 7.6 失败与热替换

- swap 域不可用：停止新 swap-out，保留脏页，返回 `ENOMEM`。
- swap 域崩溃：已换出页可能丢失；virtmem 标记 swap 失败，受影响进程失败。
- swap 域热替换：slot 内容仍在设备/文件；free list 可重建；`slot_map` 必须由 virtmem 转移。

## 8. 策略框架

### 8.1 事件源

| 来源 | 事件 | 当前状态 |
|---|---|---|
| task | 缺页、映射创建/销毁、revoke 结果、访问采样 | 缺页和映射生命周期已发送；revoke 结果/访问采样待补 |
| VFS | 文件页命中/未命中、预取、淘汰、失效 | 预取和 `INVALIDATE` 已发送；命中/未命中随预取事件携带；`EVICT` 待补 |
| virtmem | swap 页状态、swap-in/out、内存压力 | 已发送 |
| TCB | 全局帧压力、配额 | 待补 |

- 事件按区域聚合，带 `region_id`、`vma_id`、对象、偏移、页数、时间戳、序号和
  `faults/seq_run/hit/miss/dirty/idle` 统计字段。
- `vma_id` 目前等于 `region_id`；VMA 拆分、合并和 `mremap` 未实现。
- 聚合点放在 virtmem；`/dev/vmpolicy` 由 virtmem 提供。
- task/VFS 到 virtmem 的事件投递是同步调用；环已被接受，但应避免持锁。

### 8.2 区域与身份

- `region_id` 在 VMA 创建时分配，跨映射稳定。
- task 创建 VMA 时把区域注册到 virtmem/策略层。
- `vma_id` 随映射生命周期变化；`mremap` 未实现，当前 `vma_id == region_id`。
- 区域拆分/合并时策略一致性由 task 和策略层协调。

### 8.3 策略执行器

- 用户态 Rust 运行时，打开 `/dev/vmpolicy`；第一版是随应用启动的 in-process
  agent，只作用于自己的 pid/地址空间。
- `SETUP` 建立按 pid 的故障订阅：File region 缺页按 `sampling_ms` 上报
  `FAULT`，不需要先提交计划；新映射自动继承订阅，订阅随租约续期/失效。
- 读取事件、路由、调用 `Policy` / `PolicyFactory` / `PolicyRegistry`，提交计划。
- 计划包含预取深度、回收类别、驻留、写回提示、TTL、epoch。
- 计划缺失/过期/执行器失效时，回默认行为：
  - 文件缺页 task → VFS（默认不预取）；
  - swap 缺页 task → virtmem；
  - 干净页回收、脏 swap 页写回；有界顺序预取留作后续默认策略。
- 跨进程/跨域执行器、系统级 daemon 后续单独实现。

### 8.4 取消

- `KEEP_PAGES`：撤销计划/在途预取；当前唯一实现的模式。
- `DRAIN`：停止新计划，旧计划到期；接口保留，后续实现。
- `IMMEDIATE`：撤销计划，区域回默认；后续实现。
- `REBIND`：保留页面，切换策略；后续实现。
- `DROP_CLEAN`：释放干净页；已映射页走 `task.revoke_pages`；后续实现。
- `DROP_ALL_CLEAN`：连预取页一起释放；后续实现。
- 脏 swap 页先写回；失败保留并记录。

### 8.5 采样

- 当前访问信息来自缺页和预取事件；事件携带区域累计缺页、连续向前长度和
  预取命中/加载数。
- 页表 accessed/dirty 位采样和 idle hint 尚未实现；事件 `dirty`/`idle`
  字段先保留为 0。
- 缺页采样周期由执行器通过 `SETUP.sampling_ms` 设置。
- 没有提示时，执行器根据 `faults/seq_run/hit/miss` 和快照驻留推断热点。

## 9. 运行时集成

### 9.1 llama2.c / llama.cpp

- 权重文件：只读 mmap；VFS 文件页缓存 + 执行器计划驱动的顺序预取。
- 配置/分词器：`read()`，同样走 VFS 页缓存。
- KV cache：匿名内存；opt-in 绑定 swap 对象。
- 激活/logits：大块匿名；按阈值/提示决定是否 swap。
- 栈、堆、小对象：默认常驻。

### 9.2 匿名内存策略

不再“所有匿名页统一常驻写回”，改为：

1. 默认常驻；
2. 大块分配（阈值）或分配器拦截绑定 swap 对象；
3. 运行时提示（如 KV cache 分配后调用一次提示）；
4. 策略执行器按区域大小、访问频率、生命周期推断用途。

### 9.3 配额

- 以域/区域为单位设置；
- TCB 提供全局硬上限和按域记账；
- VFS/virtmem 维护各自预算；
- 策略执行器通过计划调整预取深度、驻留和回收类别；按区域调整预算留到后续；
- `/proc/vmpolicy/stats`、`/proc/pagecache` 提供调试数据。

## 10. 实施阶段

### M0：基线固化与观测

- QEMU/K3 基线、llama2.c 260K；
- 扩展统计：文件页、swap 页、rmap、revoke；
- 不改变行为。

### M1：task 全局 rmap

- 每个 `VmSpace` 分配 `space_id`；
- 文件缺页时注册映射；
- `munmap`/`madvise`/`exit`/`execve`/`clone` 维护；
- 先只做注册/查询，不改变行为；
- 验收：rmap 在 fork/clone/munmap/exit 后一致。

### M2：task.revoke_pages

- 查 rmap、清 PTE、TLB、收集并 drop 引用；
- 两阶段锁；
- 单核验证，再做 SMP TLB shootdown；
- 验收：撤销后无悬空 PTE，映射引用正确归零。

### M3：VFS 页缓存改造

- `get_or_load` 检查 `retired/revoking`；
- `invalidate` 同时扫描 `pages` 和 `retired`；
- 映射页调用 `task.revoke_pages`；
- 等 `map_refs == 0` 后释放；
- 回归 `pagecache-known-issues`、llama2.c。

### M4：swap 对象与 swap 域

- virtmem 内部 `SwapBackend`；
- `SwapObject` + `slot_map`；
- 匿名 mmap opt-in、按需缺页；
- swap-out/in 与 task.revoke 联动；
- 稳定后抽成 swap 域；
- 验收：配额压力下换出/换入正确。

### M5：策略 ABI 与执行器

- `/dev/vmpolicy` 在 virtmem；
- 事件聚合、计划协调、默认行为；
- 事件 ABI 已按 `design.md` 对齐（`VmPolicyEvent` 104 B）；
- 示例策略：Sequential、Resident、Default；执行器用 Rust 实现，第一版
  in-process，暂缓到 9C；
- 验收：执行器失效后回默认行为。

### M6：异步数据路径

- block 异步接口；
- 预取/写回/换出队列；
- swap 完成队列；
- 验收：缺页路径不等待用户态，尾延迟下降。

## 11. 验收

- 旧 PTE 不会指向已释放帧（无悬垂）。
- 同一 `(ObjectKey, page_idx)` 不会同时存在两个“当前”页。
- `retired/revoking` 页能被后续 invalidate/write 找到并处理。
- 回收已映射页时，PTE 撤销 + TLB 生效。
- `read()` 与 mmap 始终看到同一份文件页数据。
- truncate 后超出 EOF 的访问失败，而不是读旧页。
- rmap 在 fork/clone/munmap/exit/execve 后保持一致。
- swap-out/in 后数据正确，slot 无泄漏。
- 并发 write/mmap/fault/truncate 下无死锁。
- 策略执行器失效后回默认行为。
- 配额不足时返回错误，不破坏一致性。

## 12. 待定决策

1. 文件写路径：保持“写文件 + invalidate + revoke”，还是后续写穿透页缓存。
2. swap 后端：裸块/专用分区 vs swap file；swap file 如何绕过 VFS 页缓存。
3. PTE swap entry：保留位 vs task 侧表。
4. `slot_map` 的持久化/转移。
5. 异步完成：共享环 vs 回调。
6. 策略事件聚合：virtmem 统一聚合 vs 多域分别上报。
7. 配额执行点：TCB 硬上限 + 域预算 vs 每次分配查询。
8. `space_id` 分配与 `CLONE_VM` 共享。
9. TLB shootdown：SBI remote fence vs IPI。
10. 热替换 barrier：VFS/virtmem 替换时如何等待在途 revoke。
11. 是否支持共享可写文件映射、COW、`mremap`。

## 13. 与 `design.md` 的逐节差异

| `design.md` 位置 | 修订 |
|---|---|
| 设计原则 | “内核负责页表、页缓存、回收和写回”改为 TCB/task/VFS/virtmem/swap 分工；不存在单一内核页缓存 |
| 设计原则 | “文件页和交换页共用一套页缓存和状态机”改为“共用对象页接口/策略接口，状态机分开” |
| 架构总览 | 重画为 task/VFS/virtmem/swap/TCB/policy 的域图 |
| 对象、区域与身份 | VMA/region 在 task；创建时注册到 virtmem/策略层 |
| 页面读写与策略交互 | 文件缺页 task→VFS；swap 缺页 task→virtmem；不是“内核找对象读页” |
| 对象与页状态 | 拆成 FilePage、SwapPage、Mapping 三套状态 |
| `MemoryObject` / `CachedPage` | 不再使用单一 `CachedPage`；文件/swap/task 三个结构 |
| 文件对象 | 补充写文件 → invalidate → replay revoke；只读私有映射限制 |
| 交换对象 | 增加 swap 域、slot_map、swap file 绕过 VFS 页缓存 |
| 回收与配额 | 改为 TCB 硬上限 + VFS/virtmem 预算；回收走 task.revoke |
| 反向映射 | 改为 task 全局 rmap，key 是 `(ObjectKey, page_index)` |
| 并发控制 | 增加“不持锁跨域”、两阶段状态、rmap/address_space 锁、TLB shootdown |
| 策略路由 | 基本保留，补充事件源和 object key 来源 |
| 内核即时处理与用户态调整 | 改为 task/VFS/virtmem 即时处理 |
| 计划协调 | 明确在 virtmem/policy broker；检查配额/区域/在途 revoke |
| 取消与生命周期 | `DROP_CLEAN` 用 task.revoke 实现；更新“等 rmap 完成后再加入” |
| 策略通信接口 | `/dev/vmpolicy` 在 virtmem；事件来源 task/VFS/virtmem |
| 运行时集成 | 匿名内存 opt-in；不再统一常驻写回 |
| 异步数据路径 | 增加 swap 完成队列和 block 异步接口 |
| 统计 | 增加 swap/virtmem/rmap 统计；`/proc/pagecache` 只覆盖 VFS 文件页 |

## 14. 结论

`design.md` 的目标和访存分析保留；实现映射改为：

- **task**：VMA、页表、缺页、全局 rmap、revoke、TLB；
- **VFS**：文件页缓存、read/write、文件对象；
- **virtmem**：swap 对象页缓存、配额、回收决策、策略槽位、`/dev/vmpolicy`；
- **swap**：slot 分配、swap I/O；
- **TCB**：物理帧、页表根、TLB、全局硬上限；
- **策略执行器**：用户态路由和决策。

核心约束：

- 页缓存 owner 不释放仍有映射的页；
- 释放前必须 `task.revoke_pages`；
- `get_or_load` 必须检查 `retired/revoking`；
- 不允许 snapshot 语义；
- 接受受控环，用两阶段状态机和“不持锁跨域”管理；
- swap 不是 cache，swap file 必须绕过 VFS 页缓存。
