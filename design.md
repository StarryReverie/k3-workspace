# 设计文档

## 总览

边缘设备部署大语言模型时，模型参数和 KV cache 往往超过物理内存容量。存储带宽与延迟又无法被计算完全掩盖，推理过程会反复等待页加载。权重、KV cache 和专家权重的访问方式不同，统一使用一种内存页面管理策略无法在各种特殊情况下发挥最好的性能。

本项目的设计尝试把权重和 KV cache 的访问优化统一，基于一个通用的虚拟内存页面管理框架，为权重加载、KV cache 维护等场景定制不同的页面管理策略，对不同场景针对性优化。为了完成项目，我们选择 SpacemiT K3 开发板作为硬件，在 [AlienOS](https://github.com/Godones/Alien/tree/isolation) 的基础上实现设计。

本项目的设计要点包括以下三项。

1. 权重与 KV cache 统一为文件对象和交换对象，对象页共用一套生命周期接口和策略接口，文件页缓存与交换对象页分别由 VFS 和 virtmem 管理。
2. 内核提供机制与兜底，用户态负责路由与决策，策略以计划形式异步生效，避免把策略语义写进内核，也避免缺页路径等待用户态。
3. 异步数据路径承载预取、写回和换出，在边缘设备上降低缺页次数与读尾延迟，并为后续的异步文件系统工作提供数据路径基础。

本文描述内存对象、页缓存、反向映射、swap、配额与策略框架的设计，不包含各阶段记录、测试结果与实施顺序。

## 推理过程的访存分析

### 不同类型的访存特征

大语言模型推理分为预填充和解码两个阶段。预填充阶段需要一次处理整段 prompt，矩阵乘法的计算量大，权重读取以顺序为主，KV cache 在这个阶段集中写入。解码阶段每次生成一个 token，每层都要读取全部历史 KV，计算量小，访存占比高。两个阶段的瓶颈不同，预填充更接近计算受限，解码更容易受到内存带宽和存储延迟限制。

对于权重加载来说，权重按层存放，推理也是按层顺序读取。一次前向传播中，同一层的权重只使用一次，整个模型读取完后，直到下一次前向传播才会再次访问。权重是只读的，丢失后可以从模型文件重新读取。所以这个过程具有高度的固定特征。

对于 KV cache 来说，其规模随上下文线性增长。每个 token 每层保存一份键和一份值，字节数按下式估算。

```text
kv_bytes_per_token = n_layers * 2 * n_kv_heads * head_dim * bytes_per_element
```

以 32 层、32 个 KV 头、头维度 128、每元素 2 字节的模型为例，每 token 约 512 KiB，4K 上下文约 2 GiB。若模型使用 8 个 KV 头，每 token 降到约 128 KiB，4K 上下文约 512 MiB。在全量注意力下，解码时每个 token 都要读取全部历史 KV，读取量约等于当前上下文的 KV 总量。按 DRAM 带宽 10 GB/s 估算，2 GiB 的读取需要约 0.2 秒。按 SD 顺序带宽 50 MB/s 估算，需要约 40 秒。前一个数字说明 KV 读取会限制解码吞吐，后一个数字说明把活跃 KV 全量换出到外存不可行。

对于专家权重来说，每个 token 只激活部分专家，激活结果由路由网络决定。专家激活影响的是前馈层的权重常驻，不改变注意力层的 KV cache 结构。专家访问具有稀疏性和局部性，相邻 token 可能命中相同专家，层与层之间的路由结果也可能相关。

### 访存性能的影响因素

数据规模与页对齐影响预取和换出的粒度。在包括 AlienOS 的大多数 OS 中，4 KiB 页是最小加载单位，模型张量的起始偏移和长度有可能不能够按页对齐，导致首尾页会包含相邻张量的数据。按层读取时，读取范围需要覆盖整页，避免同一页被多次加载。KV cache 按块管理时，块大小应与页大小成整数倍，减少一个块跨多页带来的额外 I/O。上下文增长时，KV 的追加写入会落在最后一块，块内剩余空间不参与换出，内存配额计算需要把内部碎片计入。

硬件约束决定了预取距离和换出策略。DRAM 带宽决定 KV cache 读取的上限，存储带宽决定权重加载和 KV 换出的下限。各种存储硬件，特别是本项目使用的 K3 开发板的 SD 卡，它们的随机带宽明显低于顺序带宽，读取应尽量形成连续范围，避免跨层跳跃。同时，TLB 覆盖范围影响大模型的缺页开销，页表项数量过多会增加缺页处理时间。

## 现有系统与相关工作

本项目基于的 AlienOS 采用隔离域架构。AlienOS 把内核分为若干相互隔离的域，内核以最少代码处理地址空间、任务调度、中断和域间通信等基础功能，其他功能在不同的域中实现。其中，VFS 域负责文件系统接口、文件页缓存和文件描述符，块层和驱动域负责存储请求，任务域运行用户程序，其他域完成各自功能。域之间通过包装的函数调用和共享内存交互，既保证了安全性又避免了严格的微内核的 IPC 性能开销。

本项目选择 AlienOS 作为平台。VFS、块层、驱动、任务和调度已经按域拆分，文件页缓存、交换对象页、rmap 和策略槽位可以分别落在 VFS、virtmem 和 task，不需要把机制集中到单一内核模块。域运行在同一内核地址空间，通过函数代理和共享内存交互，避免了严格微内核的频繁 IPC，适合缺页、预取、回收和 TLB 刷新这类跨域热路径。域内 panic 可以被捕获，域可以独立替换，块设备域的崩溃恢复与热替换已有验证，这为执行器失效回退、VFS/virtmem 热替换和 revoke barrier 提供了隔离边界。AlienOS 支持 RISC-V 并已有 K3 适配，同时具备文件页缓存、mmap、块层整页读和 `/proc` 统计，项目可以在已有实现上继续改造。

AlienOS 已经具备文件按需加载、`read()` 与只读 `MAP_PRIVATE` 文件映射共用 VFS 文件页缓存、块层整页读、`/proc/pagecache` 统计和 `MADV_DONTNEED` / `MADV_WILLNEED`。在此基础上，内存对象与页面管理已经按以下方式实现。

当前实现按域分工。TCB 负责全局帧分配、硬性保留和按域预算。task 负责 VMA、页表、缺页、全局 rmap、批量 revoke 和 TLB。VFS 负责 4 KiB 文件页缓存、`get_or_load`、同步预取、失效与 revoke。virtmem 负责 `SwapObject`、`slot_map`、按需缺页、`MADV_PAGEOUT`、驻留页上限、`/dev/vmpolicy`、事件、计划和租约。swap 负责 slot 分配、读写和 `flush`。策略执行器是用户态的 Rust 运行时。

当前尚未实现的部分有共享或可写的文件映射（`MAP_SHARED`、`PROT_WRITE`）、`mremap`、可写文件页缓存、写时复制、异步完成队列、跨进程和系统级执行器、`EVICT` 事件、PTE accessed/dirty 采样与空闲提示、真实块设备的交换后端。文件写路径仍是“直接写文件 + invalidate + revoke”。

## 总体设计

### 设计原则

机制由 TCB、task、VFS、virtmem 和 swap 承担，策略由用户态执行器制定。框架本身不认识权重、KV cache、层或序列，这些概念由策略层引入。

系统不存在单一的全局页缓存。文件页缓存归 VFS，交换对象页归 virtmem，映射状态和 rmap 归 task，物理帧归 TCB。文件页、交换页和映射分别建模，统一的是对象页接口、配额接口和策略接口。页缓存所有者释放已映射页前必须调用 `task.revoke_pages` 撤销 PTE 并刷新 TLB，旧页仍被映射时不能分配新页，也不采用“旧映射保留旧页、新访问加载新页”的快照语义。

缺页和回收按已下发的计划执行，用户态延迟时由默认行为处理，计划过期或执行器失效后回到默认行为。VFS 与 task、virtmem 与 task 允许双向调用，用两阶段状态机和“不跨域持锁”管理。匿名内存采用显式启用方式，栈、堆和小对象默认常驻，KV cache、大块激活或显式提示的分配通过 `MAP_SWAP` 绑定交换对象后才进入换出路径。

### 架构总览

应用通过 `mmap` 建立 VMA。缺页时，VMA 找到内存对象，文件缺页由 task 向 VFS 取页，交换缺页由 task 向 virtmem 取页，页加载后 task 安装 PTE 并记录 rmap。VFS 和 virtmem 各自维护页状态，物理帧由 TCB 分配，swap 域负责 slot 分配和读写。事件汇聚到 virtmem，执行器读取事件并提交计划，计划协调后写入区域槽位。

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
    end
    subgraph vm["virtmem 域"]
        spc["交换对象页"]
        policy["配额 / 回收决策 / 策略槽位"]
    end
    subgraph sw["swap 域"]
        slot["slot 分配 / swap I/O"]
    end
    blk["block / fs"]
    tcb["TCB<br/>帧 / 页表根 / TLB"]
    exe["用户态策略执行器"]
    app -->|mmap / 缺页| task
    fault -->|文件缺页| fpc
    fault -->|交换缺页| spc
    fpc --> blk
    spc --> slot
    slot --> blk
    fpc -->|revoke| rmap
    spc -->|revoke| rmap
    rmap --> pte
    task --> tcb
    vm --> tcb
    exe -->|事件 / 计划| vm
```

### 对象、区域与身份

页归内存对象所有，VMA 是它在当前地址空间里的视图。对象键 `ObjectKey` 分为 `File(FileObjectId)` 和 `Swap(SwapObjectId)` 两类。只读数据放在文件对象中，页加载后是干净页，回收时直接释放。可写数据放在交换对象中，页会变脏，回收前需要写回。

VMA 创建时绑定策略区域，可以覆盖整个对象或其中一段映射。`mmap` 允许携带策略标识，调用方没有提供时由用户态按文件路径、对象名字或进程属性选择，内核保存标识，规则交给用户态解释。task 在创建 VMA 时分配 `region_id` 并注册到 virtmem，每个地址空间分配稳定的 `space_id`，`CLONE_VM` 共享地址空间和区域。当前一个 region 对应一个 VMA，拆分、合并和 `mremap` 尚未实现，所以 `vma_id` 暂等于 `region_id`。内核处理用户态操作时同时检查地址空间和页版本，确保操作落在当前映射内。

### 页面读写与策略交互

文件缺页时，task 向 VFS `get_page`，VFS 在文件页缓存命中或加载，task 安装 PTE 并记录 rmap。交换缺页时，task 向 virtmem `get_swap_page`，virtmem 通过 swap 域读取 slot，task 安装 PTE 并记录 rmap。`read()` 由 VFS 直接走文件页缓存，不经过 virtmem。预取只把页放进页缓存，不建立 PTE。

页缓存所有者回收或失效已映射页时，先把页移入 `retired` 并标记 `revoking`，再调用 `task.revoke_pages` 撤销 PTE 和 TLB，等 `map_refs` 归零后释放帧。revoke 只解除映射，下一次缺页重新加载。

策略交互分成采集、决策和协调三段。task、VFS 和 virtmem 把缺页、预取、区域生命周期、swap 状态、压力、失效和访问采样事件按区域聚合到 virtmem。执行器读取事件，完成路由和预测后提交计划。virtmem 协调器合并同区域请求，检查配额、优先级、范围和有效期，写入区域槽位并把文件计划转给 task 和 VFS。计划缺失或过期时执行默认行为。

## 内存对象与页面管理

### 对象与页

页大小为 4 KiB，页索引是对象内的页号。三类结构分别位于 VFS、virtmem 和 task。VFS 的 `FilePage` 保存 `key`、`index`、`state`、`generation`、`frame` 和 `map_refs`，virtmem 的 `SwapPage` 保存 `object_id`、`index`、`slot`、`state`、`generation`、`frame` 和 `map_refs`，task 的 `Mapping` 保存 `object`、`index`、`generation`、`space_id` 和 `va`。`generation` 标识对象页版本，旧映射释放旧 generation，不能误伤新页。

### 状态机

三类对象分别维护状态。

| 对象 | 状态 |
|---|---|
| 文件页（VFS） | `Loading` / `Ready` / `Failed`。映射页失效时移入 `retired` 并标记 `Revoking` |
| 交换页（virtmem） | `Absent` / `Loading` / `Ready` / `Swapped` / `Revoking` |
| 映射（task） | `NotMapped` / `Mapped` / `Revoking` / `Swapped` |

文件页加载失败后等待重试，写入文件后旧页失效。交换页首次访问得到零页，换出时撤销映射并写回 slot，再次访问时从 slot 读回。旧版本页进入 `retired`，其映射通过 revoke 撤销。

### 文件对象

文件对象承载只读文件，当前用于模型权重，映射只支持只读私有 `MAP_PRIVATE`。页加载后保持干净，回收时可以直接释放。整页越过文件末尾时返回错误，最后一页按短读处理并用零填充。

文件被写入、截断、删除或覆盖时，VFS 把映射页移入 `retired`，调用 `task.revoke_pages` 撤销旧 PTE，等 `map_refs` 归零后释放，后续访问重新加载当前内容。`write_page` 返回不支持，当前写路径是“直接写文件 + invalidate + revoke”。`get_or_load` 必须检查 `retired` 和 `revoking`，旧页仍被映射时不能分配新页，多次重试仍无法清空时返回 `EBUSY`。

### 交换对象

交换对象承载可写内存，当前用于 KV cache 和显式启用交换的大块匿名内存。`mmap` 带 `MAP_SWAP` 时创建交换对象，页面不预分配，首次访问得到零页，普通匿名映射仍一次分配并常驻。virtmem 持有 `SwapObject { id, capacity, slot_map }`，`slot_map` 记录对象页到 slot 的映射。私有 `fork()` 遇到 `MAP_SWAP` 区域返回 `EINVAL`，`CLONE_VM` 共享地址空间和对象。

swap 域持有 slot 空闲表和槽帧，负责 slot 分配、读写、`flush` 和统计，不接触 PTE、rmap 或对象策略。交换后端可以是裸块设备或专用分区，交换文件必须绕过 VFS 页缓存。当前使用 256 个 slot 的 RAM 后端验证机制。

换出时，virtmem 选择页面，调用 `task.revoke_pages` 撤销映射，分配 slot 并写入，更新 `slot_map` 后释放物理帧，`MADV_PAGEOUT` 触发显式换出。先撤销 PTE 再写交换区，写成功后才释放帧，失败时释放 slot 并保留物理页和映射。换入时，task 缺页向 virtmem 取页，读取 slot、分配帧、安装 PTE，并删除 `slot_map` 条目、释放 slot，失败时保留已换出状态。PTE 不保存换出信息，页面状态由 `SwapPage` 决定。

交换对象销毁时释放所有 slot。销毁前必须先撤销所有映射，有在途换出时返回 `EBUSY`，对象延迟到地址空间析构时释放。

### 回收与配额

配额分成全局硬性上限、按域预算和按对象预算。TCB 负责全局帧分配和硬性保留，当前 `FRAME_RESERVE` 为 2048 帧（8 MiB），单个域最多占用总帧的 75%。VFS 文件页缓存上限当前为 8192 页（32 MiB），virtmem 有 4096 页的交换驻留上限和 slot 配额。

配额计算计入在途加载页、写回页和页表页，避免重复计数。分配路径使用可失败接口，帧不足时返回 `ENOMEM`，不触发 panic。VFS 和 virtmem 在剩余帧低于低水位（当前 512 帧，2 MiB）时触发压力回收，VFS 淘汰未映射的干净页，virtmem 即使未到驻留上限也尝试换出交换页。没有可回收页时返回 `ENOMEM`。

回收器按 `evict_class` 和最近使用时间选择候选，PTE 访问位采样尚未实现。回收时先释放未映射的干净文件页和干净交换页，再对已映射页调用 `task.revoke_pages` 撤销 PTE 和 TLB，脏交换页先写回所属对象，配额仍不足时返回 `ENOMEM`。活跃区域可以通过计划跳过回收，空闲区域整段写回。同一页反复加载和释放时，回收器提高其优先级或暂时跳过。

### 反向映射

反向映射（rmap）记录对象页和虚拟映射的对应关系，放在 task 域，是全局表。

```rust
rmap: BTreeMap<(ObjectKey, PageIndex), Vec<Mapping>>
```

键使用对象页，因为 swap-in 后物理帧会变化。文件页和交换页共用同一套 rmap，一个文件页可能被多个地址空间映射，所以 rmap 是全局的。task 还维护按 `(space_id, va)` 的索引。

维护点包括缺页映射时插入，`munmap` 或 `madvise(DONTNEED)` 时删除，`exit` 或 `execve` 时清除该 `space_id` 的全部条目。`CLONE_VM` 共享 `space_id` 和 rmap，非 `CLONE_VM` 的 clone 分配新 `space_id`。`mprotect` 不改 rmap，`mremap` 实现时迁移 VA。缺页安装 PTE 和插入 rmap 在同一地址空间锁内完成。

核心不变量是对每个 `(ObjectKey, PageIndex)` 最多只有一个“当前”页，旧页仍被映射时在撤销前不能分配新页。退出和 revoke 并发可能留下过期 rmap 条目，revoke 通过校验 PTE 的物理地址和 generation 精确删除并计数。

revoke 协议分四步。所有者持页缓存锁把页移入 `retired` 并标记 `Revoking`，收集 `(page index, generation)` 后释放锁。所有者不持页缓存锁调用 `task.revoke_pages(object, pages)`。task 先加 rmap 锁找到映射并按 `space_id` 分组，释放锁后逐个地址空间清除 PTE 并收集页引用，随后刷新 TLB 并释放引用。所有者重新加锁，释放 `map_refs` 归零的 `retired` 页并唤醒等待者。

revoke 支持批量 `(page index, generation)`，一次失效或换出只广播一次 TLB。SMP 下 TLB 广播通过远程 fence 完成，当前依赖 OpenSBI 1.x 的 RFENCE 同步语义，广播失败时返回错误并计入计数，K3 固件需要单独确认。失败时保留 `Revoking` 状态，不释放旧页，调用方返回 `EBUSY` 或重试。

### 并发控制

跨域调用前释放本地锁，返回后再加锁。不持页缓存锁调用 task，不持 address_space 锁调用 VFS 或 virtmem，也不持该锁释放页引用。页缓存锁、rmap 锁和 address_space 锁只保护各自状态，块层锁只在 I/O 路径使用。

跨域前的状态在释放锁前设置，例如 `Retired`、`Revoking`、`Loading`、`Swapped`，返回后收尾。页引用通过延迟队列在释放地址空间锁后归还所有者。缺页碰到 `Revoking` 页时等待或重试。VFS 和 virtmem 热替换前先拒绝新查找，等待在途 revoke 和加载结束，再释放域资源。

## 策略框架

### 策略路由

策略执行器是一个通用的用户态运行时，负责从内核接收事件、为事件找到匹配的策略、调用策略函数，并把生成的计划交回内核。它面对的是事件、区域和计划，至于权重、KV cache、层、序列这些概念，则由具体策略自行引入。

路由规则放在用户态配置，选择器可以是 VMA 标签、区域标识、路径、进程、域或对象键。区域创建时执行器完成一次匹配并写入区域表，后续事件携带 `region_id` 即可。规则按优先级排序，优先级相同时更具体的规则先匹配。第一版执行器只服务自己的 pid 和地址空间，`Process`、`Domain`、`PathPrefix` 规则先保留接口，跨进程和跨域执行器后续实现。

```rust
enum Selector {
    VmaTag(u64),
    Region(u32),
    PathPrefix(String),
    Process(u32),
    Domain(u32),
    ObjectKey(ObjectKey),
}

struct PolicyRule {
    priority: u32,
    selector: Selector,
    policy: String,
    params: PolicyParams,
}

impl RuleTable {
    fn add(&mut self, rule: PolicyRule) -> RuleId;
    fn remove(&mut self, id: RuleId);
}
```

事件在区域一级聚合，由 virtmem 统一收集并编号。事件类型和字段语义见“策略通信接口”一节。

### 内核即时处理与用户态调整

缺页和回收首先由内核按域处理。文件缺页由 task 向 VFS 取页，默认按需读取。只有执行器下发预取深度时，task 才按计划触发文件顺序预取。交换缺页由 task 向 virtmem 取页，virtmem 通过 swap 域读回 slot。回收时先释放未映射的干净页，再把脏交换页写回所属对象，已映射页先经 `task.revoke_pages` 撤销页表项。计划只用来调整参数。

执行器随后按周期读取事件，合并同一区域的事件，调用策略函数后批量提交计划。周期可以随事件率、命中率、队列深度和负载阶段调整，队列满时内核合并或丢弃最旧事件并记录丢失数量。事件读取目前非阻塞，执行器通过 `poll` 轮询，阻塞等待或共享环留到后续实现。

访问信息目前来自缺页和预取事件。缺页给出对象页号，预取事件给出本次检查、命中、加载和跳过的页数，累计值随事件下发。常驻访问的页表项 accessed/dirty 采样和空闲提示尚未实现，`dirty` 与 `idle` 字段先保留为 0。

### 计划协调与默认行为

计划描述一个区域接下来的处理方式，字段包含预取深度、回收类别、驻留状态、写回提示、有效期和 epoch。预取深度决定向前读取的页数，回收类别决定配额紧张时的回收顺序，驻留状态让区域尽量留在内存，写回提示允许空闲时写回。计划在 virtmem 协调，文件页计划转给 task 和 VFS，swap 计划留在 virtmem，预取范围上限和页版本等字段留到后续扩展。

同一区域收到多个计划时，协调器按优先级和范围取舍，执行前检查配额、页数上限、在途请求数量和调用者权限。计划带有效期和 epoch，过期或 epoch 不匹配就丢弃，TTL 在接收时夹到执行器租约结束。回收和预取有限速，计划切换时加入滞回，避免参数来回跳。

计划缺失、过期或执行器失效时，内核回到默认行为。文件缺页由 task 按需读取 VFS 页缓存，默认不预取，交换缺页由 task 向 virtmem 取页。干净页回收、脏交换页写回和匿名页的保留或换出继续由内核完成。当前默认文件预取保持关闭，有界顺序预取留作后续默认策略。

执行器超时或崩溃时，租约结束，内核清空它的计划并回到默认行为，已提交的计划在接收时已夹到租约结束，不会无限期生效。事件队列满时，内核合并事件并记录丢失数量，执行器通过快照恢复。计划越权时，内核检查区域归属和范围，拒绝跨域操作。计划导致频繁回收时，协调器会限速并提高滞回阈值。

### 策略注册与接口规范

策略 API 分两层。内核处理注册有效期、事件和计划，用户态执行器负责注册、路由和调用，策略实现留在执行器里。当前策略静态编译进执行器，示例策略包括顺序读取、常驻写回和默认策略。

```rust
trait Policy: Send {
    fn init(&mut self, cfg: &PolicyConfig) -> Result<(), PolicyError>;
    fn decide(
        &mut self,
        input: &PolicyInput<'_>,
        output: &mut PolicyOutput<'_>,
    ) -> Result<(), PolicyError>;
    fn fini(&mut self, reason: CancelReason);
}

trait PolicyFactory {
    fn name(&self) -> &'static str;
    fn create(&self, cfg: &PolicyConfig) -> Result<Box<dyn Policy>, PolicyError>;
}

static FACTORIES: &[&dyn PolicyFactory] = &[&SequentialFactory, &ResidentFactory, &DefaultFactory];

fn build_registry(factories: &'static [&'static dyn PolicyFactory]) -> PolicyRegistry;
fn disable_policy(registry: &mut PolicyRegistry, name: &str, mode: CancelMode);
```

策略函数按事件批次调用，输入是事件、区域快照和全局上下文，输出是一批计划。

```rust
struct PolicyInput<'a> {
    now_ns: u64,
    phase: u32, // 由策略定义的阶段值
    regions: &'a [RegionSnapshot],
    events: &'a [VmPolicyEvent],
    ctx: &'a PolicyContext,
}

struct PolicyOutput<'a> {
    plans: &'a mut [VmPolicyPlan],
    nr_plans: usize,
    flags: u32, // REQUEST_SNAPSHOT / SET_SAMPLING
    sampling_ms: u32,
}
```

区域快照给出 `region_id` 和 `vma_id`、对象身份、`offset` 和 `pages`、`resident` 和 `swapped` 以及当前计划。文件区域的 `resident` 是页缓存驻留页数，匿名区域按整段常驻统计，只有交换区域同时给出驻留和已换出页数。VMA 标签、`dirty`、`mapped` 计数和每区域 `region_state` 留到后续扩展。执行器用 `region_id` 维护每区域状态，内核不访问策略私有数据。

`decide` 在策略执行器的线程里运行，调用期间不阻塞，使用执行器提供的缓冲区。它返回计划数量，0 表示这一批不调整。超时或返回错误时，执行器丢弃本批输出并计数，连续失败就降级到默认行为。顺序策略根据 `FAULT` 的 `seq_run`、对象页号和预取命中/加载统计检测顺序访问，达到阈值时提交预取计划，随机访问增多时取消。常驻策略根据 `SWAP_IN`、`PRESSURE` 和快照驻留统计维护 `residency` 计划，长时间没有换入时取消。默认策略不提交计划。

### 取消与生命周期

取消分三层，分别对应策略注册、区域计划和在途 I/O。策略注册这一层由 `disable_policy` 完成，停用策略后，已有区域按模式处理。

| 模式 | 行为 |
|---|---|
| `KEEP_PAGES` | 撤销计划和在途预取，页面留给默认行为回收，当前已实现 |
| `DRAIN` | 停止生成新计划，旧计划保留到有效期结束，返回 `ENOSYS` |
| `IMMEDIATE` | 立即撤销该策略的全部计划，区域改绑默认策略，返回 `ENOSYS` |
| `REBIND` | 保留页面，切换策略后重新下发计划，返回 `ENOSYS` |
| `DROP_CLEAN` / `DROP_ALL_CLEAN` | 额外释放干净页或预取页，等反向回收完整后实现，返回 `ENOSYS` |

第一版只开放 `KEEP_PAGES`，其余模式返回 `ENOSYS`，避免静默丢页。取消区域计划通过策略通信接口执行。

```rust
// ABI: vmpolicy_cancel
#[repr(C)]
pub struct VmPolicyCancel {
    pub version: u32,
    pub region_id: u32,   // 0 表示全部
    pub mode: u32,        // KEEP_PAGES / DROP_CLEAN / DROP_ALL_CLEAN
    pub reserved: u32,
    pub epoch: u64,
}

unsafe { ioctl(fd, VMPOLICY_CANCEL, &cancel)? };
```

取消后递增区域 epoch，旧计划和在途决策随之失效，task 和 VFS 的本地计划副本同步清除。

在途 I/O 里，预取可以取消，已完成的预取页按页面模式处理，写回提交后等它完成或重试。区域销毁时内核自动取消计划、发送 `REGION_DESTROY` 并清除对应文件计划。注册有效期、租约和关闭 fd 的兜底规则见“注册、取消与权限”一节。

## 策略通信接口

### 设备与批量操作

策略执行器和内核之间通过 `/dev/vmpolicy` 交换事件与计划，设备由 virtmem 提供。执行器用 `ioctl` 配置采样周期、事件掩码、队列上限和注册有效期。`SETUP` 前 `read` 返回文本统计，`SETUP` 后切换为二进制事件流，每次 `read` 消费事件并返回 `[u32 count][VmPolicyEvent...]`。事件通过 `poll` 等待，计划通过 `write` 或 `ioctl` 提交，统计通过 `STATS` 读取。

### 事件与计划

当前发送的事件是 `REGION_CREATE`、`REGION_DESTROY`、`FAULT`、`PREFETCH`、`SWAP_IN`、`SWAP_OUT`、`SWAP_ERROR`、`PRESSURE`、`START` 和 `INVALIDATE`（事件号 1–10）。`EVICT`（11）只保留事件号，页缓存淘汰点尚未推送。访问采样、空闲提示、写回结果和 revoke 结果留到后续扩展。执行器发现序号缺口时调用 `VMPOLICY_SNAPSHOT` 获取全量状态。

`INVALIDATE` 由 VFS 在写、截断、删除或覆盖后原生发送，是对象级事件，`region_id` 和 `vma_id` 为 0，`object_id` 是与区域快照一致的打开句柄，`offset` 是起始对象页号，`pages` 是失效条目数，统计字段为 0。执行器按 `object_id` 和页号匹配区域，文件区域快照的 `offset` 是字节偏移，比较前需要换算。

事件结构体定义如下。

```rust
// ABI: vmpolicy_event
#[repr(C)]
pub struct VmPolicyEvent {
    pub version: u32,
    pub r#type: u32,
    pub region_id: u32,
    pub vma_id: u32,
    pub object_id: u64,
    pub offset: u64,
    pub pages: u32,
    pub flags: u32,
    pub seq: u64,
    pub timestamp: u64,
    pub faults: u64,
    pub seq_run: u64,
    pub hit: u64,
    pub miss: u64,
    pub dirty: u64,
    pub idle: u64,
}
```

结构大小为 104 字节，字段语义如下。

- `type` 取 `VM_POLICY_EVENT_*`，`object_id` 在文件对象中为打开句柄，交换对象为 `SwapObjectId`，`offset` 为对象页号。
- `vma_id` 当前等于 `region_id`，VMA 拆分、合并和 `mremap` 实现后再分离。
- `faults` 为区域累计上报的缺页事件数，受 `sampling_ms` 合并，swap-in 也计入。
- `seq_run` 为连续向前缺页事件长度，页号回退时重置为 1，同页重复保持不变。
- `hit` 和 `miss` 为区域累计预取命中数和加载数，swap-in 记为 `miss`。
- `dirty` 和 `idle` 先保留为 0，等写回跟踪和空闲采样实现。

`SETUP.sampling_ms` 决定缺页事件的合并周期，上限为 1000 ms，0 按 1 ms 处理。同一区域在采样周期内只上报一次 `FAULT`。

计划描述一个区域接下来的处理方式，virtmem 协调后写入区域槽位。计划结构体定义如下。

```rust
// ABI: vmpolicy_plan
#[repr(C)]
pub struct VmPolicyPlan {
    pub version: u32,
    pub region_id: u32,
    pub ttl_ms: u32,
    pub prefetch_depth: u32,
    pub evict_class: u32,
    pub residency: u32,
    pub writeback_hint: u32,
    pub flags: u32,
    pub epoch: u64,
    pub reserved: u64,
}
```

`SUBMIT` 返回接受、拒绝和过期的数量，并校验版本、区域归属、epoch、TTL、预取深度和驻留状态。文件计划转给 task 和 VFS，VFS 按 `(PageKey, region_id)` 保存，单次预取最多 8 页。

### 注册、取消与权限

策略执行器启动后登记注册有效期，并通过 `VMPOLICY_KEEPALIVE` 续期。`SETUP` 建立按 pid 的故障订阅，该 pid 的 File region 缺页按 `sampling_ms` 上报 `FAULT`，新映射自动继承订阅，执行器不需要先提交 `prefetch_depth=0` 的计划。订阅跟随租约，`KEEPALIVE` 续期，租约到期后停止，`CANCEL` 只清计划。有效期结束或进程退出后，内核停止应用该执行器的计划并回到默认行为。关闭 fd 不立即清除注册信息，租约到期是兜底。

`ioctl` 请求包括 `VMPOLICY_SETUP`、`VMPOLICY_SUBMIT`、`VMPOLICY_CANCEL`、`VMPOLICY_SNAPSHOT`、`VMPOLICY_KEEPALIVE` 和 `VMPOLICY_STATS`。第一个 `SETUP` 的 pid 成为执行器，其他 pid 返回 `EPERM`。`SETUP` 返回新的 epoch，同一执行器重新 `SETUP` 会清空旧计划。

设备按域隔离，策略域以外的进程打开会返回权限错误，`read` 和 `poll` 也检查调用者 pid，只有执行器能消费事件。计划中的 `region_id` 必须属于调用者所在域，跨域请求会被拒绝并计数。结构带版本字段和保留字段，新增字段通过保留字段扩展，旧版本执行器可以继续使用已有字段。结构大小或版本不匹配时内核返回明确错误，不静默截断。

## 运行时集成

运行时集成的起点是内核已经掌握的信息。文件映射的 VMA 关联到内存对象，带有对象标识与路径、区域范围和访问权限，匿名分配给出区域大小、起始地址和所属进程。执行器依据这些特征完成路由，缺页与回收由内核按计划执行。

推理运行时同时用到这两类来源。llama2.c 用 `fopen` 和 `fread` 读取配置与分词器，用 `open` 和只读私有 `mmap` 映射检查点，`malloc_run_state` 用 `calloc` 分配激活缓冲、KV cache、注意力和 logits，其中 `key_cache` 与 `value_cache` 是两块独立的匿名内存。llama.cpp 默认用 `mmap` 加载 GGUF，`--no-mmap` 时改用 `read`，CPU 后端的 KV cache 由 ggml 缓冲区分配器管理，属于匿名内存。

文件映射区域按路径绑定策略。模型文件打开或映射时，内核记录对象标识与路径，执行器据此选择策略并产生计划。第一版执行器先按 `region_id` 和对象类型路由，路径前缀规则后续补。文件被替换或删除后，页缓存按对象键失效相关页，已映射页经 revoke 撤销后重新加载。

匿名区域默认常驻，不进入交换对象。推理运行时需要把 KV cache 或大块激活纳入交换时，使用 `MAP_SWAP` 显式声明区域语义，由执行器按区域大小、访问频率、生命周期和 swap 事件决定驻留与换出。没有提示时执行器只能根据统计推断用途，代价是粒度较粗。

需要更细的控制时，运行时可以显式声明区域语义，例如在构建期拦截分配器，对超过阈值的大块分配建立带策略标识的交换区域，或在分配 KV cache 后调用一次提示接口。具体策略仍由执行器决定。

内存配额以域和对象为单位设置，TCB 提供全局帧硬性上限和按域记账，VFS 与 virtmem 维护各自预算，执行器通过计划调整参数。用量越过配额时触发回收，之后仍有缺口则返回内存不足，配额值和当前用量可从 `/proc/vmpolicy/stats`、`/proc/pagecache` 和 `/proc/meminfo` 读取。
