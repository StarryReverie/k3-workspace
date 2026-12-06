# llama2.c on AlienOS

日期：2026-12-06
状态：QEMU 2 核跑通；文件 mmap 为只读、按需映射

## 1. 结论

AlienOS 现在可以运行静态 musl 的 C 程序，并用只读文件 `mmap` 加载
llama2.c 的 checkpoint。TinyStories 260K 在 QEMU 上完成生成，输出连贯：

```text
Once upon a time, there was a
achieved tok/s: 233.333333
```

`achieved tok/s` 的绝对值只反映 QEMU 的软件计时，不作为性能结论。

## 2. 构建与运行

C 程序由 `alien-isolation/user/capps/Makefile` 构建，工具链来自 dev shell
的 `riscv64-linux-musl-gcc`，全部静态链接：

```sh
nix develop -c make -C alien-isolation/user/capps OUT=build/capps
```

`build-qemu.sh` 已接入这条构建路径，并把 `hello`、`llama2`、可选的
`model.bin` 与 `tok512.bin` 放进 FAT 根目录。模型文件不纳入版本库，放在
`alien-isolation/user/capps/models/` 即可被自动打包。

运行：

```sh
/tests/llama2 /tests/model.bin -z /tests/tok512.bin -n 8 -i Once
```

## 3. 内核改动

### 3.1 只读文件映射

`do_mmap` 以前无论是否传入 fd，都会分配匿名页框并一次性映射全部页。现在：

- 带 fd 的映射只登记 `MMapRegion`，不分配页框；
- 缺页时 `do_load_page_fault` 计算文件偏移，通过 `ShimFile::read_at`
  读入一页，映射为单页 `VmArea`；
- 文件尾不足一页的部分补零；
- 映射仍按 `prot` 设置权限，当前只验证 `PROT_READ`。

读文件前会释放 `mmap` 锁，避免在缺页路径上持自旋锁睡眠。代价是同一页
并发缺页时可能重复读取，后续由页缓存和页状态去重解决。

### 3.2 匿名页清零

`MAP_ANONYMOUS` 的页框来自空闲页分配器，可能残留上一个所有者的数据。
`do_mmap` 现在在映射前清零，满足匿名映射的零填充语义。

### 3.3 C 程序构建

新增 `user/capps/`：

| 文件 | 内容 |
|---|---|
| `hello.c` | 静态 musl 冒烟测试：时钟、堆、`stat`、`open/read`、匿名页清零 |
| `llama2/run.c` | 上游 llama2.c，提交 `350e04fe`，MIT |
| `Makefile` | 交叉编译，`-static`，llama2 目标放宽 C23 之前的隐式声明 |

## 4. 已验证

- 静态 musl ELF 的加载、auxv、TLS、堆扩展；
- `clock_gettime(CLOCK_MONOTONIC)`、`stat`、`open/read`；
- 1 MiB `calloc` 返回全零；
- 文件 `mmap(MAP_PRIVATE, PROT_READ)` 按需取页，权重读取正确；
- llama2.c 260K 模型生成连贯文本并正常退出。

## 5. 限制

- 文件映射只支持只读 `MAP_PRIVATE`；`MAP_SHARED`、写入、COW 未实现。
- 缺页路径直接读 VFS，没有接入 `cache_blk` 的页缓存，也没有同页去重。
- `do_munmap` 仍按映射起点调用 `VmSpace::unmap`，对“逐页懒映射”的
  文件区域不完整；llama2.c 在退出时由地址空间整体回收，暂未触发。
- 指令缺页仍按未处理异常 panic；只读数据映射不受影响。
- 没有反向映射，缓存淘汰无法取消用户映射。
- QEMU 的 `tok/s` 不可作为性能数据，需在板端重新测量。

## 6. 下一步

1. 把缺页取页接入页缓存，增加同页 `Loading/Ready` 状态与等待者去重。
2. 实现 `madvise(WILLNEED/DONTNEED)`，为预取策略提供标准入口。
3. 补全 `munmap` 对懒映射页的回收。
4. 在 K3 板端跑同一二进制，测量真实加载时间与吞吐。
5. 用 stories15M 验证更大的映射与更明显的缺页开销。
