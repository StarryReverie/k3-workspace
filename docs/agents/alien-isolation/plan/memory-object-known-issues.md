# 内存对象与页面管理已知问题

日期：2026-12-11
状态：跟踪中；阶段 0、1 暂不修复的问题
范围：`memory-object-implementation-order.md` 各阶段实现中尚未解决、但后续可以
修复的缺陷、统计口径和验证缺口。设计上的待定决策不在这里重复，见
`design2.md` 第 12 节和实施顺序文档第 4 节
相关文档：[`memory-object-implementation-order.md`](memory-object-implementation-order.md)、
[`../testing/stage0-baseline.md`](../testing/stage0-baseline.md)、
[`../testing/stage1-rmap.md`](../testing/stage1-rmap.md)、
[`pagecache-known-issues.md`](pagecache-known-issues.md)

## 使用方式

- 只记录“现在不做、以后可能要修”的问题；已修复的问题从表中删除，提交号和
  验证记录写回对应阶段文档。
- 每条包含阶段、现象、影响、当前处理和复查条件。复查条件尽量绑定到具体
  阶段或测试，避免只写“以后看看”。
- 同一问题在阶段文档里只写一句，并链接到本文的编号，不重复展开。

## 观测与统计

| 编号 | 阶段 | 问题 | 影响 | 当前处理 | 复查条件 |
|---|---|---|---|---|---|
| OBS-1 | 0 | `MemTotal` 是帧分配器管理的页，不含内核镜像和内核堆；bitmap 分配器自用页没有计入 `MemUsed` | `/proc/meminfo` 与 Linux 语义不同，`MemFree` 略高于实际可分配量 | 文档标注为“分配器口径” | virtmem 配额和 TCB 硬上限落地时，改为分配器实际可用页或拆出 `MemManaged` |
| OBS-2 | 0 | 按域页数包含域堆、页缓存和其他 `sys_alloc_pages` 分配，没有按用途拆分 | 域堆翻倍扩容会让数字偏大，不能直接当作页缓存占用 | 只用于趋势和域间对比 | virtmem 配额、文件页/swap 页分类统计落地时拆分 |
| OBS-3 | 0 | `/proc/meminfo` 从 Linux 风格字段缩成 `MemTotal/MemFree/MemUsed/PageSize` 四项 | 依赖 `MemAvailable`、`Cached` 等字段的工具读不到 | 旧值原本是静态假数据，先保留真实四项 | 有工具或测试需要这些字段时，按真实来源补 |
| OBS-4 | 0 | `/proc/pagecache` 从 12 行扩到 16 行 | 按固定行数解析的脚本会错位 | 现有测试只按关键字匹配 | 下次改格式时增加行数或改成 `key value` 可扩展格式 |
| OBS-5 | 0 | `FRAME_IN_USE` 只覆盖 `alloc_frames`/`free_frames` 和 `alloc_frame_trackers`/`FrameTracker::drop` 四条路径 | 新增帧分配入口若忘记计数，`/proc/meminfo` 会偏低 | 代码注释标注两条路径 | 新增分配器、页表池或 DMA 池时检查 |
| OBS-6 | 0 | 热替换后新域 ID 的按域页数从零开始，旧域页在 `free_domain_resource` 里释放 | 替换后统计会短暂跳变，旧页是否全部释放未验证 | 未处理 | 阶段 3/4 的 VFS/virtmem 热替换测试 |

## rmap

| 编号 | 阶段 | 问题 | 影响 | 当前处理 | 复查条件 |
|---|---|---|---|---|---|| RMAP-1 | 1 | `madvise(DONTNEED)` 释放 `mmap` 锁后才撤销 PTE；同一范围被并发 `munmap` 后重新 `mmap` 时没有重新校验 region | 极端并发下 rmap 可能删掉新映射的条目 | 缺页路径已重新校验，`madvise` 未做 | 阶段 2 的 revoke 并发测试，或复用缺页的 region 校验 |
| RMAP-2 | 1 | 非 `CLONE_VM` 的子进程复制普通帧，不是 `CachedPageRef`；rmap 登记子进程 PTE，但 VFS `map_refs` 不计子进程 | revoke 会撤销子进程 PTE，VFS 引用计数低于实际映射数；是否保留子进程私有副本需要决策 | rmap 照常复制，等 revoke 实现再定 | 阶段 3 VFS revoke；决定是否改为复制 `CachedPageRef` 或不复制子进程 rmap |
| RMAP-3 | 1 | `execve` 清理没有独立测试场景 | 旧地址空间 rmap 是否清空只由 shell 的 exec 路径间接覆盖 | 依赖 `AddressSpace::Drop` | 阶段 3 前补一个“映射后 exec”场景 |
| RMAP-4 | 1 | `AddressSpace::Drop` 先清 rmap，`VmSpace` 随后才释放 `CachedPageRef` | 进程退出与 VFS revoke 并发时存在 rmap 已空、`map_refs` 仍大于零的窗口 | 阶段 1 不处理 | 阶段 2 revoke 协议和退出并发测试 |
| RMAP-5 | 1 | `mremap` 未实现 | VA 移动后 rmap 不会更新；实现 `mremap` 时必须同时迁移条目 | 无 | 实现 `mremap` 时 |
| RMAP-6 | 1 | `remove_space` 线性扫描全部 VA 条目 | 大进程退出时是 O(n)，当前规模可接受 | 无 | 映射数量上千或退出延迟明显时改为按空间索引 |
| RMAP-7 | 1 | 锁序约定：缺页和 fork 走 `mmap → address_space → rmap`；revoke 不能持有 rmap 再取 address_space | 阶段 2 若违反会死锁 | 阶段 1 没有反向路径 | 阶段 2 `revoke_pages` 设计评审和并发测试 |
| RMAP-8 | 1 | 缺页 `VmSpace::map` 失败时，`CachedPageRef` 可能在地址空间锁内析构并调用 VFS `put_page` | 极低概率的 ENOMEM 路径会在锁内跨域调用 | 保持现有错误处理 | 阶段 2/3 调整映射失败处理时一并修 |
| RMAP-9 | 1 | rmap 只有 `ObjectKey::File(PageKey)` | swap 页没有 rmap 条目 | 预留枚举 | 阶段 5 virtmem 落地时加 `Swap` 变体并接入 |
| RMAP-10 | 0、1 | 只在 QEMU 验证，K3 未跑 | 板端 SMP、TLB 和存储时序可能暴露新问题 | QEMU 1/2/8 核通过 | 阶段 2 完成后上板回归 |

## revoke

| 编号 | 阶段 | 问题 | 影响 | 当前处理 | 复查条件 |
|---|---|---|---|---|---|
| REVOKE-1 | 2 | 没有端到端触发 `revoke_pages` 的路径 | 接口只通过构建和原有回归验证，撤销逻辑未实际跑过 | 等 VFS 在退休映射页时调用 | 阶段 3 接入 `invalidate` 并补测试 |
| REVOKE-2 | 2 | `VmSpace::unmap` 在地址空间锁内析构 `CachedPageRef`，随后跨域调用 VFS `put_page` | 违反“不持锁跨域”；如果 VFS 仍持有页缓存锁会死锁 | 依赖调用方先释放 VFS 锁 | 阶段 3 检查 VFS revoke 调用点，必要时改成延迟 `put_page` |
| REVOKE-3 | 2 | 远程 TLB 刷新是 SBI 整 TLB 广播 | 每次撤销都刷新所有 hart，粒度粗 | 先保证正确性 | 撤销频繁或性能敏感时改为按地址范围 |
| REVOKE-4 | 2 | 版本或物理地址不匹配的映射被跳过，rmap 条目留在表里 | 条目要等下一次缺页覆盖或地址空间销毁才清理 | 不主动删除 | 阶段 3 观察 rmap 条目是否长期偏高 |
| REVOKE-5 | 2 | `execve`、热替换和 SMP revoke 没有直接场景 | 弱引用表的注销/重新登记只靠代码审查 | 无 | 阶段 3 和板端回归 |
| REVOKE-6 | 2 | fork 子空间的 rmap 复制改为查询子页表取物理地址，但没有单独的撤销测试 | 私有帧与对象页的 paddr/generation 匹配没有实际验证 | 代码已按子页表查询 | 阶段 3 的 fork + 文件失效场景 |

## 不在本文记录的内容

- 异步完成队列、跨域 future、swap 异步回写：见实施顺序文档“暂不做”。
- swap 后端选择、PTE swap entry、配额执行点、策略事件聚合：见
  `design2.md` 第 12 节和实施顺序文档第 4 节。
- 页缓存已有的 C1–C6 和后续修复：见
  [`pagecache-known-issues.md`](pagecache-known-issues.md)。
