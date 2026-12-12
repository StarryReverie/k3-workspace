# 内存对象与页面管理已知问题

日期：2026-12-12
状态：跟踪中；阶段 0–7 暂不修复的问题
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
|---|---|---|---|---|---|
| RMAP-1 | 1 | `madvise(DONTNEED)` 释放 `mmap` 锁后才撤销 PTE；同一范围被并发 `munmap` 后重新 `mmap` 时没有重新校验 region | 极端并发下 rmap 可能删掉新映射的条目 | 缺页路径已重新校验，`madvise` 未做 | 复用缺页的 region 校验，或补 madvise 并发场景 |
| RMAP-4 | 1 | `AddressSpace::Drop` 先清 rmap，`VmSpace` 随后才释放 `CachedPageRef` | 进程退出与 VFS revoke 并发时存在 rmap 已空、`map_refs` 仍大于零的窗口 | revoke 跳过已注销空间，引用由退出路径的 `put_page` 递减；阶段 3 未观察到泄漏 | 进程退出与写并发测试 |
| RMAP-5 | 1 | `mremap` 未实现 | VA 移动后 rmap 不会更新；实现 `mremap` 时必须同时迁移条目 | 无 | 实现 `mremap` 时 |
| RMAP-6 | 1 | `remove_space` 线性扫描全部 VA 条目 | 大进程退出时是 O(n)，当前规模可接受 | 无 | 映射数量上千或退出延迟明显时改为按空间索引 |
| RMAP-7 | 3 | 锁序约定：缺页和 fork 走 `mmap → address_space → rmap`；revoke 走 `rmap → address_space`，且 unmap 产生的 `put_page` 进入延迟队列 | 违反会死锁或持锁跨域 | 阶段 3 用全局延迟队列实现 | 新增 revoke 调用方或修改 `MappedPageRef::drop` 时 |
| RMAP-10 | 0–5 | 只在 QEMU 验证，K3 未跑 | 板端 SMP、TLB 和存储时序可能暴露新问题 | QEMU 1/2/4/8 核通过 | 阶段 5 完成后上板回归 |
| RMAP-11 | 3 | fork 懒共享按父进程 rmap 的 VA 撤销子进程复制页；rmap 条目丢失的文件页会保留私有快照 | 这类页写后不再与页缓存一致 | 依赖 rmap 完整性；`REVOKE-4` 的残留条目会放大该问题 | rmap 条目数与缺页次数长期不一致时 |

## revoke

| 编号 | 阶段 | 问题 | 影响 | 当前处理 | 复查条件 |
|---|---|---|---|---|---|
| REVOKE-3 | 2、3 | 远程 TLB 刷新是 SBI 整 TLB 广播，且失效路径对每个映射页单独调用一次 `revoke_pages`；SBI 调用返回不等于所有 hart 已完成刷新 | 每次撤销都刷新所有 hart；大范围 truncate 会放大成多次广播；理论上存在远端仍在用旧 PTE 时帧被释放的窗口 | 延迟 `put_page` 已把释放移到广播之后，但没有等待远端确认 | 上板前补 TLB shootdown 完成屏障；撤销频繁时改为按地址范围批量刷新 |
| REVOKE-4 | 2、3 | 版本或物理地址不匹配的映射被跳过，rmap 条目留在表里 | 条目要等下一次缺页覆盖或地址空间销毁才清理；`get_or_load` 多次 yield 重试仍清不掉时返回 `EBUSY`，缺页任务被终止 | 不主动删除；有界重试避免悬空 PTE | rmap 条目长期偏高或出现 `EBUSY` 日志时 |
| REVOKE-5 | 2、3 | 热替换和 SMP revoke 压力没有直接场景 | 弱引用表在替换窗口内的行为只靠代码审查；`execve` 已由 `exec-rmap` 覆盖 | 无 | 板端回归或热替换测试 |
| REVOKE-7 | 3 | `MADV_DONTNEED` 复用带 revoke 的 `invalidate`，没有“只作用于调用者”的策略位 | 其他进程映射同一页时会被一并撤销；内容未变，只多一次缺页 | 接受，保持 retired 不长期存在 | 需要严格 Linux 语义时增加只失效未映射页的模式 |
| REVOKE-8 | 3 | revoke 在写者/读者调用栈内同步完成 | `write`、`ftruncate` 的延迟包含跨域调用和 TLB shootdown；缺页遇到 retired 页也会同步撤销 | 同步实现，先保证正确性 | 写延迟或并发吞吐成为问题时改异步完成队列 |
| REVOKE-9 | 3 | 没有“缺页与写并发”的压力测试 | 阶段 3 的 generation 校验只在代码路径上覆盖；fork 后跨进程 revoke 有测试，但同页高并发缺页没有 | 依赖单次校验和有界 yield 重试 | 增加多线程 mmap/写压力场景或板端测试 |
| REVOKE-10 | 3 | 缺页在安装 PTE 后多调用一次 `page_generation_is_current` | 每个文件缺页多一次跨域调用 | 只加在 mmap 缺页，`read()` 不加 | 缺页开销明显时合并进 `get_page` 或改成批量校验 |

## virtmem

| 编号 | 阶段 | 问题 | 影响 | 当前处理 | 复查条件 |
|---|---|---|---|---|---|
| VIRTMEM-1 | 4、5 | swap slot/resident 配额已执行；TCB 全局帧硬上限仍只是计数，TCB OOM 仍由分配器 panic 处理 | 内存压力下 swap 层能返回 `ENOMEM`，但全局帧耗尽没有优雅失败 | 阶段 5 先做 swap 自己的预算 | TCB 分配器支持错误返回或全局配额落地时 |
| VIRTMEM-4 | 4 | 没有 `/proc/vmpolicy/stats` | 调试只能读 `/dev/vmpolicy` 文本 | 设备文本同时输出计数 | 需要结构化统计时补 procfs |
| VIRTMEM-5 | 4 | `/dev/vmpolicy` 节点只在 VFS 初始化时发现 `virtmem` 域才创建；缺域时打印提示并跳过 | 域启动顺序变化会导致设备节点消失，测试才会发现 | 内核在 VFS 前注册 virtmem；缺失时打印提示 | 调整域初始化顺序或热替换时 |
| VIRTMEM-6 | 4–7 | `virtmem` 只在 QEMU 2 核验证 | 域热替换、SMP 和 K3 上板未覆盖 | QEMU 24 场景通过 | 板端回归或热替换测试 |
| VIRTMEM-7 | 5 | RAM 后端用物理帧保存 slot，不真正减少内存占用 | 换出后帧只是从 swap 页缓存移到槽帧，测试能验证数据但不能验证真实回收 | 阶段 5 只验证机制 | 阶段 6 接真实 swap 后端时 |
| VIRTMEM-8 | 5 | 私有 fork 遇到 `MAP_SWAP` 区域返回 `EINVAL` | 带 swap 区域的进程不能 fork；没有对象复制/COW | 明确拒绝，避免静默共享匿名页 | 需要 fork + swap 时实现对象复制或 COW |
| VIRTMEM-10 | 5 | `CLONE_VM` 下的并发缺页/换出没有压力测试 | 线程共享地址空间时 revoke 与 swap-in 的竞态只靠代码审查 | 单进程和 fork 拒绝场景已覆盖 | 增加 pthread/裸 clone 测试或板端回归 |
| VIRTMEM-11 | 5 | swap-in/out 同步完成，slot 读写在 virtmem 锁内做 4 KiB 拷贝 | 大量换出会阻塞同一对象的其他页操作；没有异步 I/O | 先保证正确性 | 真实后端或异步完成队列 |
| VIRTMEM-12 | 5 | `destroy_swap_object` 遇到在途 swap-out 返回 `EBUSY`；`munmap` 此时把对象留给地址空间析构 | 对象可能延迟到进程退出才释放；没有重试队列 | 保留 id，析构时再删 | 需要及时回收时加重试/引用计数 |
| VIRTMEM-13 | 5 | `MADV_DONTNEED` 不支持 swap 区域 | 匿名 swap 页不能主动丢弃，只能换出或 munmap | 返回 `EINVAL` | 需要丢弃语义时实现 |
| VIRTMEM-14 | 5、6 | RAM 后端容量固定 256 slot、resident 上限 4096 | 测试参数固化；大应用会过早 `ENOMEM` | 测试从 `/dev/vmpolicy` 读取容量自适应；容量在 swap 域 | 真实后端按配置确定 |
| VIRTMEM-15 | 6 | 没有自动化的 swap 域崩溃/热替换测试 | `prepare_replace` 的 `EBUSY` 分支和替换成功路径只经过代码审查 | 有 slot 数据时明确拒绝替换；virtmem 缓存 proxy | 增加 dtest/双 swap 域场景 |
| VIRTMEM-16 | 6 | slot 数据经 `DVec` 跨域传递，多一次 4 KiB 拷贝 | 换出/换入吞吐受拷贝影响 | RAM 后端先保证接口干净 | 真实后端或共享页接口 |
| VIRTMEM-17 | 6 | 热替换没有迁移 `slot_map`，有数据时直接 `EBUSY` | 不能在线替换有数据的 swap 后端；只能等换入或进程退出 | 明确拒绝，避免丢 slot 数据 | 需要在线替换时实现 slot_map 转移 |
| VIRTMEM-18 | 7 | 策略作用域只到执行器自己的 pid/地址空间；归属检查用 pid，不是域 capability | 其他进程/线程组不能接受计划；没有真正的设备权限隔离 | 第一个 SETUP 的 pid 独占执行器，区域按 owner_pid 过滤 | 需要跨进程策略或域 capability 时 |
| VIRTMEM-19 | 7 | 事件读取在 SETUP 后切换为二进制并忽略文件 offset；poll 非阻塞 | 执行器需要轮询；与文本读取共用同一设备实例；没有共享环或阻塞等待 | 每次 read 消费事件，队列满丢最旧并计数 | 引入异步事件队列或 poll 唤醒时 |
| VIRTMEM-20 | 7 | 文件计划按文件身份保存，同一文件多个 region 共享一个深度；取消只在 owner region 匹配时清除 | 多个映射同一文件时计划会互相覆盖 | 单 region 语义先保证正确性 | 需要按范围/region 独立计划时 |
| VIRTMEM-21 | 7 | 默认文件预取仍关闭，只有显式 Sequential 计划才预取 | 没有执行器时顺序读仍逐页缺页 | 保持阶段 3 行为，便于对比 | 需要内核默认预取时给 task 一个默认深度 |
| VIRTMEM-22 | 7 | 压力回收只响应 swap resident 上限；slot 满仍 `ENOMEM`，不响应 TCB 全局帧压力 | 其他池耗尽时可能 OOM；slot 配额仍是硬边界 | 复用 `swap_out`，有数据时按计划保护 | 全局配额或真实 swap 后端落地时 |
| VIRTMEM-23 | 7 | VFS 没有原生事件推送；预取事件由 task 在调用 VFS 后补发 | 执行器看不到 VFS 内部的 invalidate/eviction 事件 | 文件计划存 VFS，统计走 `/proc/pagecache` | 需要完整 VFS 事件源时 |
| VIRTMEM-24 | 7 | `CANCEL` 只实现 `KEEP_PAGES`；`DRAIN`、`DROP_CLEAN`、`DROP_ALL_CLEAN` 未实现 | 不能按模式释放干净页或停止新计划 | 返回 `ENOSYS`，避免静默丢页 | 反向回收和 drain 语义完整后 |
| VIRTMEM-25 | 7 | 私有 fork 重新分配 region id，但父计划不迁移；执行器崩溃后只能靠 TTL/租约过期 | 子进程需要重新提计划；过期窗口内旧计划仍生效 | 计划接收时夹到租约结束 | 需要计划继承或更快失效时 |
| VIRTMEM-26 | 7 | `sampling_ms` 只校验不生效，task 固定 100 ms 合并缺页事件 | 执行器不能调整事件频率 | 固定值先保证队列不被打爆 | 下发 sampling 到 task 本地计划时 |
| VIRTMEM-27 | 7 | 快照里 File/Anon region 的 resident/swapped 恒为 0 | 执行器只能从 Swap region 读驻留统计，文件页统计要读 `/proc/pagecache` | 先只统计 swap object 页 | VFS 提供按 inode 页统计时 |
| VIRTMEM-28 | 7 | `virtmem` 仍是一个全局 `STATE` 锁；policy/objects/reclaim 只是代码拆分 | 同一对象的换出与策略查询串行；跨对象并发受限 | 文件拆分降低维护成本，未改锁粒度 | 真实后端或高并发场景 |

## 不在本文记录的内容

- 异步完成队列、跨域 future、swap 异步回写：见实施顺序文档“暂不做”。
- swap 后端选择、PTE swap entry、配额执行点、策略事件聚合：见
  `design2.md` 第 12 节和实施顺序文档第 4 节。
- 页缓存已有的 C1–C6 和后续修复：见
  [`pagecache-known-issues.md`](pagecache-known-issues.md)。
