# 实际策略执行器计划（阶段 9C）

日期：2026-12-12
状态：规划
范围：在现有 `/dev/vmpolicy` ABI v2 上实现真实的用户态策略执行器，
先覆盖执行器自己的进程/地址空间
相关文档：[`memory-object-implementation-order.md`](memory-object-implementation-order.md)、
[`memory-object-known-issues.md`](memory-object-known-issues.md)、
[`../testing/stage7-policy.md`](../testing/stage7-policy.md)、
[`../../../../design2.md`](../../../../design2.md)

## 1. 定位

阶段 7 交付的是**策略控制面**：注册、事件、计划、快照、租约和取消。
`policy-prefetch`、`policy-swap` 只验证“提交的计划能产生效果”，不是
“根据事件做决策”的执行器。

实际执行器是把设计中的“用户态路由和决策”真正落地的一层：

```text
事件 → 区域状态 → 策略选择 → 提交/取消计划 → 观察效果 → 调整
```

没有这一层，`/dev/vmpolicy` 只是一个可用的 ABI，不是完整设计。因此阶段 9C
是独立交付物，不能由阶段 7 的测试代替。

## 2. 目标

- 一个随应用启动、长期运行的 in-process agent。
- 消费 `FAULT`、`PREFETCH`、`SWAP_IN/OUT`、`PRESSURE`、区域生命周期事件。
- 自动识别顺序/随机访问，动态提交、取消、切换计划。
- 在合成负载和 llama2 上产生可测收益，而不是只验证接口。
- 执行器退出或崩溃后，计划在租约内失效，系统回到默认行为。
- 不改变内核默认策略：默认文件预取仍关闭，只有显式计划才预取。

## 3. 作用域决策

第一版只做 **in-process agent**：

- 当前 `/dev/vmpolicy` 只允许策略作用于执行器自己的 pid/地址空间；
- agent 作为线程/库随目标应用启动，天然满足这个约束；
- 不需要新的 ABI、capability 或跨地址空间事件。

系统级 daemon 单独立项，需要：

- 指定目标 pid/space 的 ABI；
- capability/权限模型；
- 跨地址空间事件与计划归属；
- 生命周期和迁移语义。

阶段 9C 不解决这些，但会把接口留成“以后可以加 target”的形状。

## 4. 架构

```text
应用进程
├── 业务线程（llama2 / 合成负载）
└── vmpolicy agent 线程
    ├── SETUP / KEEPALIVE
    ├── 事件循环（poll/read）
    ├── 区域表（region_id → 访问历史/策略）
    ├── 策略引擎（Sequential / Resident / Default）
    ├── 计划管理（SUBMIT / CANCEL、epoch、TTL）
    └── 决策统计
```

### 4.1 生命周期

1. 应用启动后 agent 打开 `/dev/vmpolicy`，`SETUP` 注册并拿到 `epoch`；
2. 周期性 `KEEPALIVE`，保持租约；
3. 事件循环读取二进制事件；
4. 退出前取消自己的计划；异常退出由租约过期兜底。

### 4.2 区域表

- 初始通过 `SNAPSHOT` 建立，后续由 `REGION_CREATE/DESTROY` 增量维护；
- 每个 region 保存：对象类型、页范围、最近访问页、步长、连续访问长度、
  随机访问计数、当前计划、最近一次决策时间；
- 不保存页内容，只保存决策元数据。

### 4.3 策略引擎

- **Sequential**：连续 N 次访问递增页时启用；提交 `prefetch_depth` 计划；
  随机访问或方向反转达到阈值时取消；
- **Resident**：根据 `SWAP_OUT`、`PRESSURE` 和驻留统计保护热区域；
  冷区域回默认行为；
- **Default**：不提交计划，依靠内核默认路径。

阈值、窗口和预取深度做成可配置常量，便于测试和后续调参。

### 4.4 计划管理

- 提交时带 `epoch`、`ttl_ms`、`prefetch_depth`/`residency`；
- 每次重新提交或取消都推进本地版本，避免旧计划覆盖新决策；
- 只使用 `KEEP_PAGES` 取消模式；`DRAIN`/`DROP_*` 不在本阶段；
- 计划被拒、过期或 epoch 不匹配时回到 `Default` 并记录原因。

### 4.5 决策统计

agent 自己维护，不依赖内核新增计数：

- 决策次数、提交/取消次数、计划被拒次数；
- 顺序/随机模式切换次数；
- 预取命中/未命中估计；
- 执行器退出/租约过期次数。

## 5. 事件与统计输入

现有 ABI 已定义：

```text
REGION_CREATE / REGION_DESTROY
FAULT / PREFETCH
SWAP_IN / SWAP_OUT / SWAP_ERROR
PRESSURE / START
```

阶段 9C 开始前需要确认每个事件都有实际发送点，缺失的补上。优先依赖：

- `FAULT`：访问模式检测；
- `PREFETCH`：判断计划是否产生有效预取；
- `SWAP_OUT/IN`、`PRESSURE`：Resident 决策；
- `REGION_*`：区域表生命周期。

统计来源：

- 首选 `/dev/vmpolicy` 的 `SNAPSHOT`/`STATS`；
- 阶段 9B 完成 `VIRTMEM-27` 后，File/Anon region 也有 resident/swapped；
- 在 9B 之前，允许执行器读 `/proc/pagecache` 做过渡，但验收要求最终只靠
  `/dev/vmpolicy`。

## 6. 工作负载与测试场景

### 6.1 `policy-exec-seq`

- 顺序扫描一个多页文件；
- 执行器检测到顺序模式后提交 Sequential 计划；
- 断言 `prefetch_pages`/`prefetch_loads` 上升，缺页数下降；
- 扫描结束后取消计划。

### 6.2 `policy-exec-mixed`

- 顺序 → 随机 → 再顺序；
- 执行器在随机阶段取消计划，在第二次顺序阶段重新提交；
- 断言随机阶段没有持续大量无效预取（`prefetch_skips` 不异常增长），
  第二次顺序阶段预取恢复。

### 6.3 `policy-exec-llama`

- 用 wrapper 启动 llama2 主函数，agent 线程同进程运行；
- 模型文件通过 `mmap` 加载，agent 对模型 region 做 Sequential 预取；
- 对比无执行器基线：输出一致，稳态 tok/s 不回退，首次前向的缺页/加载时间
  有改善或不退化。

### 6.4 `policy-exec-swap`

- 两个 `MAP_SWAP` 区域，一个热、一个冷；
- 执行器对热区域提交 Resident 计划，冷区域回默认；
- 在 resident 压力下验证热区域保持、冷区域换出，数据正确。

### 6.5 `policy-exec-lease`

- agent 注册并提交计划后直接退出；
- 断言租约过期后 `executor_pid == 0`，计划不再生效；
- 业务继续运行且行为回到默认。

### 6.6 SMP

- `policy-exec-seq`、`policy-exec-llama` 在 2/4/8 核重复；
- 记录决策次数、预取命中、缺页数和吞吐，确认没有明显回退。

## 7. 验收标准

功能：

- 执行器能在顺序/随机切换时正确提交、取消、重新提交计划；
- 计划 epoch/TTL/租约处理正确；
- 执行器退出后计划在租约内失效；
- 不泄漏计划，退出后快照里 plan 位清零。

效果：

- 顺序阶段预取命中或加载命中明显上升；
- 随机阶段无效预取没有明显放大；
- llama2 输出与基线一致，稳态吞吐不回退；
- 缺页数、预取次数、swap 次数可复现。

规模：

- 2/4/8 核通过；
- 长时间运行不出现计划泄漏、事件队列持续溢出或租约意外过期。

## 8. 里程碑

| 里程碑 | 内容 | 验收 |
|---|---|---|
| 9C-1 | agent 骨架、SETUP/KEEPALIVE、事件循环、区域表 | 能稳定读事件并维护 region |
| 9C-2 | Sequential 检测、计划提交/取消 | `policy-exec-seq` 通过 |
| 9C-3 | 混合/随机切换与决策统计 | `policy-exec-mixed` 通过 |
| 9C-4 | Resident 策略 | `policy-exec-swap` 通过 |
| 9C-5 | llama2 集成、租约/SMP、文档 | `policy-exec-llama`、`policy-exec-lease`、2/4/8 核通过 |

## 9. 依赖与前置

- 阶段 7 控制面：已完成。
- 阶段 9B：建议先完成 `VIRTMEM-27` 文件/匿名驻留统计和 VFS 原生事件；
  没有它们，第一版仍可运行，但决策输入不完整。
- 阶段 9：全局配额和优雅 `ENOMEM` 让 Resident 策略在真实压力下有明确边界。
- 不依赖真实块设备 swap 后端；RAM 后端足够验证策略闭环。

## 10. 风险与待定

- **预取可能伤害随机负载**：需要窗口、滞回和取消阈值，不能只看一次访问。
- **事件轮询开销**：当前没有阻塞等待/共享环；agent 需要控制 poll 频率。
- **统计不完整**：9B 前只能用旁路 procfs，验收时要求切回 `/dev/vmpolicy`。
- **作用域限制**：in-process agent 不能服务其他进程；系统级执行器需要单独设计。
- **测量噪声**：llama2 的 tok/s 波动较大，验收应同时看缺页/预取计数和多次运行。
- **策略收益有限**：模型权重首次加载后基本常驻，Sequential 预取主要影响冷启动；
  稳态收益要用合成负载和 KV 类负载补充验证。

## 11. 交付物

- 用户态 agent 库/线程与示例接入；
- `policy-exec-*` 场景和测试脚本；
- `/proc/vmpolicy` 或 agent 自身的决策统计；
- 阶段 9C 测试记录，包含基线对比数据；
- 已知问题更新：系统级执行器、跨进程事件、策略阈值调优等。
