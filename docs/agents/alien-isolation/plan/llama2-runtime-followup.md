# llama2.c 迁移第一阶段的后续目标

日期：2026-12-07
状态：第一阶段地基已完成，后续目标待做
范围：只覆盖 `llm-prefetch.md` 第 1 部分（syscall 与运行时）。页缓存预取
策略属于第 2 部分，异步数据路径属于第 3 部分，本文不展开

相关文档：[`llm-prefetch.md`](llm-prefetch.md)、
[`vfs-page-cache.md`](vfs-page-cache.md)、
[`pagecache-known-issues.md`](pagecache-known-issues.md)、
[`../testing/llama2-c.md`](../testing/llama2-c.md)

## 1. 定位

`llama2.c` 是验证载体，不是最终运行时。第一阶段的目标是证明：

1. AlienOS 能加载并运行真实 LLM 运行时；
2. 权重通过文件 mmap 按需取页，而不是一次性读入内存；
3. `read()`、mmap 和预取共用同一份 VFS 页缓存；
4. 后续的用户态预取策略和异步数据路径有稳定的地基。

第一阶段的完成标准不是“llama2.c 能跑”，而是能给出冷/热 cache 加载时间、
缺页次数、内存上限下的吞吐，以及与 Linux 基线的对比数据。

## 2. 当前状态

截至合并提交 `88646f2`，已完成：

- 静态 musl C 程序加载、TLS、堆、`clock_gettime`、`futex` 等基础能力；
- 只读 `MAP_PRIVATE` 文件 mmap，缺页时从 VFS 页缓存取页；
- VFS 4 KiB 页缓存，`read()` 与 mmap 共用；
- 块层一次读取整页，`cache_blk` 降级为元数据和块缓存；
- `/proc/pagecache` 统计：命中、未命中、淘汰、失效、常驻页、预取计数；
- 文件映射 `MADV_DONTNEED` 和同步 `MADV_WILLNEED`；
- 页缓存 generation、退役页、PA/VA 分离、VFS 域替换屏障；
- 等待队列丢失唤醒、`unlink`/覆盖 `rename` 失效、`O_APPEND` 原子追加、
  越界缺页终止任务、部分读短读、任务退出释放偏移门等正确性修复；
- QEMU 13 个场景通过，`/tests/hello` 与 llama2.c 260K 生成正常。

尚未完成：

- `MADV_WILLNEED` 仍同步执行；
- 没有 `fadvise64`；
- 没有反向映射，`truncate` 变短后旧 PTE 不会撤销；
- 没有真正的 `SIGBUS`，越界缺页以退出码 139 终止任务；
- 只在 QEMU 2 核验证，尚未上 K3 板；
- 只跑过 TinyStories 260K，没有 stories15M；
- 没有多线程压力测试；
- 尚未移植 llama.cpp/ggml。

## 3. 后续目标

### 3.1 `MADV_WILLNEED` 后台化

现状：

- 调用线程同步逐页填充；
- 单次最多 1024 页，会阻塞调用者；
- 预取计数有，但在途请求数和队列深度不可见。

目标：

- 提交到后台工作队列，调用线程只负责入队；
- 队列有界，满时按策略丢弃或合并，不无限占用内存；
- 与缺页路径共用 `Loading` 去重，避免同一页重复读盘；
- 增加在途页数、队列深度、丢弃次数统计；
- 保留同步回退开关，便于定位问题。

验收：

- `WILLNEED` 在 I/O 完成前返回；
- 后续访问的命中率提高；
- 高并发 `WILLNEED` 下内存和在途请求有界；
- 关闭后台预取后行为与当前一致。

### 3.2 `fadvise64`

现状：

- 只有 `madvise`，只对已映射区域生效；
- 直接 `read()` 的文件没有统一的预取入口。

目标：

- 实现 `fadvise64(fd, offset, len, advice)`；
- 支持 `POSIX_FADV_WILLNEED`、`DONTNEED`、`NORMAL`、`SEQUENTIAL`、
  `RANDOM`；
- 复用 VFS `prefetch`/`invalidate`，按文件 inode 计算 `PageKey`；
- 不要求修改运行时，标准库和 llama.cpp 都能直接受益。

验收：

- C 回归程序覆盖 `WILLNEED`、`DONTNEED` 和非法 advice；
- 未映射文件的 `fadvise(WILLNEED)` 能提高后续 `read()` 命中率；
- 不影响现有 `madvise` 语义。

### 3.3 反向映射、`truncate` 撤销 PTE 与 `SIGBUS`

现状：

- 页缓存没有反向映射；
- `truncate` 只退役缓存页，已经建立的映射仍可访问旧页；
- 整页越过 EOF 的缺页返回 `EFAULT`，trap 以退出码 139 终止任务。

目标：

- 建立“文件页 → 映射该页的 VMA/PTE”的反向索引，或按 inode 维护 VMA 列表；
- `truncate` 变短时撤销超出新 EOF 的 PTE，并释放对应映射引用；
- 实现真正的 `SIGBUS` 投递，越界缺页不再依赖终止任务；
- 保持 `MAP_PRIVATE` 只读语义，不引入 COW 和写回。

验收：

- `truncate` 变短后访问旧页触发 `SIGBUS`；
- `mmap-oob` 场景观察到信号而不是退出码 139；
- 撤销 PTE 后页缓存引用计数正确，无 UAF、无泄漏；
- 并发 `truncate` 与缺页不破坏页缓存状态机。

### 3.4 K3 板端与更大模型

现状：

- 只在 QEMU 2 核验证；
- K3 板端已有 Alpine、16 hart、SD 存储，但没有跑这套 LLM 路径；
- 只有 260K 模型。

目标：

- 在 K3 上运行同一静态二进制；
- 先跑 hello、madvise、prefetch、pagecache 回归；
- 再跑 llama2.c 260K，最后跑 stories15M；
- 记录冷/热 cache 加载时间、缺页次数、页缓存命中率、生成吞吐和内存占用；
- 与 Linux 同模型、同内存上限的基线对比。

验收：

- 板端输出与 QEMU/Linux 基线一致；
- 形成第一张“AlienOS stock 对 Linux stock”对比表；
- 明确说明 QEMU 的 `tok/s` 不能作为性能结论。

### 3.5 并发与压力测试

目标：

- 覆盖等待队列、`OffsetGate`、退役页和 `invalidated` 路径；
- 场景包括：
  - 多线程共享同一 fd 并发 `read`/`write`；
  - `WILLNEED` 与 `DONTNEED` 并发；
  - `read`/mmap 与 `write`/`truncate` 并发；
  - `unlink`/`rename` 与打开、缺页并发；
  - 进程退出时仍有在途页加载。

验收：

- 长时间压力下无死锁、无丢唤醒、无引用计数泄漏；
- 页缓存统计与预期一致；
- 失败时能通过日志定位到具体状态机分支。

### 3.6 llama.cpp / ggml 移植

目标：

- 在第一阶段地基稳定后，移植 llama.cpp/ggml；
- 静态编译，关闭 `GGML_BACKEND_DL` 和 `LLAMA_CURL`；
- 先用小模型验证 mmap、futex、线程和时钟，再放大模型；
- llama2.c 保留为最小回归工具，不作为最终运行时。

验收：

- llama.cpp 能通过 mmap 加载 GGUF 并完成生成；
- 记录所需 syscall 清单和缺口；
- 输出与 Linux 基线一致；
- 不要求修改 llama.cpp 源码即可从页缓存和预取中受益。

### 3.7 观测与基线数据

目标：

- 补齐第一阶段需要的计数器：
  - 缺页次数、页缓存命中/未命中；
  - 预取页数、在途页数、丢弃次数；
  - 淘汰、失效、退役页数量；
  - 文件级或进程级统计（当前只有全局快照）。
- 固定一套可重复的测量脚本和模型、内存上限。

验收：

- 冷/热 cache、开/关预取的对比可重复；
- 统计数据能解释性能变化，而不是只有吞吐数字。

## 4. 顺序与依赖

建议顺序：

```text
3.3 反向映射/SIGBUS ──► 3.5 压力测试
        │
3.1 后台 WILLNEED ──► 3.2 fadvise ──► 3.4 板端与 stories15M
        │
        └──► 3.7 观测与基线 ──► 3.6 llama.cpp/ggml
```

理由：

- 反向映射和 `SIGBUS` 是页缓存正确性的欠账，越晚做越难补；
- 后台 `WILLNEED` 和 `fadvise` 是第 2 部分预取策略的直接入口；
- 板端基线必须在性能结论之前拿到；
- llama.cpp 移植依赖 syscall 和运行时稳定，不宜过早开始。

如果比赛时间优先，可以先做 3.1、3.2、3.4 和 3.7，把 3.3 与 3.6 放到
比赛后；如果毕设时间优先，则先做 3.3，再进入第 3 部分异步数据路径。

## 5. 验收标准

| 类别 | 标准 |
|---|---|
| 功能 | 真实 LLM 通过文件 mmap 加载权重并生成正确文本 |
| 正确性 | `truncate`/越界/并发路径无语义错误，压力测试通过 |
| 内存 | 常驻内存不随模型大小线性增长，页缓存预算可控 |
| 性能 | 有冷/热 cache 加载时间、吞吐、缺页次数和命中率 |
| 对比 | 与 Linux 同模型、同内存上限的基线数据 |
| 观测 | 关键计数器可由 `/proc` 或统计接口读取 |

## 6. 与第 2、3 部分的关系

- 第 2 部分需要稳定的 mmap、页缓存、`WILLNEED`/`fadvise` 和统计；
  第一阶段不实现用户态策略守护进程，只提供内核入口。
- 第 3 部分需要块层异步化；第一阶段保持同步数据路径，不提前引入
  future，避免正确性和性能问题混在一起。
- 反向映射和 `SIGBUS` 同时服务第 2 部分的缓存淘汰与第 3 部分的在途取消，
  应作为第一阶段收尾，而不是推迟到异步化之后。

## 7. 明确不做

- 可写 mmap、COW、脏页写回与 `msync`；
- 元数据路径异步化；
- 新的异步 I/O syscall ABI；
- NVMe、TCM；
- A100/IME 推理后端；
- 用户态预取策略守护进程（第 2 部分）；
- 块层 future 化与异步 writeback（第 3 部分）。

## 8. 风险

| 风险 | 对策 |
|---|---|
| 反向映射改动面大 | 先按 inode 维护 VMA 列表，够用后再考虑全局 rmap |
| `SIGBUS` 涉及信号路径 | 先实现最小投递，保留退出码回退 |
| 板端性能与 QEMU 差异大 | 板端重新测所有指标，不沿用 QEMU 数据 |
| 大模型触发内存上限 | 先定预算和淘汰策略，再做 stories15M |
| llama.cpp 移植失控 | 静态编译、关闭动态后端、先 llama2.c 回归 |
| 预取后台化引入并发问题 | 有界队列、与 `Loading` 去重、保留同步回退 |
| 统计粒度不足 | 先补全局计数，再按文件/进程拆分 |
