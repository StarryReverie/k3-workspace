# 内存受限 LLM 推理的文件路径异步化与预取规划

日期：2026-12-06
状态：第 1 部分地基已完成；预取策略与异步数据路径待做。第一阶段剩余目标
单独记录在 [`llama2-runtime-followup.md`](llama2-runtime-followup.md)
范围：在 AlienOS `isolation` 上跑通真实 LLM 运行时，把文件数据路径改造成
future 驱动，并在其上实现用户态可编程的页面预取策略；元数据路径、新异步
系统调用 ABI 与可写 mmap 暂不纳入

相关文档：[`k3-ai-cores.md`](k3-ai-cores.md)、[`roadmap.md`](roadmap.md)、
[`../setup/k3-storage.md`](../setup/k3-storage.md)、
[`../testing/k3-storage.md`](../testing/k3-storage.md)

## 1. 结论

这套工作分三部分，共用同一条
`VFS → 页缓存 → 块层 → 驱动` 数据路径：

| 部分 | 定位 | 主要产出 |
|---|---|---|
| 1. syscall 与运行时 | 地基 | 文件 mmap、页缓存、`madvise`，真实 LLM 可运行 |
| 2. 页缓存与预取策略 | 主线 | 事件环、计划缓存、用户态策略守护进程 |
| 3. 异步运行时与 future | 内核机制 | 数据路径非阻塞、多请求并发、异步写回 |

第 2 部分不依赖第 3 部分：先用同步预取线程也能验证策略。第 3 部分不依赖
完整运行时：可用合成负载先做块层和页缓存。第 1 部分是硬前置：没有文件
mmap，后面都没有真实负载。

成功标准不是“代码写完”，而是三组可比数据：冷/热 cache 下的模型加载时间、
内存上限下的 prompt/generation 吞吐、开/关预取策略的命中率与尾延迟。

## 2. 现状

以下事实来自当前代码，决定了实施顺序：

| 能力 | 现状 | 位置 |
|---|---|---|
| 文件 mmap | `do_mmap` 接收 fd/offset，但总是分配匿名页框，从不读取文件内容 | `domains/common/task/task/src/syscall/mmap.rs` |
| 延迟映射 | 映射时按 `len / FRAME_SIZE` 立即分配全部页框 | 同上 |
| 缺页 | `do_load_page_fault` 只做 `protect`，页早已映射 | 同上 |
| 页回收 | `FrameTracker` 的 `Drop` 直接释放，无 map count | `domain-lib/basic/src/vm/frame.rs` |
| `madvise` | `sys_madvise` 直接返回 0 | `domains/common/syscall/syscall/src/task/resource.rs` |
| 页缓存 | 16384 帧 × 4 KiB（64 MiB），512 B 扇区 LRU；缺页时持锁串行发 8 次 `read_block` | `domains/drivers/cache_blk/cache_blk/src/lib.rs` |
| virtio-blk | `handle_irq` 为 `todo!()`，中断被注释，`Mutex` 内忙等 | `domains/drivers/virtio_mmio_block/virtio_mmio_block/src/lib.rs` |
| K3 SD | 纯 PIO SDHCI，逐字读 `REG_BUFFER`，`handle_irq` 为空 | `domains/drivers/k3_sd/k3_sd/src/sdhci.rs` |
| 调度 | 每 hart 一个 `cpu_loop`，空闲时 `spin_loop()` | `kernel/src/task/processor.rs` |
| 内核态抢占 | 内核态 timer trap 只设置下一次触发，不重新调度 | `kernel/src/trap/mod.rs` |
| 域模型 | 同地址空间 trait 对象直接调用，外层 `RwLock`/RCU | `domain-lib/gproxy/src/rwlock_impl.rs` |

两个直接结论：

1. 一次 4 KiB 读要经过 8 次串行跨域调用和 8 次设备往返；先把请求粒度与
   并发度修好，收益大于复制优化。
2. 当前没有任何“内核在后台推进 I/O”的机制；异步化必须从块层开始，而不是
   从系统调用接口开始。

上表是立项时的现状。第 1 部分此后已经完成文件 mmap、VFS 页缓存、块层整页
读、`madvise` 和 llama2.c 260K 验证；当前缺口、板端计划和 llama.cpp 移植
顺序见 [`llama2-runtime-followup.md`](llama2-runtime-followup.md)。

## 3. 范围与边界

| 纳入 | 不纳入 |
|---|---|
| 只读文件 `mmap(MAP_PRIVATE, PROT_READ)` | 可写 mmap、COW 与完整写回语义（首期） |
| 4 KiB 页缓存、页状态与引用计数 | 元数据路径（lookup/create/unlink/rename）异步化 |
| 读数据路径异步化 | 新异步 I/O 系统调用 ABI |
| 异步 writeback 与 `fsync` 完成 | 分布式或网络文件系统 |
| 预取/驱逐策略框架 | NVMe 适配 |
| `madvise`/`fadvise` 语义 | A100/IME 推理后端（可选加分，不阻塞主线） |

元数据路径不纳入的理由：LLM 推理以权重读取、缺页和 KV cache 写回为主，
元数据操作很少；而元数据异步化涉及目录锁、日志和事务语义，收益低、风险高。
这一点应写入论文与报告的“范围与限制”。

## 4. 第 1 部分：补全 syscall，移植 LLM 运行时

### 4.1 目标

让真实 LLM 运行时通过 mmap 加载权重并正确生成，且能在设定内存上限内完成。

### 4.2 可行性验证

1. 在 AlienOS 上运行静态 musl 的 C++ hello world，覆盖 STL、`std::thread`、
   `mmap`、`futex` 与 `clock_gettime`。
2. 在板上 Linux 用 `strace -f -c` 运行 `llama_cli`，按调用频率与阻塞点排序，
   得到真实的 syscall 清单，而不是凭经验补。
3. 运行时选择：
   - 先用 `llama2.c`（纯 C、单文件）验证 mmap 与计算链路；
   - 再移植 llama.cpp/ggml，静态编译，关闭 `GGML_BACKEND_DL` 与 `LLAMA_CURL`。

### 4.3 内核地基

| 能力 | 要做的 |
|---|---|
| 文件 mmap | 只读、延迟映射；`VmArea` 记录文件与偏移，缺页时取页 |
| 页缓存 | 4 KiB 页粒度；`Absent/Loading/Ready/Failed` 状态；同页并发去重 |
| 缺页 | 查 VMA → 放锁 → 取页 → 允许睡眠 → 重新加锁映射 |
| 引用计数 | map count、cache 引用、在途 I/O 引用；`munmap` 只减计数 |
| `madvise` | `WILLNEED`、`DONTNEED`、`SEQUENTIAL`、`RANDOM` |
| `fadvise64` | 文件级预取与丢弃提示 |
| 反向映射 | 缓存淘汰时能定位并取消映射，首期可先跳过被映射页 |
| 线程与时钟 | futex、clone、TLS、亲和性、时钟的回归 |

### 4.4 验收

- 权重通过 mmap 加载，常驻内存不随模型大小线性增长；
- 输出与 Linux 基线一致；
- 记录冷/热 cache 加载时间、吞吐、缺页次数；
- 形成“AlienOS stock 对 Linux stock”的第一张对比表。

## 5. 第 2 部分：页缓存与预取策略框架

### 5.1 目标

在不修改运行时的情况下，让用户态策略影响内核的预取与驱逐，并用 LLM 负载
验证收益。

### 5.2 内核机制

```text
访问事件 → 窗口合并 → 有界事件环 → 用户守护进程
                                      │
                                      ▼
                 计划缓存（per inode：extent + depth + priority + ttl）
                                      │
                                      ▼
                     madvise/fadvise → 异步填充或驱逐
```

- 事件字段：文件、偏移、长度、读/写、命中/未命中、顺序提示、时间戳。
- 合并：按文件维护滑动窗口，按页数或时间关闭，避免每 4 KiB 一条。
- 计划缓存：读路径只查表，不回调用户态；用 SRCU 发布新版本。
- 执行：`WILLNEED` 提交预取；`DONTNEED` 只淘汰干净、未映射页；在途去重并
  设置上限。
- 回退：无策略、守护进程退出或队列满时，走内核默认顺序 readahead。
- 淘汰：用户态给 `HOT/WARM/COLD` 优先级，内核按优先级再按 LRU 选择。

### 5.3 用户态守护进程

- 通过 procfs 或 eventfd 获取事件，绑定到 X100，提高优先级。
- 循环：取一批事件 → 策略计算 → 提交 hint。
- 崩溃或退出时自动注销，内核回退默认策略。
- 暴露统计：命中率、预取字节、丢事件、在途数、驱逐数。

### 5.4 策略

| 策略 | 说明 |
|---|---|
| 顺序固定深度 | 基线，验证框架正确性 |
| 层感知 | 按模型层/tensor 顺序预取下一层 |
| 距离自适应 | 预取距离约为单层计算时间乘以磁盘带宽 |
| 驱逐分级 | `HOT/WARM/COLD`，内核按优先级淘汰 |

### 5.5 验收

- 同一二进制、同一模型、同一内存上限下，开/关策略的对比；
- 冷启动加载时间、吞吐、命中率、尾延迟；
- 守护进程延迟与丢事件率在可接受范围；
- 明确报告“带宽受限时收益下降”的负结果。

## 6. 第 3 部分：内核异步运行时与 future 建模

### 6.1 目标

把文件数据路径改造成 future 驱动：调用线程在 I/O 期间被挂起而不是自旋，
多个请求可以并发推进。

### 6.2 四个原语

```rust
EventSource        // 中断 → 可等待事件；IRQ 只 signal
DmaBuf / DmaAddr   // CPU/设备所有权、CMO、生命周期
CompletionQueue    // submit + drain，token 配对
AsyncBlock         // submit_read -> Future<Completion>，对象安全
```

### 6.3 执行器

- 每 hart 一个 executor，队列有界；
- poll 点：`cpu_loop` 空闲分支、系统调用返回前（带预算）；
- 中断只 `signal`；pump 在任务上下文 drain 并 resolve；
- 用 `alloc::task::Wake` 实现唤醒，避免 `unsafe`；
- 任务对象放在执行器 slab，不放域堆；
- 内核态无抢占，future 必须合作式让出。

### 6.4 数据路径

```text
sys_read / page fault       同步外壳，挂起任务
  └─ VFS read (async)       窄异步接口，不改造整个 VfsDomain
       └─ page_cache.get_or_load()   状态机 + waiter
            └─ blk.submit_read()     future
                 └─ driver           IRQ → pump → resolve
```

- `cache_blk`：先放锁再提交，完成后重新加锁填页；
- 同一页的并发等待者用 future 去重；
- readahead 与预取作为后台任务；
- 写回：脏页队列与异步 flush，`fsync` 等待完成。

### 6.5 约束

| 问题 | 处理 |
|---|---|
| `Arc<dyn Trait>` 不能用 RPITIT | 返回具体 future 类型或 boxed future |
| 锁与 RCU 不能跨 await | 重新划锁边界，提交前释放 |
| 域热替换 | 增加 async in-flight 屏障，换域前 drain 或 cancel |
| panic 隔离 | executor poll 外层 `catch_unwind` |
| 每域堆 | 异步任务归执行器 slab，不归域堆 |
| 取消与 DMA | future drop 只 detach，缓冲区等完成再归还 |
| 中断上下文分配 | 预分配事件节点，中断只置位 |

### 6.6 验收

- 队列深度大于 1，磁盘忙时 CPU 仍能推进其他请求；
- 缺页与读的尾延迟下降；
- 预取并发度提升；
- 压力测试下不崩溃、不泄漏，可回退到同步路径。

## 7. 依赖与里程碑

```text
第 1 部分地基（mmap + 页缓存 + madvise）
        │
        ├──► 第 2 部分（策略框架 + LLM 策略 + 评估）
        │
        └──► 第 3 部分（异步块层 → 页缓存 future → writeback）
                     │
                     └──► 第 2 部分切换到异步填充，提升并发
```

| 阶段 | 内容 | 产出 |
|---|---|---|
| M0（1–2 周） | 冒烟测试、strace、mmap 与页缓存骨架 | syscall 清单、可运行的 C++ hello |
| M1（3–4 周） | 文件 mmap、页缓存、`madvise`、运行时移植 | 基线数据与正确性 |
| M2（2–3 周） | 事件环、计划缓存、守护进程、顺序策略 | 框架可演示 |
| M3（2–3 周） | 层感知策略与内存上限实验 | 比赛核心数据 |
| M4（3–4 周） | 异步块层、页缓存 future、异步写回 | 毕设核心 |
| M5（1–2 周） | 集成、压力、文档 | 报告与论文素材 |

时间不足时保 M0–M3，M4 降级为“内部异步块层”，不做全内核 future 化。

## 8. 验收指标

| 类别 | 指标 |
|---|---|
| 加载 | 冷/热 cache 模型加载时间、缺页次数、page cache 命中率 |
| 推理 | prompt 与 generation 吞吐、内存上限下的完成时间 |
| I/O | 顺序/随机 IOPS、平均队列深度、平均与尾延迟 |
| 预取 | 预取命中率、预取字节、丢事件、在途请求数 |
| 异步 | 用户态阻塞时间、内核态 CPU 占用、队列深度 |

## 9. 风险

| 风险 | 对策 |
|---|---|
| C++ 运行时移植失控 | 静态 musl、关闭动态后端、先 `llama2.c` |
| mmap 与页缓存工作量被低估 | 只做只读 `MAP_PRIVATE`，写与 COW 明确不支持 |
| 预取收益被带宽掩盖 | 设计延迟受限负载，同时报告负结果 |
| 异步化破坏稳定性 | feature gate、保留同步回退、先块层后全链路 |
| 内存上限不便设置 | `mem=` 启动参数或模型大于可用内存，Linux 同限制 |
| 缺少观测 | 先加计数器：缺页、命中、在途、丢事件、IOPS、尾延迟 |
| 元数据路径拖范围 | 明确写入“范围与限制” |

## 10. 暂不做

- 新异步 I/O 系统调用 ABI：需要修改运行时才能受益，性价比低。
- 可写 mmap 与 COW：写回、`msync`、文件增长与崩溃一致性成本高。
- 元数据路径异步化：与 LLM 负载关系弱。
- NVMe 与 TCM：已有单独规划，不并入本条线。
- A100/IME 推理后端：与页面预取正交，作为可选加分项。
