# 后台预取、深度放开与映射页回收进展

日期：2026-12-23  
分支：父仓库与 `alien-isolation` 子模块均为 `async-prefetch`  
相关文档：[`design2.md`](../../../../design2.md)、[`virtmem-domain-design.md`](../../../../virtmem-domain-design.md)、[`swap-domain-design.md`](../../../../swap-domain-design.md)、[`llm-prefetch.md`](llm-prefetch.md)、[`vfs-page-cache.md`](vfs-page-cache.md)  
后续 benchmark 结果与分析：[`agent-prefetch-benchmark.md`](agent-prefetch-benchmark.md)（2026-12-24，QEMU 与 K3 大文件测试）

## 1. 已提交内容

### 1.1 后台异步预取（子模块 `c6a012d`，父仓库 `0be3185`）

- 预取队列、计划和 worker 位于 VFS：
  - `domains/common/vfs/vfs/src/prefetch.rs`
  - `page_cache::prefetch_step` 每次只处理一页
  - 有界队列 `MAX_QUEUE_JOBS = 64`
  - 队列满时优先丢弃 `WillNeed` 请求，统计 `prefetch_dropped`
  - `prefetch_cancelled` 统计取消/过期/失效掉的页
  - 计划续期与 worker 使用 plan epoch/revision 协调
- task 域启动一个 kernel thread 消费 VFS 队列：
  - `domains/common/task/task/src/init.rs` 的 `prefetch_worker_main`
  - 空闲时 `wait_now`，VFS 入队后通过 `TaskDomain::wake_prefetch_worker` 唤醒
  - 每处理 4 个 step `yield_now`
- 计划提交立即触发后台预取：
  - `task::set_region_plan` 在释放 `mmap` 锁后向 VFS 发布计划
  - `policy_after_fault` 只入队后续窗口，不再同步调用 `file.prefetch`
  - `MADV_WILLNEED` 变为入队后立即返回
- 统计：
  - `PageCacheStats` / `/proc/pagecache` 增加 `prefetch_queued`、`prefetch_dropped`、`prefetch_cancelled`
  - worker 按批调用 `virtmem.note_prefetch` 上报 `PREFETCH` 事件
- 测试适配：
  - `user/capps/prefetch.c`、`policy-prefetch.c` 等待后台完成

### 1.2 性能测试工具（子模块 `670d248`，父仓库 `5e20156`）

- `user/policy-runtime` 新增：
  - `perf` 子命令
  - `perf-prepare` 子命令
  - `abi::now_ns`
  - `create_pattern_file` 分块写入，避免大文件单次共享堆分配
- 用法：

```text
policy-runtime perf [pages] [paces_csv] [trials] [modes_csv] [depth] [path] [reuse]
policy-runtime perf-prepare [path] [pages]
```

支持模式：

- `baseline`：无执行器、无预取
- `agent-idle`：执行器在线但不提交预取计划
- `agent-seq`：事件驱动 Sequential 策略
- `fixed`：直接提交固定深度计划

输出：

- 每轮 `C_POLICY_PERF mode=... elapsed_ms=... p50_us=... p95_us=... p99_us=... max_us=... misses=... hits=... evictions=... evictions_mapped=... prefetch_pages=... prefetch_loads=...`
- 每组 `C_POLICY_PERF_SUMMARY ...`（中位数）
- 结束 `C_POLICY_PERF_DONE rc=0`
- `perf-prepare` 输出 `C_POLICY_PERF_PREPARE_OK path=... pages=... bytes=...`

QEMU 场景：

```bash
./scripts/test-qemu.py --no-build --log-level INFO policy-perf
```

`scripts/test-qemu.py` 中新增 `policy-perf` 场景（默认命令 128 页、depth=8、pace 0/1、3 次试验）。

### 1.3 放开预取深度限制（子模块 `44393d9`，父仓库 `18bc5c8`）

移除三处硬限制：

- `virtmem`: `POLICY_DEPTH_MAX = 16`
- `task::set_region_plan` 与 `policy_after_fault` 中的 `min(depth, 8)`
- VFS `prefetch.rs` 的 `MAX_PREFETCH_DEPTH = 8` 与 `request_prefetch` 的
  `MAX_PREFETCH_PAGES = 1024` 截断

现在 depth 只受 region 页数和文件大小限制。补了两个必要修复：

1. **task 预取窗口不能越过 region 末尾**
   - `policy_after_fault` 原来只比较文件 `st_size`，大文件中只映射子区域时会预取
     到映射区外；
   - 改为 `data_end = min(file_size, region.offset + region.len)`，并据此推进
     `next_prefetch_page`。
2. **计划续期保留大预取 job**
   - VFS `FilePlan` 保存 `depth`、`end_page`、`revision`；
   - 相同 depth/end 的续期只更新 epoch/TTL 并延长 job 窗口，不取消重建；
   - 仅范围/深度变化才取消旧 Plan job；
   - 缺页后续 `request_prefetch` 不再把深度截断到 1024 页。

3. **kernel 调度竞态修复**
   - 大文件测试暴露 `scheduling_info is None` panic；
   - 原因：`wait_now`/wake 与 `cpu_loop` 可能并发把同一任务加入调度器；
   - `TaskMetaExt::try_take_scheduling_info` + `scheduler::add_task` 忽略重复入队。

## 2. 当前未提交改动：已映射页回收

工作区修改文件：

```text
alien-isolation/domain-lib/interface/src/vfs.rs
alien-isolation/domains/common/vfs/vfs/src/page_cache.rs
alien-isolation/domains/fs/procfs/procfs/src/pagecache.rs
alien-isolation/user/policy-runtime/src/workload.rs
```

实现内容：

- VFS page_cache 新增 `reclaim_mapped_batch(limit)`：
  - 持 `PAGE_CACHE` 锁选择最老的 `Ready && map_refs > 0` 页，最多
    `MAPPED_RECLAIM_BATCH = 64` 页；
  - 从 `pages` 移到 `retired`、标 `revoking`；
  - 释放锁后按 `PageKey` 分组调用 `task.revoke_pages`
    （`ObjectKey::File(key)`）；
  - 重新持锁：`map_refs == 0` 的 retired 页删除并释放帧，否则清 `revoking`
    等后续重试；
  - 不持页缓存锁调用 task，不引入 swap slot。
- 触发点：
  - `get_or_load` 在 `frame_budget(VFS) < FRAME_PRESSURE_HEADROOM` 时尝试一次
    mapped reclaim；
  - `get_or_load` 在缓存达到 `MAX_CACHED_PAGES = 8192` 且 `evict_one` 找不到
    unmapped 页时回收一批 64 页并重试；
  - `invalidate_range` 的既有 retire/revoke 路径保持不变。
- 统计：
  - `PageCacheStats.evictions_mapped`
  - `/proc/pagecache` 增加 `evictions_mapped`
  - `policy-runtime` 性能输出增加 `evictions_mapped`
- 已知限制：
  - 仍依赖旧的 `generation`/`retired`/`page_is_current` 协议保证一致性；
  - 没有按 `evict_class` 优先级选择文件页（目前按 `last_used` 近似 LRU）；
  - 尚未做低水位线提前触发（见第 5 节）。

未提交验证：

- `compute check`：VFS/task/procfs 编译通过
- QEMU 9,000 页 baseline 通过，`evictions_mapped` 增量约 832；
- QEMU 12,000 页 baseline 通过，`evictions_mapped` 增量约 3840；
- **16,384 页（64 MiB）整文件映射仍失败**，见第 4 节，按用户决定暂不继续解决。

## 3. 性能测试结果

### 3.1 QEMU 合成负载（256 页，2 hart）

depth=8：

| pace_ms | 模式 | elapsed_ms | p50_us | p99_us | access_hits | prefetch_loads |
|---:|---|---:|---:|---:|---:|---:|
| 0 | baseline | 38.8 | 114 | 166 | 0 | 0 |
| 0 | agent-idle | — | — | — | — | — |
| 0 | agent-seq | 36.2 | 107 | 148 | 0 | 0 |
| 0 | fixed | 27.3 | 60 | 145 | 256 | 256 |
| 1 | baseline | 299.9 | 112 | 163 | 0 | 0 |
| 1 | agent-idle | — | — | — | — | — |
| 1 | agent-seq | 303.3 | 74 | 190 | 180 | 180 |
| 1 | fixed | 290.2 | 65 | 102 | 256 | 256 |

depth=256：

| pace_ms | 模式 | elapsed_ms | p50_us | p99_us | access_hits | prefetch_loads |
|---:|---|---:|---:|---:|---:|---:|
| 0 | baseline | 59.6 | 175 | 239 | 0 | 0 |
| 0 | agent-seq | 67.9 | 171 | 237 | 70 | 70 |
| 0 | fixed | 35.9 | 97 | 123 | 256 | 256 |
| 1 | baseline | 354.7 | 248 | 373 | 0 | 0 |
| 1 | agent-seq | 358.3 | 134 | 351 | 234 | 234 |
| 1 | fixed | 318.8 | 131 | 204 | 256 | 256 |

观察：

- `agent-seq` 深预取显著提高覆盖率（pace=0：0→70 页，pace=1：180→234 页）；
- 对 fixed 顺序扫描，depth=8 本来就能靠缺页窗口滚到 256/256，深预取不改变覆盖；
- QEMU 总耗时受 TCG/agent 轮询影响很大，单轮间基线自身有 2 倍级波动；
- 之前的 256 页多轮测试中，QEMU 2 hart 上 `agent-idle` 明显慢于 baseline
  （pace=0 可到 2–4 倍），而 K3 上基本没有这个开销。

### 3.2 QEMU 大文件测试

文件为宿主机写入 FAT 镜像的 64 MiB 模式文件（256 页 = 1 MiB，4096 页 = 16 MiB 等；
depth=pages，pace=0，reuse）：

| 页数/大小 | 模式 | elapsed_ms | p50_us | p99_us | access_hits | prefetch_loads |
|---|---|---:|---:|---:|---:|---:|
| 1024 / 4 MiB | baseline | 222.2 | 182 | 252 | 0 | 0 |
| 1024 / 4 MiB | fixed 1024 | 131.2 | 95 | 139 | 1024 | 1024 |
| 4096 / 16 MiB | baseline | 1003.9 | 209 | 253 | 0 | 0 |
| 4096 / 16 MiB | fixed 4096 | 474.8 | 86 | 174 | 4096 | 4096 |
| 8192 / 32 MiB | baseline | 2729.8 | 284 | 390 | 0 | 0 |
| 8192 / 32 MiB | fixed 8192 | 1496.7 | 137 | 167 | 8192 | 8192 |

结论：

- fixed 全量预取在 4/16/32 MiB 下总时间下降约 41%/53%/45%，
  p50 从 182–284us 降到 86–137us；
- 32 MiB 是 `MAX_CACHED_PAGES` 预算边界；
- agent-seq 在 1024 页覆盖 567/1024，在 4096 页覆盖 3612/4096，
  总时间受 agent 事件/轮询开销影响较大。

### 3.3 K3 initramfs/ramfs（256 页，2 hart）

文件位于 `/tests`（ramfs），日志 `/tmp/opencode/k3-perf.log`：

| pace_ms | 模式 | elapsed_ms | p50_us | p99_us | access_hits | prefetch_loads |
|---:|---|---:|---:|---:|---:|---:|
| 0 | baseline | 11.87 | 37 | 39 | 0 | 0 |
| 0 | fixed 8 | 9.63 | 27 | 34 | 256 | 256 |
| 1 | baseline | 271.48 | 37 | 39 | 0 | 0 |
| 1 | agent-seq | 269.74 | 28 | 38 | 194 | 194 |
| 1 | fixed 8 | 268.91 | 27 | 34 | 256 | 256 |
| 4 | baseline | 1039.25 | 37 | 40 | 0 | 0 |
| 4 | agent-seq | 1037.34 | 28 | 37 | 250 | 250 |
| 4 | fixed 8 | 1036.53 | 27 | 34 | 256 | 256 |

观察：

- K3 上 `agent-idle` 与 baseline 基本一致，agent 轮询开销可忽略；
- fixed 预取把 p50 从 37 降到 27us，总时间受 ramfs/pace 主导变化很小；
- Sequential 在 pace=0 时扫描约 12ms，计划来不及触发，预取 0 页；
- 文件在 ramfs 不是 SD，不代表 SD I/O 特性。

### 3.4 K3 SD 卡（256 页 = 1 MiB，2 hart）

准备方式：

1. 用 `K3_SD_WRITE=1` 构建可写 shell 镜像；
2. 启动后运行：
   ```text
   /tests/policy-runtime perf-prepare /mnt/K3PERF.BIN 256
   ```
3. 重启只读 K3 镜像运行：
   ```text
   /tests/policy-runtime perf 256 0,1,4 3 baseline,agent-idle,agent-seq,fixed 8 /mnt/K3PERF.BIN reuse
   ```
4. 测试完用 U-Boot `fatrm mmc 0:1 K3PERF.BIN` 清理，并确认：
   ```text
   GONE
   HELLO:alien k3 sd mount ok
   ```

日志：`/tmp/opencode/k3-sd-perf.log`

| pace_ms | 模式 | elapsed_ms | p50_us | p95_us | p99_us | access_hits | prefetch_loads |
|---:|---|---:|---:|---:|---:|---:|---:|
| 0 | baseline | 18.25 | 62 | 63 | 65 | 0 | 0 |
| 0 | agent-idle | 18.05 | 61 | 62 | 64 | 0 | 0 |
| 0 | agent-seq | 18.13 | 61 | 63 | 66 | 0 | 0 |
| 0 | fixed | 10.07 | 29 | 34 | 36 | 256 | 256 |
| 1 | baseline | 278.52 | 61 | 63 | 66 | 0 | 0 |
| 1 | agent-idle | 278.48 | 62 | 64 | 65 | 0 | 0 |
| 1 | agent-seq | 271.51 | 28 | 61 | 62 | 220 | 220 |
| 1 | fixed | 269.97 | 27 | 32 | 34 | 256 | 256 |
| 4 | baseline | 1048.82 | 75 | 80 | 81 | 0 | 0 |
| 4 | agent-idle | 1046.20 | 63 | 66 | 67 | 0 | 0 |
| 4 | agent-seq | 1038.67 | 29 | 60 | 64 | 237 | 237 |
| 4 | fixed | 1037.75 | 28 | 35 | 36 | 256 | 256 |

观察：

- SD 上 fixed 全量预取：pace=0 总时间下降约 45%（18.25→10.07ms），
  256 页约节省 8.2ms（约 32us/页）；
- p50 从 61–75us 降到 27–29us；
- paced 下总时间收益被人工 pace 稀释（约 1–2.4%），但单页延迟和尾延迟仍明显改善；
- Sequential 覆盖率 pace=0/1/4 分别为 0/220/237 页，剩余未预取页使 p95/p99
  高于 fixed；
- **注意：** QEMU 使用 512B 的 FAT32 cluster 时，`fatfs::extents()` 每页有 8 个
  512B extent，`read_page` 会调用 8 次 `read_uncached`；测试时可考虑用较大
  cluster（如 512MB 镜像 + 4KB cluster）或改进 fatfs 读合并。

## 4. 未解决问题：64 MiB 整文件映射 kernel heap AllocError

现象：

- 16384 页（64 MiB）文件整段映射并顺序访问时失败：
  ```text
  [0] line 88, file base/mem/src/lib.rs: called `Result::unwrap()` on an `Err` value: AllocError
  ```
- 加临时日志后确认失败分配是：
  ```text
  kernel heap alloc failed: size=4096 align=1
  ```
- 进度观测（有 mapped reclaim）：
  ```text
  page=8192  pages=8129 mapped=8129 retired=0 evicted_mapped=64
  page=10240 pages=8129 mapped=8129 retired=0 evicted_mapped=2112
  page=12288 pages=8129 mapped=8129 retired=0 evicted_mapped=4160
  ```
  即页缓存和 mapped 计数被稳定限制在约 8129，`retired=0`，回收确实生效；
  但 kernel heap 仍在 12288–16384 页之间耗尽。
- 换用 512MB FAT 镜像/4KB cluster（减少 8 倍 extent/read 次数）后同样在约
  14k 页失败，说明不是单纯的 cluster 512B 读次数。
- 每页整段读取对应约 4 KiB 的 kernel heap 增长，怀疑某个 4 KiB
  shared-heap/DBox/DVec 分配每页未释放或 kernel heap 分配器碎片/累积；
  尚未定位具体分配方（可能是 FS 读路径、共享堆缓存或框架对象）。
- 依据用户决定**暂停解决**；临时调试改动已还原（`base/mem` 恢复原始 unwrap，
  `PERF_PROGRESS` 和 `checkout_shared_data` 临时打印已移除）。

## 5. 建议的提前回收触发方式

当前 mapped reclaim 只在两个条件下触发：

1. `cache.pages.len() >= MAX_CACHED_PAGES`（8192）且 `evict_one` 无法释放
   unmapped 页；
2. `frame_budget(VFS) < FRAME_PRESSURE_HEADROOM`（512 页）。

在 QEMU 2 GiB 上第 2 个条件基本不触发，所以实际要等 8192 页才回收。可做的提前触发：

- 引入 mapped/cache 高低水位：
  - `MAPPED_RECLAIM_HIGH`（例如 4096 页）
  - `MAPPED_RECLAIM_LOW`（例如 3072 页）
  - `get_or_load` 分配新页前超过高水位就回收，降到低水位停止；
- 单独按 `mapped` 页数触发，而不是看总 cache 页数；
- 应用可以通过 `MADV_DONTNEED` 对文件映射做显式 unmapped + invalidate；
- 后台 worker 或全局帧压力通知调用 VFS reclaim，而不只看 VFS 自己的
  `frame_budget`；
- 策略 `DROP_CLEAN`/压力事件接入 mapped reclaim（目前 cancel 只支持 KEEP_PAGES）。

注意：提前触发只降低映射页/缓存的峰值；若 64 MiB 问题是按每次 fault 累积的
kernel heap 分配泄漏，它不能消除该累积问题。

## 6. K3 环境与操作记录

- `ostool board connect -b BananaPi` 可能分配 BananaPi-1 或 BananaPi-2；
  两块板镜像不同，测试时需要确认目标板（本项目 SD 文件在 BananaPi-1 上准备）。
- `ostool board ls` 只显示当前可用板，`connect` 仍可能分配不同板卡；如果分到
  错误板卡，中止并重试。
- 板载预装 Linux 在 **UFS `/dev/sda`**：
  - UFS 分区 `sda1/sda2/sda3`，`sda3` 为 rootfs（ext4，Alpine 或 Yocto，取决于板）；
  - SD 卡是独立设备 `mmcblk0`，只有一个 FAT 分区 `mmcblk0p1`（LBA 8192 起，
    约 30 GiB），现有文件只有 `HELLO.TXT`；
  - AlienOS K3 把 SD FAT 挂载到 `/mnt`，不访问 UFS；
  - 写 SD 不会碰 UFS Linux，但会修改共享 FAT，存在损坏现有 FAT 数据的风险；
    `boot-k3-board.py --sd-image` 会用 `mmc write` 覆盖 LBA 8192 起的整个 FAT
    分区，禁止随意使用。
- 构建 K3 shell 镜像：
  ```bash
  ./scripts/build-k3.sh --mode shell --smp 2 --out build/k3-shell/smp-2
  K3_SD_WRITE=1 ./scripts/build-k3.sh --mode shell --smp 2 \
      --out build/k3-shell-write/smp-2
  ```
  `build-k3.sh` 已打包 `user/policy-runtime/policy-runtime` 到 `/tests/policy-runtime`。
- 启动/测试命令：
  ```bash
  python3 ../scripts/alien/boot-k3-board.py \
      --image build/k3-shell/smp-2/alien-k3-shell.itb \
      --marker 'Alien:/#' --boot-timeout 120 --timeout 420 \
      --post-command '/tests/policy-runtime perf ...' \
      --post-marker 'C_POLICY_PERF_DONE rc=0' --post-wait 2 \
      --board BananaPi --log /tmp/opencode/k3-perf.log
  ```
- SD 清理：
  - 在启动前通过 U-Boot `--pre-command 'fatrm mmc 0:1 K3PERF.BIN'` 删除；
  - 启动后验证 `GONE` 和 `HELLO:alien k3 sd mount ok`。

## 7. 下一步待办

1. 审查并提交当前未提交的 mapped-page reclaim 改动；
2. 若继续处理 64 MiB 问题：定位每页 4 KiB kernel heap 累积分配（检查 FS/共享堆
   DBox/DVec 生命周期与 kernel heap 统计）；
3. 增加提前回收高低水位（见第 5 节）；
4. 可继续做：
   - 用较大 cluster FAT 或修复 fatfs 读合并提升 QEMU 测试真实性；
   - 普通匿名页的 swapped-out/普通匿名 swap 支持（目前仅 MAP_SWAP opt-in）；
   - file `evict_class` 优先级接入；
   - K3 SD 大文件测试（>32 MiB），注意准备/清理和 FAT 风险；
   - K3 上再次验证 mapped reclaim 与大文件加载。
