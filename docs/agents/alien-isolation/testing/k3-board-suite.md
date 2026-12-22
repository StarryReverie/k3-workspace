# K3 板端回归脚本

适用硬件：BananaPi BPI-SM10（SpacemiT K3）
适用系统：AlienOS `isolation` 的 K3 诊断与 shell 镜像
适用工具：`ostool`、U-Boot 2022.10、TFTP
记录时间：2026-11-29
相关文档：[`k3-board.md`](k3-board.md)、[`k3-storage.md`](k3-storage.md)、
[`full-matrix.md`](full-matrix.md)

本文记录 `alien-isolation/scripts/test-k3-board.py`：把诊断启动、shell、
SD/FAT 读取、PCIe 降级与可选写测试固化成可重复场景。脚本复用
`scripts/alien/boot-k3-board.py` 完成板卡会话、TFTP 上传与串口交互。

## 场景

| 场景 | 镜像 | 验证内容 |
|---|---|---|
| `diag-1` | diag smp=1 | `K3_BOOT_OK` |
| `diag-2` | diag smp=2 | `K3_BOOT_OK` |
| `diag-8` | diag smp=8 | `K3_BOOT_OK` |
| `shell-1` | shell smp=1 | `Alien:/#` 提示符 |
| `shell-2` | shell smp=2 | `Alien:/#` 提示符 |
| `shell-8` | shell smp=8 | `Alien:/#` 提示符 |
| `ai-16` | diag smp=16 | 16 hart 启动，A100 分类与 `vlenb` |
| `ai-bind` | shell smp=16 | 普通任务留在 X100，`ai` 绑定 A100 |
| `ai-reject` | shell smp=2 | 8 核构建拒绝 A100 掩码 |
| `vstate` | shell smp=16 | X100/A100 的 RVV 状态跨调度保持 |
| `vbind` | shell smp=16 | 使用向量后跨类绑定被拒绝 |
| `ai-core` | shell smp=16 | 标准 RVV 计算、跨核类结果一致与性能基线 |
| `ai-preempt` | shell smp=16 | A100 上两个向量任务的定时器抢占 |
| `ime-core` | shell smp=16 | 手写编码 IME int8 GEMM、正确性与吞吐 |
| `ime-types` | shell smp=16 | IME int4 与 FP16 GEMM、正确性与吞吐 |
| `ime-par` | shell smp=16 | 4 路累加器 int4 GEMM 与 1/2/4/8 hart 扩展 |
| `storage-read` | shell smp=2 | 通过 SD/FAT 读取 `/mnt/HELLO.TXT` |
| `pcie-fallback` | shell smp=2 | Port0 Link down、跳过 NVMe、SD 回退 |
| `storage-write` | shell smp=2，写 feature | 写入、重连后读取、`fatrm` 删除 |
| `mem-suite-2` | shell smp=2 | 18 项内存、rmap/revoke、swap、配额和策略控制面测试 |
| `policy-suite-2` | shell smp=2 | Rust 执行器 seq/mixed/swap/lease 和 llama2 对比 |
| `smp8-stress` | shell smp=8 | 8 核 `swap-thread`、`revoke-stress`、`seq` |
| `all` | 多个 | `diag-2`、`shell-2`、`shell-8`、`storage-read`、`pcie-fallback` |

`storage-write` 会修改 SD 卡，必须显式传 `--allow-sd-write`，不在 `all` 中。
`ai-16`、`ai-bind`、`ai-reject`、`vstate`、`vbind`、`ai-core`、
`ai-preempt`、`ime-core`、`ime-types`、`ime-par` 依赖 16 核、A100、
RVV 或 IME，也单独执行。内存与策略场景可以用别名 `memory` 一起运行。

## 使用

```bash
nix develop

# 列出场景
./alien-isolation/scripts/test-k3-board.py --list

# 构建并运行诊断与 shell
./alien-isolation/scripts/test-k3-board.py --build diag-2 shell-2

# 16 hart 诊断，包含 A100
./alien-isolation/scripts/test-k3-board.py --build ai-16

# A100 绑定与 8 核拒绝
./alien-isolation/scripts/test-k3-board.py --build ai-bind ai-reject

# RVV 上下文与迁移限制
./alien-isolation/scripts/test-k3-board.py --build vstate vbind

# 标准 RVV 计算基线与 A100 抢占
./alien-isolation/scripts/test-k3-board.py --build ai-core ai-preempt

# IME int8 微内核
./alien-isolation/scripts/test-k3-board.py --build ime-core

# IME int4 与 FP16
./alien-isolation/scripts/test-k3-board.py --build ime-types

# 8 hart 并行 int4 GEMM
./alien-isolation/scripts/test-k3-board.py --build ime-par

# 使用已有镜像跑完整只读套件
./alien-isolation/scripts/test-k3-board.py --no-build all

# 板端内存与策略场景
./alien-isolation/scripts/test-k3-board.py --no-build memory
./alien-isolation/scripts/test-k3-board.py --no-build smp8-stress

# 可选写测试
./alien-isolation/scripts/test-k3-board.py \
  --no-build --allow-sd-write storage-write
```

常用选项：

```text
--build              强制重建选中场景的镜像
--no-build           只使用已有镜像，缺失或配置不符时报错
--attempts N         启动失败重试次数，默认 3
--allow-sd-write     允许 storage-write 修改 /mnt
--board NAME         ostool 板卡类型，默认 BananaPi
--log-dir DIR        日志目录，默认 logs/tests
```

镜像按 `mode + smp + sd_write` 缓存。`storage-read` 与 `pcie-fallback` 共用
`k3-shell/smp-2`，只构建一次。日志包括：

```text
logs/tests/<stamp>-build-<label>.log
logs/tests/<stamp>-alien-isolation-<scenario>-<phase>-a<N>.log
logs/tests/<stamp>-alien-isolation-<scenario>-<phase>-a<N>.runner.log
```

## 重试策略

启动失败时，脚本检查串口日志中的已知瞬时错误并重试：

```text
failed to acquire board type
serial websocket / Connection reset
EQOS_DMA_MODE_SWR
CMD8
Wrong Image Format
TFTP error / Retry count exceeded
DHCP timeout
Could not resolve host / upload failed
```

每次重试间隔 10 秒。如果镜像已经到达场景标记，但断言缺失，脚本直接失败，
不重试，避免把真实功能错误当成串口抖动。

## 写测试流程

`storage-write` 分三阶段：

```text
write     echo K3_SDW_DATA > /mnt/SDWRITE.TXT，随后读回
persist   重新连接板卡，继续读取同一个文件
cleanup   U-Boot fatrm mmc 0:1 SDWRITE.TXT，再启动确认文件不存在
```

即使主阶段失败，脚本也会尝试 cleanup。若 cleanup 也失败，会在错误中提示，
需要手工执行 `fatrm`。

板端 initramfs 只有 bash，没有 `rm`/`dd`/`ls`，所以测试使用 bash 内建与
U-Boot `fatrm`。长命令行在串口行编辑下可能出现字符损坏，因此写测试使用
短命令和 `=` 标记，而不是 `:`。

## 已执行结果

2026-11-29 至 2026-12-01 在 BananaPi BPI-SM10 上执行：

| 场景 | 结果 | 说明 |
|---|---|---|
| `diag-2` | 通过 | `--build` 构建后启动到 `K3_BOOT_OK` |
| `ai-16` | 通过 | 16 hart 启动，A100 输出 `vlenb=128`，`K3_SMP_READY=16` |
| `ai-bind` | 通过 | 普通任务 `cpu=0`，AI 任务 `cpu=14 mask=0xff00` |
| `ai-reject` | 通过 | 8 核镜像返回 `AI_BIND_FAILED ret=-22` |
| `vstate` | 通过 | X100 `vlenb=32`，A100 `vlenb=128` |
| `vbind` | 通过 | 使用向量后跨类绑定返回 `-22` |
| `ai-core` | 通过 | 两类核 `sum8` 一致，基线稳定 |
| `ai-preempt` | 通过 | A100 抢占空档约 101 ms |
| `ime-core` | 通过 | `sum=4952969` 与标量一致；ILP4 约 914 G MAC/s |
| `ime-types` | 通过 | int4 `sum=588601`；FP16 `max_ppm=0` |
| `ime-par` | 通过 | 单 hart 148–151 G；8 hart 881–887 G，扩展 5.8×–6.0× |
| `shell-8` | 通过 | 首次遇到瞬时错误，第二次通过 |
| `storage-read` | 通过 | 读取 `HELLO.TXT`，后续复跑有一次重试 |
| `pcie-fallback` | 通过 | 首次 `CMD8`/`EQOS`/WebSocket 重置，第二次通过 |
| `storage-write` | 通过 | write、persist、cleanup 各阶段均通过，persist/cleanup 有重试 |
| `storage-read`（写测试后） | 通过 | 原有 `HELLO.TXT` 未受影响 |

典型输出：

```text
K3_SD_READ=alien k3 sd mount ok
K3_SDW_READ=K3_SDW_DATA
K3_SDW_PERSIST=K3_SDW_DATA
K3_SDW_GONE
```

2026-12-22 阶段 10 板端内存与策略结果见
[`stage10-board-acceptance.md`](stage10-board-acceptance.md)。

## 已知限制

- 板卡会话依赖外部 `ostool` 服务；服务不可用时只能重试。
- 场景串行执行，不并行占用多块板卡。
- `boot-k3-board.py` 的 post command 间隔固定为 0.8 秒；长命令可能被串口
  行编辑破坏，复杂测试应拆成短命令。`--post-marker` 可在复杂套件结束时
  提前退出等待。
- 内存和策略套件在同一启动内串行运行。执行器关闭设备或退出后注册信息保留
  到租约到期，套件在多个执行器用例之间等待 6 秒。
- 串口偶发字符损坏，内存与策略套件把结果行输出两次。
- `persist` 阶段验证的是重新连接板卡会话后文件仍存在；脚本不主动控制
  电源循环。
- 8 核场景可能丢失部分 hart 日志；脚本以 shell 提示符为启动标记。
- 本脚本只覆盖板端；QEMU 矩阵仍由 `test-qemu.py` 与
  `test-k3-shell.py` 负责。
