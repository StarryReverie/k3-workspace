# 阶段 0：基线与观测

适用硬件：QEMU `virt`，riscv64，1、2、8 个 hart
适用系统：AlienOS `isolation`
适用工具：`nightly-2024-10-25`、QEMU 9 及以上
记录时间：2026-12-11
相关文档：[`../plan/memory-object-implementation-order.md`](../plan/memory-object-implementation-order.md)、
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)、
[`llama2-c.md`](llama2-c.md)、
[`../plan/pagecache-known-issues.md`](../plan/pagecache-known-issues.md)

本文记录内存对象计划的阶段 0：只增加观测，不改变缺页、回收和缺页语义。
rmap、revoke 和 swap 尚未实现，对应计数暂时保持为零。

## 1. 改动

### 1.1 页缓存计数

`PageCacheStats` 增加四个字段：

| 字段 | 含义 |
|---|---|
| `map_refs` | 活跃页与退休页的 `map_refs` 总和 |
| `ready` | 就绪页数 |
| `failed` | 加载失败页数 |
| `retired` | 已移出 `pages`、仍有映射的页数 |

`/proc/pagecache` 从 12 行扩到 16 行，固定宽度不变。

### 1.2 全局帧计数

`base/mem` 在初始化时记录总帧数，在 `alloc_frames`、`free_frames`、
`alloc_frame_trackers` 和 `FrameTracker::drop` 中维护已用帧数。TCB 通过
`CoreFunction::frame_stats` 暴露给域，`/proc/meminfo` 改为动态内容：

```text
MemTotal                             2028796
MemFree                              1897280
MemUsed                               131516
PageSize                                   4
```

单位是 KiB，`PageSize` 是 KiB。

### 1.3 按域帧计数

`DomainResource` 已经按域记录 `sys_alloc_pages` 分配的页区间，新增
`pages(domain_id)` 汇总。TCB 通过 `CoreFunction::domain_pages` 暴露；
domainfs 的 `/domain/domains/<name>` 增加一行：

```text
Pages: 17952
```

这个数字包含域堆和该域分配的页缓存帧，不区分用途。

## 2. 验证

构建与场景：

```sh
./scripts/test-qemu.py --build baseline pagecache pagecache-gen
./scripts/test-qemu.py --build smp-1
./scripts/test-qemu.py --build smp-8
```

结果：

```text
PASS smp-1
PASS baseline
PASS smp-8
PASS pagecache
PASS pagecache-gen
PASS proj59 qemu: 5 scenarios
```

`pagecache` 场景在原有 `/proc/pagecache` 检查之外，增加两项：

- `/proc/meminfo` 的 `MemTotal` 为非零数字；
- `/domain/domains/vfs` 的 `Pages` 为非零数字。

启动后的页缓存快照：

```text
pages                                   1370
mapped                                     0
map_refs                                   0
loading                                    0
ready                                   1370
failed                                     0
retired                                    0
resident_kib                            5480
hits                                    4104
misses                                  1370
evictions                                  0
invalidations                              0
prefetch_pages                             0
prefetch_loads                             0
prefetch_hits                              0
prefetch_skips                             0
```

日志：
`logs/tests/20261211-095845-proj59-pagecache.log`、
`logs/tests/20261211-100045-proj59-pagecache.log`。

llama2.c 的生成结果沿用 [`llama2-c.md`](llama2-c.md) 的 QEMU 记录，本阶段
另外跑了一次确认没有回归：

```text
/tests/llama2 /tests/model.bin -z /tests/tok512.bin -n 8 -i Once
Once upon a time, there was a
achieved tok/s: 225.806452
```

这个数字只反映 QEMU 的软件计时，不作为性能结论。冷/热 cache 加载时间
和缺页次数没有单独测量；统计改动不影响缺页路径。

## 3. 限制

暂不修复的问题统一记录在
[`../plan/memory-object-known-issues.md`](../plan/memory-object-known-issues.md)。

- `map_refs`、`retired` 在 rmap/revoke 落地前保持为零，不能用来判断回收
  正确性。
- 按域页数只统计 TCB 记账的页，内核页表页、域镜像和未经过
  `sys_alloc_pages` 的帧不计入。
- 帧计数是全局值，没有按文件页、swap 页和页表页拆分；swap 页在 virtmem
  落地后再补分类计数。
- `MemTotal` 是帧分配器管理的页，不含内核镜像和内核堆；bitmap 分配器自用
  的页不计入 `MemUsed`，`MemFree` 略高于实际可分配量。
