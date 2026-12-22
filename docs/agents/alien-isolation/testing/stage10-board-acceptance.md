# 阶段 10：K3 上板验收

适用硬件：BananaPi BPI-SM10（SpacemiT K3）
适用系统：AlienOS `isolation`
适用工具：`ostool`、U-Boot 2022.10、OpenSBI `k3-br-v1.0.0`
记录时间：2026-12-22
相关文档：[`memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`stage9c-policy-executor.md`](stage9c-policy-executor.md)、
[`k3-board-suite.md`](k3-board-suite.md)

本文记录阶段 10 在真实 K3 开发板上的内存对象、rmap/revoke、swap、配额和
策略执行器验收。板端使用嵌入式 initramfs 作为测试文件系统，SD/FAT 只做
读取回归，模型和测试二进制放在 initramfs 中。

## 1. 结论

阶段 10 的板端功能验证已经完成：

- K3 1/2/8 核 shell 镜像均能启动；
- SD/FAT 读取在更新后的镜像上通过；
- 18 项内存、rmap/revoke、swap、配额和策略控制面测试全部通过；
- Rust 策略执行器的顺序、混合、swap、租约场景和 llama2 对比通过；
- 8 核 swap、revoke 和顺序预取压力场景通过；
- `revoke-stress` 的输出显示 `stale=0 stale_global=0`，测试内检查的
  `tlb_failures` 为 0。

仍需保留的限制见第 5 节，其中 K3 固件的 RFENCE 完成语义没有直接确认。

## 2. 板端测试入口

`alien-isolation/scripts/build-k3.sh` 的 shell 镜像现在会同时构建并打包：

```text
C 测试二进制（user/capps）
Rust policy-runtime
model.bin、tok512.bin
board-mem、board-policy、board-smp8 测试套件
tests/hello.txt
```

`alien-isolation/scripts/test-k3-board.py` 新增三个场景：

| 场景 | 镜像 | 内容 |
|---|---|---|
| `mem-suite-2` | shell smp=2 | 18 项内存、rmap/revoke、swap、配额和策略控制面测试 |
| `policy-suite-2` | shell smp=2 | Rust 执行器 seq/mixed/swap/lease 和 llama2 基线与策略版 |
| `smp8-stress` | shell smp=8 | 8 核 `swap-thread`、`revoke-stress`、`seq` |

同时恢复了父仓 `scripts/alien/boot-k3-board.py`，增加 `--post-marker`
参数，测试套件完成后立即退出等待，不再依赖固定等待时间。

执行命令：

```bash
./alien-isolation/scripts/test-k3-board.py --build shell-1
./alien-isolation/scripts/test-k3-board.py --no-build mem-suite-2
./alien-isolation/scripts/test-k3-board.py --no-build policy-suite-2
./alien-isolation/scripts/test-k3-board.py --no-build smp8-stress
./alien-isolation/scripts/test-k3-board.py --no-build storage-read
```

## 3. 场景结果

| 场景 | 结果 | 说明 |
|---|---|---|
| `shell-1` | 通过 | 1 核镜像构建后启动到 shell |
| `shell-2` | 通过 | 更新 virtmem/swap 后启动到 shell |
| `shell-8` | 通过 | 首次 `EQOS_DMA_MODE_SWR` 失败，重试通过 |
| `storage-read` | 通过 | 首次上传超时，重试读到 `K3_SD_READ=alien k3 sd mount ok` |
| `mem-suite-2` | 通过 | 首次通过，18 项全部 `rc=0` |
| `policy-suite-2` | 通过 | 首次上传 401，重试后全部通过 |
| `smp8-stress` | 通过 | 首次通过，8 核压力无 panic、无数据错误 |

`mem-suite-2` 关键输出：

```text
C_PAGECACHE_DONE rc=0
C_REVOKE_DONE rc=0
C_SWAP_OK pages=8 rounds=2
C_SWAPD_OK pages=8 objects_before=0
C_SWAPTHREAD_OK pages=64 rounds=20 busy=0
C_SWAPQ_OK slots=256 pages=264
C_SWAPL_DONE rc=0
C_RMAP_FORK_DONE rc=0 before=1 after=1
C_FRAMEQ_OK total=8280852 available=8136904 reserved=8192 huge=16959184896 over_domain=6783673958 after=8136896
C_MADV_OK before=1 after=0 pages=1529/1528/1529 data=aa
C_PREFETCH_OK pages=1544/1544 prefetch=0/1 loads=0/0 hits=0/1 data=a
C_RSTRESS_OK pages=16 rounds=40 readers=2 base=0 stale=0 stale_global=0
C_VMPOLICY_OK frame_total=2070213 domain_pages=28 passes=2
C_POLICY_ABI_OK epoch=2 regions=0
C_OBS_OK file_region=31 file_resident=4 anon=8 faults=1 invalidates=1 create=1 invalidate_offset=2 sink=0
C_POLICY_PREFETCH_OK region=33 pages=29 prefetch=1/30 loads=0/29 hits=1/1 data=190
C_POLICY_SUB_OK first_faults=1 seq_run=1 expiries=2 stale_faults=0 new_faults=1 sink=104
C_POLICY_SWAP_OK a_resident=2048 b_resident=2048 b_swapped=64 data=0
```

`policy-suite-2` 关键输出：

```text
C_POLICY_EXEC_SEQ_OK baseline_prefetch=0 prefetch=0->252 faults=26 upgrades=1 downgrades=0 accepted=1 rejected=0 expired=0
C_POLICY_EXEC_MIXED_OK seq1=128 random=16 seq2=125 faults=56 upgrades=3 downgrades=2 accepted=3 rejected=0
C_POLICY_EXEC_SWAP_OK hot_resident=2048 cold_swapped=192 swap_in=106 swap_out=172 resident_submits=1 accepted=1 rejected=0
C_POLICY_EXEC_LEASE_OK expiries=1 prefetch_before=871 prefetch_after=871
Once upon a time, there was a little girl named Lily. She loved to play outside in the park. One
achieved tok/s: 2214.285714
C_POLICY_EXEC_LLAMA_OK prefetch=871->879 faults=7 upgrades=1 accepted=1 rejected=0 events=2257
```

llama2 基线和策略版输出一致，两次 `tok/s` 均为 2214.285714。日志中串口
偶发字符损坏，套件结果行输出两份以降低误判概率。

`smp8-stress` 关键输出：

```text
C_SWAPTHREAD_OK pages=64 rounds=20 busy=0
C_RSTRESS_OK pages=16 rounds=40 readers=2 base=0 stale=0 stale_global=0
C_POLICY_EXEC_SEQ_OK baseline_prefetch=0 prefetch=0->252 faults=40 upgrades=1 downgrades=0 accepted=1 rejected=0 expired=0
```

## 4. 日志

日志位于 `alien-isolation/logs/tests/`：

```text
20261222-220035-proj59-shell-1-shell-a1.log
20261222-210959-proj59-shell-2-shell-a1.log
20261222-213506-proj59-shell-8-shell-a2.log
20261222-215607-proj59-storage-read-storage-a2.log
20261222-213200-proj59-mem-suite-2-memory-a1.log
20261222-213251-proj59-policy-suite-2-policy-a2.log
20261222-213421-proj59-smp8-stress-stress-a1.log
```

## 5. 限制与遗留问题

- 板端测试文件位于 initramfs，内存测试验证的是 VFS 页缓存和 ramfs 上的
  文件映射。SD/FAT 只通过 `storage-read` 验证读取，没有在 SD 上运行
  llama2 或文件写缺页压力。
- swap 后端仍是 256 个 slot 的 RAM 后端，板端验证的是换出、换入、slot
  配额和策略驻留，不代表真实块设备交换。
- K3 固件为 OpenSBI `k3-br-v1.0.0`。板端 2/8 核 `revoke-stress` 和
  `swap-thread` 通过，`tlb_failures` 为 0，但 RFENCE 是否在返回前等待
  所有目标 hart 完成没有直接确认，记录在
  [`memory-object-known-issues.md`](../plan/memory-object-known-issues.md)
  的 `REVOKE-11`。
- 关闭 `/dev/vmpolicy` 或执行器进程退出不会立即清除执行器注册，下一次
  `SETUP` 需要等待租约过期。板端套件在多个执行器用例之间等待 6 秒。
- 板卡会话和服务端偶发 `EQOS_DMA_MODE_SWR`、上传超时和 401，测试脚本
  依赖重试。
