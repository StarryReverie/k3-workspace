# QEMU 与 K3 策略预取性能矩阵分析

适用硬件：QEMU `virt`、BananaPi BPI-SM10（SpacemiT K3，X100 1/2/4 hart）  
适用系统：AlienOS isolation 的 QEMU 与 K3 shell 镜像，当前配置为 `KERNEL_HEAP_SIZE=256 MiB`、`MAX_CACHED_PAGES=16384` 页  
适用工具：`run-qemu-matrix.py`、`run-k3-matrix.py`、`policy-runtime perf`、`llama2.c`、`ostool 0.31.1`  
记录时间：2026-12-27  
相关文档：[`agent-prefetch-benchmark.md`](agent-prefetch-benchmark.md)、[`background-prefetch-progress.md`](background-prefetch-progress.md)、[`vfs-page-cache.md`](vfs-page-cache.md)、[`../../../../design2.md`](../../../../design2.md)

本文汇总 2026-12-26 在 QEMU 与 K3 上完成的策略预取性能矩阵结果。测试覆盖 `baseline`、`agent-idle`、`agent-seq`、`agent-fixed` 四种模式、1/4/16/32 MiB 合成文件、1/2/4 hart 与 `pace=0/1`，以及 15M 真实模型的部分组合。K3 固定深度组和 K3 15M 模型组尚未运行，本文不记录未完成的推测数据。

## 测试配置与数据来源

### 测试工具与脚本

QEMU 测试由 `alien-isolation/scripts/run-qemu-matrix.py` 按显式 TOML 配置逐项运行，使用的参数来自 `scripts/run-qemu-matrix.toml`。每个配置项在独立 QEMU 进程中启动，`policy-runtime perf` 在每个配置项内对四种模式和 3 次 trial 进行交错测量并在 trial 间使用 `MADV_DONTNEED` 清空文件页。15M 模型用例由 `llama2.c` 从 FAT 上的 `/tests/model.bin` 加载，tokenizer 为 `/tests/tok512.bin`，启动参数为 `-n 8 -s 1 -t 0 -i Once`，每个 trial 使用独立 QEMU 启动。

K3 测试由 `alien-isolation/scripts/run-k3-matrix.py` 读取 `scripts/run-k3-matrix.toml`，通过 `scripts/alien/boot-k3-board.py` 启动只读 shell 镜像。K3 测试只覆盖 `smp=1、2、4`，未测试 `smp=8`。为减少串口字符丢失，测试命令预先写入 FAT 上的脚本 `P1`、`P2`、`P4`，启动后通过短命令 `bash /mnt/Px` 执行。测试文件位于 K3 的 SD FAT `/mnt` 目录，包含 1/4/16/32 MiB 合成文件、`K3M15.BIN`、`K3TOK.BIN` 和恢复的 `HELLO.TXT`。SD FAT 分区已重新格式化为完整约 29 GiB，使用 4 KiB cluster。K3 串口存在随机字符损坏，个别汇总字段因此缺失，相关位置在表中标出。

测试代码对应父仓库提交 `2bb1aad` 与 `alien-isolation` 子模块提交 `6a2f258`。

### 测试文件与模式

合成文件大小为 1、4、16、32 MiB，对应页数分别为 256、1024、4096、8192 页。`policy-runtime perf` 使用的固定深度为 `depth=8`，策略模式为 `baseline`、`agent-idle`、`agent-seq`、`agent-fixed`，`pace=0` 或每页 1 ms 的 `pace=1`，每个配置点记录 3 次 trial 的中位数。固定深度扩展组在 16/32 MiB 文件上测试 `depth=8、32、64、128、整段文件`。

K3 上 `agent-idle` 在修正前曾因参数配置错误进入固定深度回退，QEMU 15M 模型测试中也出现过一次同类错误。相关结果已重跑，本文只使用修正后的 `agent-idle` 数据。

## QEMU 核心矩阵结果

### pace=0

表内为各模式的总耗时中位数，单位为 ms。括号中的比率为同一文件大小与核数下相对 `baseline` 的耗时比例。

| 文件与核数 | baseline | agent-idle | agent-seq | agent-fixed |
|---|---:|---:|---:|---:|
| 1 MiB，smp1 | 54.8 | 54.3 (0.99) | 56.8 (1.04) | 57.0 (1.04) |
| 1 MiB，smp2 | 32.7 | 35.0 (1.07) | 32.5 (0.99) | 32.5 (1.00) |
| 1 MiB，smp4 | 34.8 | 35.7 (1.02) | 34.6 (0.99) | 39.1 (1.12) |
| 4 MiB，smp1 | 130.0 | 135.5 (1.04) | 131.9 (1.01) | 133.1 (1.02) |
| 4 MiB，smp2 | 233.9 | 277.2 (1.18) | 185.2 (0.79) | 286.4 (1.22) |
| 4 MiB，smp4 | 149.0 | 176.2 (1.18) | 135.3 (0.91) | 122.7 (0.82) |
| 16 MiB，smp1 | 949.2 | 1000.4 (1.05) | 978.6 (1.03) | 991.9 (1.04) |
| 16 MiB，smp2 | 606.7 | 1050.4 (1.73) | 809.9 (1.33) | 792.7 (1.31) |
| 16 MiB，smp4 | 996.1 | 1076.6 (1.08) | 826.5 (0.83) | 791.2 (0.79) |
| 32 MiB，smp1 | 1199.0 | 1434.3 (1.20) | 1629.7 (1.36) | 1512.9 (1.26) |
| 32 MiB，smp2 | 1234.0 | 1398.5 (1.13) | 1227.7 (0.99) | 1630.8 (1.32) |
| 32 MiB，smp4 | 1430.8 | 2226.0 (1.56) | 1267.3 (0.89) | 1463.5 (1.02) |

观察结果：

- smp1 上 `agent-seq` 和 `agent-fixed` 在所有文件大小下均未触发预取，`prefetch_loads=0`，总耗时变化主要来自调度波动。
- smp2 和 smp4 在 4 MiB、16 MiB、32 MiB 上出现明显预取覆盖。16 MiB 和 32 MiB 的预取加载页数约为 3900 页和 7600–7900 页。
- 16 MiB 和 32 MiB 的 `agent-seq` 在 smp4 上分别降至基线的 0.83 和 0.89，p50 从约 137–204 µs 降至约 93–138 µs。p50 的下降幅度大于总耗时下降幅度，说明总耗时中还包含固定启动和调度开销。
- `agent-idle` 在 QEMU 上出现明显额外开销，多个组合慢于 baseline，特别是 16 MiB/smp2 达到 1.73 倍，32 MiB/smp4 达到 1.56 倍。这与历史记录中 QEMU TCG 下执行器轮询和多 hart 调度的额外开销一致。
- `agent-fixed` 深度 8 在 32 MiB/smp4 的 p95/p99 为 184/2832 µs，在 4 MiB/smp2 的 p95 达到 1238 µs，p99 达到 1437 µs。固定小窗口在扫描长时间进行时仍会产生等待加载页的长尾。
- 16 MiB/smp2 的 baseline 606.7 ms 明显低于同机和相邻组合的预期，属于 QEMU 调度噪声下的离群值，因此其比率 1.33 和 1.31 只能用于趋势参考。

### pace=1

| 文件与核数 | baseline | agent-idle | agent-seq | agent-fixed |
|---|---:|---:|---:|---:|
| 1 MiB，smp1 | 328.1 | 333.3 | 334.6 | 335.6 |
| 1 MiB，smp2 | 325.1 | 336.3 | 320.2 | 321.2 |
| 1 MiB，smp4 | 302.6 | 310.4 | 298.1 | 298.8 |
| 4 MiB，smp1 | 1305.5 | 1408.9 | 1330.4 | 1346.3 |
| 4 MiB，smp2 | 1206.3 | 1304.4 | 1266.7 | 1243.5 |
| 4 MiB，smp4 | 1322.0 | 1414.7 | 1285.4 | 1298.7 |
| 16 MiB，smp1 | 5174.8 | 5507.4 | 4963.8 | 4968.3 |
| 16 MiB，smp2 | 5033.1 | 5313.5 | 5097.0 | 4893.7 |
| 16 MiB，smp4 | 5011.3 | 5146.1 | 4893.4 | 5021.5 |
| 32 MiB，smp1 | 9890.5 | 9959.7 | 9932.8 | 10136.9 |
| 32 MiB，smp2 | 9801.0 | 10407.0 | 9684.5 | 9737.3 |
| 32 MiB，smp4 | 10090.8 | 10319.2 | 10342.3 | 10276.6 |

观察结果：

- 总耗时主要由每页 1 ms 的等待决定，四种模式的差异通常在 ±3% 左右，不能仅看总耗时判断预取效果。
- smp2 和 smp4 的单页延迟在 1 MiB 以上开始出现改善。4 MiB/smp2 的 baseline p50 为 113 µs，`agent-seq` 为 79 µs，`agent-fixed` 为 91 µs。32 MiB/smp2 的 baseline p50 为 132 µs，`agent-seq` 和 `agent-fixed` 为 94 和 89 µs。
- 16 MiB 及 32 MiB/smp2 的 `agent-seq` 与 `agent-fixed` 都达到接近全文件的预取覆盖，约为 4050 页和 8150 页。
- smp1 上预取仍未触发，`prefetch_loads=0`。`agent-idle` 的总耗时普遍略高于 baseline，但不改变总时间的主要部分。
- 1 MiB 文件在 `pace=1` 下时间很短，运行期间执行器是否能及时提交计划仍是限制，smp2/4 的预取覆盖约为 200 页。

## QEMU 固定深度扩展组

表内为 `agent-fixed` 在 `pace=0` 下的总耗时中位数，括号内为 p50 中位数，单位为 ms 和 µs。

| 文件与核数 | depth=8 | depth=32 | depth=64 | depth=128 | full |
|---|---:|---:|---:|---:|---:|
| 16 MiB，smp1 | 1069.3 (203) | 584.9 (113) | 578.0 (113) | 989.4 (194) | 565.1 (111) |
| 16 MiB，smp2 | 749.5 (133) | 715.9 (129) | 462.4 (79) | 679.4 (127) | 842.9 (135) |
| 16 MiB，smp4 | 771.0 (137) | 755.9 (135) | 763.3 (135) | 746.9 (133) | 563.3 (84) |
| 32 MiB，smp1 | 2219.7 (216) | 1237.0 (122) | 2193.3 (212) | 2206.8 (215) | 1226.8 (120) |
| 32 MiB，smp2 | 973.2 (87) | 1533.5 (87) | 968.1 (85) | 1649.7 (132) | 1580.3 (125) |
| 32 MiB，smp4 | 1562.0 (91) | 1614.4 (144) | 1621.6 (145) | 1465.9 (104) | 1391.9 (101) |

观察结果：

- smp1 组仍然没有预取加载，`prefetch_loads=0`，结果主要由 QEMU TCG 调度噪声决定。
- smp2 和 smp4 各深度下的预取覆盖都接近全量，16 MiB 约为 3700–3950 页，32 MiB 约为 7800–8070 页，深度对覆盖页数影响有限。
- 没有观察到随 depth 增大而单调改善的趋势。个别点出现明显长尾，例如 32 MiB/smp2/depth=32 的 p99 为 4543 µs，32 MiB/smp4/depth=32 的 p99 为 214 µs，16 MiB/smp4/depth=8 的 p95 为 184 µs。
- QEMU 的离群值和单轮波动使深度选择无法仅凭这组数据确定，原始 trial 数据需要结合后续 K3 结果复核。

## QEMU 15M 真实模型结果

15M 模型约 58 MiB、14848 页，在 `MAX_CACHED_PAGES=16384` 配置下可以完整放入文件页缓存。稳态 `tok/s` 中位数如下。

| 核数 | baseline | agent-idle | agent-seq | agent-fixed |
|---|---:|---:|---:|---:|
| smp1 | 8.55 | 4.86 | 2.49 | 4.00 |
| smp2 | 6.22 | 3.23 | 3.91 | 4.18 |
| smp4 | 7.49 | 3.64 | 3.75 | 3.81 |

观察结果：

- 每个 trial 都能生成文本并正常退出，没有出现内核 panic 或 `AllocError`。
- 修正后的 `agent-idle` 组确认 `prefetch=0`、`accepted=0`，没有提交预取计划，但稳态 `tok/s` 仍明显低于 baseline。QEMU TCG 下执行器线程、事件处理和内核调度本身的开销较大，与合成文件测试中 `agent-idle` 变慢的现象一致。
- `agent-seq` 和 `agent-fixed` 的稳态 `tok/s` 在 smp1–smp4 上均低于 baseline，范围约 2.49–4.18，而 baseline 为 6.22–8.55。执行器在线和策略事件带来的开销在 QEMU 上超过了预取收益。
- 模型首次加载后的稳态阶段已经不需要文件 I/O，预取主要影响首次访问和加载阶段，对后续 token 的稳态计算没有直接收益。该结果与之前讨论的单个 CPU 常驻模型场景预期一致。

## K3 核心矩阵结果

### pace=0

表内为总耗时中位数，单位为 ms。K3 测试的 `agent-idle` 在修正后没有提交计划。

| 文件与核数 | baseline | agent-idle | agent-seq | agent-fixed |
|---|---:|---:|---:|---:|
| 1 MiB，smp1 | 13.61 | 13.96 | 14.01 | 14.00 |
| 1 MiB，smp2 | 14.41 | 14.46 | 14.51 | 14.47 |
| 1 MiB，smp4 | 17.37 | 17.54 | 17.52 | 17.63 |
| 4 MiB，smp1 | 56.53 | 56.48 | 57.88 | 56.54 |
| 4 MiB，smp2 | 59.54 | 59.72 | 59.33 | 59.20 |
| 4 MiB，smp4 | 72.10 | 73.10 | 72.02 | 71.67 |
| 16 MiB，smp1 | 243.65 | 246.22 | 246.23 | 247.33 |
| 16 MiB，smp2 | 253.61 | 258.71 | 211.89 | 214.38 |
| 16 MiB，smp4 | 310.55 | 322.93 | 串口损坏 | 263.57 |
| 32 MiB，smp1 | 532.16 | 540.33 | 547.28 | 544.64 |
| 32 MiB，smp2 | 546.01 | 565.10 | 514.71 | 781.16 |
| 32 MiB，smp4 | 669.52 | 693.06 | 560.05 | 972.58 |

观察结果：

- K3 上 `agent-idle` 的开销很小，多数组合比 baseline 慢约 1%–3%，与历史 K3 记录中 QEMU 和 K3 差异的结论一致。
- smp1 上所有模式都没有触发预取，`prefetch_loads=0`，`agent-seq` 与 `agent-fixed` 没有收益。
- smp2 和 smp4 在 16 MiB 和 32 MiB 上预取覆盖接近全量，16 MiB 预取加载约 3500 页，32 MiB 约 7600–7700 页。
- 16 MiB/smp2 从 baseline 253.6 ms 降到 `agent-seq` 211.9 ms 和 `agent-fixed` 214.4 ms，约改善 16%。32 MiB/smp4 从 baseline 669.5 ms 降到 `agent-seq` 560.1 ms，约改善 16%，p50 从 71 µs 降到 43 µs。
- `agent-fixed` 深度 8 在 32 MiB 上产生明显长尾。32 MiB/smp2 的 p95/p99 为 505/1132 µs，总耗时 781.2 ms。32 MiB/smp4 的 p95/p99 为 768/1293 µs，总耗时 972.6 ms，均差于 baseline。
- 16 MiB/smp4 的 `agent-seq` 汇总行受串口字符损坏影响，`elapsed_ms_med` 无法可靠读取，p50 约为 41 µs，其余逐 trial 数据保留在 `logs/k3-matrix/20261226-205612-matrix.json` 和序列日志中。
- 1 MiB 和 4 MiB 组基本没有预取收益，1 MiB 扫描过短，4 MiB 只有 4 MiB/smp4/`agent-fixed` 出现约 121 页预取加载。

### pace=1 的部分结果

K3 `pace=1` 核心组仅完成了 smp1 的四个文件大小。smp2 和 smp4 在运行较长脚本时出现 ostool 串口 WebSocket 连接重置，测试未完成，日志记录为待重跑，不作为失败数据。

| 文件与核数 | baseline | agent-idle | agent-seq | agent-fixed |
|---|---:|---:|---:|---:|
| 1 MiB，smp1 | 273.2 | 273.8 | 273.3 | 273.5 |
| 4 MiB，smp1 | 1095.8 | 1098.4 | 1098.5 | 1098.7 |
| 16 MiB，smp1 | 4410.9 | 4514.9 | 4514.3 | 4512.2 |
| 32 MiB，smp1 | 串口损坏 | 8978.6 | 8983.4 | 8979.1 |

观察结果：

- smp1 上仍没有触发预取，`prefetch_loads=0`，总耗时主要对应每页 1 ms 的等待。
- 32 MiB/smp1 的 baseline 汇总字段受串口字符损坏影响，无法读取，不能参与比率比较。
- 由于 smp1 没有预取，K3 上策略效果只能等待 smp2/smp4 组完成后再判断。

## 尚未完成的测试

- K3 `pace=1` 的 smp2 和 smp4 尚未重跑。
- K3 固定深度扩展组尚未运行。
- K3 15M 真实模型组尚未运行，模型文件和 tokenizer 已上传到 SD FAT 的 `/mnt`，只有测试运行阶段未完成。
- QEMU 固定深度组和核心组中少量结果存在 QEMU TCG 调度噪声与离群值，正式结论需要结合多次复测或原始逐 trial 数据。
- K3 串口字符损坏导致个别汇总字段缺失，完整逐 trial 输出保存在对应序列日志中。

## 结果文件

QEMU 结果文件位于 `alien-isolation/logs/matrix/`：

- `20261226-152950-matrix.json`：核心矩阵 `pace=0`
- `20261226-154225-matrix.json`：核心矩阵 `pace=1`
- `20261226-160710-matrix.json`：固定深度扩展
- `20261226-161930-matrix.json`：15M 模型首次运行，包含已废弃的旧 `agent-idle` 结果
- `20261226-165452-matrix.json`：15M 模型 `agent-idle` 修正后重跑

K3 结果文件位于 `alien-isolation/logs/k3-matrix/`：

- `20261226-205612-matrix.json`：K3 核心矩阵 `pace=0`
- `20261226-212453-matrix.json`：K3 核心矩阵 `pace=1` 部分结果，smp2/smp4 未完成
