# agent-seq 与 agent-fixed 预取性能测试结果与分析

日期：2026-12-24  
相关文档：[`background-prefetch-progress.md`](background-prefetch-progress.md)、[`design2.md`](../../../../design2.md)、[`vfs-page-cache.md`](vfs-page-cache.md)

## 1. 本地 QEMU 结果

### 1.1 128 页、depth=8、2 hart、3 trials

日志：`/tmp/opencode/test-logs/20261224-154726-proj59-policy-perf.log`（日志中 `mode=fixed` 即 agent-fixed）

| pace_ms | mode | elapsed_ms_med | p50_us | p95_us | p99_us | 预取页数中位数 |
|---:|---|---:|---:|---:|---:|---:|
| 0 | baseline | 56.4 | 335 | 396 | 414 | 0 |
| 0 | agent-idle | 54.3 | 326 | 377 | 385 | 0 |
| 0 | agent-seq | 53.8 | 322 | 354 | 387 | 48 |
| 0 | agent-fixed | 151.9 | 295 | 398 | 428 | 67 |
| 1 | baseline | 163.3 | 176 | 310 | 354 | 0 |
| 1 | agent-idle | 284.0 | 285 | 359 | 389 | 0 |
| 1 | agent-seq | 176.7 | 134 | 201 | 364 | 105 |
| 1 | agent-fixed | 172.2 | 124 | 196 | 244 | 97 |

QEMU 小文件仅作功能/趋势参考：

- pace=1 时 `agent-seq` 预取 105/128 页，高于旧语义的 58 页，升级整段生效；
- pace=0 时 128 页扫描很快，Agent 轮询窗口有限，单轮波动很大（`agent-fixed` 中位数出现 151.9ms 离群值）。

### 1.2 QEMU 大文件 4096 页（16 MiB）

日志：`/tmp/opencode/big-4096.log`，depth=8，pace=0/1，2 trials。

| pace_ms | mode | elapsed_ms_med | p50_us | p95_us | p99_us | 预取页数 |
|---:|---|---:|---:|---:|---:|---:|
| 0 | baseline | 1022.3 | 208 | 264 | 289 | 0 |
| 0 | agent-idle | 1264.2 | 232 | 279 | 322 | 0 |
| 0 | agent-seq | 953.7 | 138 | 197 | 267 | 3666 |
| 0 | agent-fixed | 1061.5 | 95 | 235 | 3480 | 3601 |
| 1 | baseline | 5399.4 | 225 | 275 | 357 | 0 |
| 1 | agent-idle | 5793.2 | 249 | 341 | 408 | 0 |
| 1 | agent-seq | 6410.7 | 108 | 189 | 243 | 4050 |
| 1 | agent-fixed | 5471.3 | 172 | 330 | 395 | 4041 |

### 1.3 QEMU 大文件 8192 页（32 MiB）

日志：`/tmp/opencode/big-8192.log`，depth=8，pace=0/1，1 trial。

| pace_ms | mode | elapsed_ms | p50_us | p95_us | p99_us | 预取页数 |
|---:|---|---:|---:|---:|---:|---:|
| 0 | baseline | 2577.4 | 208 | 600 | 675 | 0 |
| 0 | agent-idle | 2688.4 | 208 | 260 | 310 | 0 |
| 0 | agent-seq | 2325.7 | 125 | 227 | 274 | 7602 |
| 0 | agent-fixed | 6106.7 | 180 | 300 | 7099 | 7858 |
| 1 | baseline | 11022.9 | 214 | 401 | 465 | 0 |
| 1 | agent-idle | 13816.0 | 175 | 761 | 929 | 0 |
| 1 | agent-seq | 10010.0 | 109 | 204 | 241 | 8122 |
| 1 | agent-fixed | 11374.8 | 164 | 323 | 478 | 8150 |

QEMU 观察：

- 8192 页（32 MiB）整段映射与顺序扫描通过，未出现此前 64 MiB 场景的 kernel `AllocError`；
- `agent-seq` 升级后预取覆盖 7602–8122/8192 页；
- pace=0 下 `agent-seq` 比 baseline 快约 10%，p50 从 208us 降到 125us；
- 8192 页单轮下 `agent-fixed` 出现明显离群（elapsed 6106ms、p99 7099us），QEMU TCG 调度噪声较大，不能作为最终存储性能结论。

## 2. K3 SD 卡 8192 页（32 MiB）结果

硬件：BananaPi-1，2 hart，SD 卡 FAT 分区（与板载 UFS Linux 无关）。  
镜像：`build/k3-shell/smp-2`（只读）与 `build/k3-shell-write/smp-2`（写支持，用于创建测试文件）。  
准备：

```text
/tests/policy-runtime perf-prepare /mnt/K3PERF.BIN 8192
C_POLICY_PERF_PREPARE_OK path=/mnt/K3PERF.BIN pages=8192 bytes=33554432
```

准备日志：`/tmp/opencode/k3-sd-prepare2.log`（32 MiB 写入约 93 秒）。  
测试命令：

```text
/tests/policy-runtime perf 8192 0,1 2 baseline,agent-idle,agent-seq,agent-fixed 8 /mnt/K3PERF.BIN reuse
```

测试日志：`/tmp/opencode/k3-perf-8192b.log`。日志中的模式字段显示为 `fixed`，即 `agent-fixed`。测试后按要求暂未清理 `/mnt/K3PERF.BIN`。

### 2.1 汇总（2 trials 中位数）

| pace_ms | mode | elapsed_ms_med | p50_us | p95_us | p99_us | 预取页数 |
|---:|---|---:|---:|---:|---:|---:|
| 0 | baseline | 634.8 | 68 | 76 | 79 | 0 |
| 0 | agent-idle | 645.8 | 68 | 77 | 80 | 0 |
| 0 | agent-seq | **517.8** | 36 | 56 | 58 | 7609 |
| 0 | agent-fixed | 803.7 | **35** | 676 | 1059 | 7615 |
| 1 | baseline | 8959.2 | 68 | 77 | 79 | 0 |
| 1 | agent-idle | 9077.9 | 70 | 79 | 83 | 0 |
| 1 | agent-seq | 8828.8 | 36 | 38 | 49 | 8156 |
| 1 | agent-fixed | 8792.8 | 35 | 42 | 49 | 8151 |

### 2.2 逐 trial 关键数据

`agent-fixed` pace=0：

```text
trial=1 elapsed_ms=803.665 p50_us=35 p95_us=676 p99_us=1059 max_us=1502
        hits=7614 prefetch_pages=7614 agent_faults=700 events=2091
trial=2 elapsed_ms=800.285 p50_us=35 p95_us=674 p99_us=1033 max_us=1209
        hits=7615 prefetch_pages=7615 agent_faults=693 events=2075
```

`agent-seq` pace=0：

```text
trial=2 elapsed_ms=517.827 p50_us=35 p95_us=55 p99_us=58 max_us=129042
        hits=7609 prefetch_pages=7609 agent_faults=215 events=1203
```

`agent-idle` pace=0：

```text
trial=1 elapsed_ms=643.810 p50_us=68 p95_us=77 p99_us=79 max_us=2524
        agent_faults=426 events=447
```

### 2.3 K3 观察

- K3 上 8192 页整段映射和整段预取正常，无 kernel panic / `AllocError`。
- `agent-idle` 相对 baseline 开销很小：pace=0 约 +1.7%，pace=1 约 +1.3%。
- `agent-seq` 升级整段剩余页数后效果明显：
  - p50 从 68us 降到 36us，约降低 47%；
  - p95/p99 从 76/79us 降到 56/58us（pace=0）和 38/49us（pace=1）；
  - pace=0 总耗时 517.8ms，比 baseline 634.8ms 快约 18.4%。
- `agent-fixed` 在 pace=0 下总耗时 803.7ms，反而比 `agent-idle` 645.8ms 慢约 24%，也慢于 baseline。
  - 其 p50 只有 35us，说明大部分页面确实命中了预取；
  - 但 p95/p99 为 676/1059us，严重长尾把总耗时拉高。
- pace=1 下三种预取/空闲 Agent 总耗时都接近 8.8–9.1s，主要由每页 1ms busy-wait 决定；`agent-seq` 与 `agent-fixed` 的 p50/p95/p99 接近且显著低于 baseline。

## 3. 分析结论

### 3.1 为什么 agent-fixed pace=0 比 agent-IDLE 慢

`agent-fixed` 并不是“没有做任何预取的 baseline”，它引入了后台预取 worker 与 fault 路径并发：

1. **depth=8 的预取窗口太短**
   - 初始只预取 8 页，之后根据 fault 滚动追加 8 页窗口；
   - 8192 页需要约 1000 个小窗口；
   - K3 SD 上 8 页提前量只有约 `8 × 35us ≈ 280us`，一旦后台 worker 调度/读卡稍有延迟，fault 就会撞上尚未就绪的页。

2. **fault 撞上正在加载的页会进入 `Loading` 等待**
   - VFS page cache 的 `get_or_load()` 对 `Loading` 页会 `wait_now()` 等待 loader；
   - prefetch worker 与 fault 线程在 2 hart 上竞争调度/SD 访问，等待时间可变成 600us–1ms，远高于直接同步缺页的 68us；
   - 这形成 p95/p99 的 676/1059us 长尾。

3. **更多 fault 和更多事件同步**
   - `agent-fixed` pace=0 的 `agent_faults≈700`、`events≈2090`；
   - `agent-idle` 只有 `agent_faults≈426`、`events≈447`；
   - 滚动小窗口来不及时会产生额外 fault，触发 Agent/策略/task/VFS 等跨域事件和调度开销，进一步加剧抖动。

4. **p50 收益被长尾抵消**
   - 8192 页中位延迟从 68us 降到 35us，理想节省约 270ms；
   - 但约 5% 页面落在 >676us 区间，额外尾延迟超过了中位数收益，最终总耗时反而高于 `agent-idle`。

### 3.2 为什么 agent-seq 快得多

- `agent-seq` 前 3 次 fault 使用 fixed fallback，连续顺序确认后一次提交 `region.pages=8192` 的整段计划；
- VFS 后台 worker 一次持续顺序填充剩余整段，几乎没有滚动的“追赶-等待”：
  - `agent_faults≈200`，`events≈1200`；
  - p95/p99 仅 55–58us；
  - pace=0 总耗时 517.8ms。
- 因此在大文件顺序读取场景下，**“先给小窗口保底，确认顺序后升级为整段剩余页数”**比固定深度 8 明显更合适。

### 3.3 pace=1 为什么差异消失

- 每页 1ms 的空闲时间远大于 8 页预取所需时间（约 280us），`agent-fixed` 的 depth=8 窗口总能提前填满；
- fault 基本不再撞上 `Loading` 长尾，因此两者单页延迟和总耗时接近。

## 4. 后续建议

1. K3 SD 上继续做 `agent-fixed` 深度扫描（例如 depth=32/64/128/整段）确认小窗口长尾的临界深度；当前结果说明 depth=8 在 pace=0 下不适合作为 K3 大文件默认固定深度。
2. 最终性能对比建议使用多轮中位数，并区分：
   - pace=0：真实冷扫描/存储带宽受限，关注总耗时和 p95/p99；
   - pace>0：延迟隐藏场景，关注单页延迟与尾延迟。
3. 清理 K3 SD 上的 `/mnt/K3PERF.BIN` 时，使用 U-Boot `fatrm mmc 0:1 K3PERF.BIN`，并确认 `HELLO.TXT` 仍为 `alien k3 sd mount ok`。
4. QEMU 的 64 MiB/16384 页场景此前仍受 kernel heap `AllocError` 阻塞，本记录只覆盖到 32 MiB（8192 页）。
