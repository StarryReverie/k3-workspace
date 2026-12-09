# 虚拟内存对象模型与 virtmem 域设计

> 状态：设计讨论稿  
> 范围：AlienOS isolation 分支的内存对象、页缓存、映射管理与一致性模型  
> 相关：`design.md`、`docs/agents/alien-isolation/architecture/README.md`、`docs/agents/alien-isolation/plan/vfs-page-cache.md`

## 0. 结论摘要

1. **swap 不是 cache**。swap 是匿名页的后备存储；文件页缓存才是 cache。
2. **“页缓存”只应指文件页缓存**。同时管理文件对象和交换对象的上层应叫 **内存对象管理器** 或 **页生命周期管理器**。
3. **VFS 参与页面管理的原因是文件页缓存和 `read()`/mmap 共用，不是因为匿名换出。**
4. **页表、VMA、缺页处理继续留在 task 域。** 不把 `VmSpace`/页表搬到 virtmem，避免触及 `copy_to_user`、futex、trap 等热路径。
5. **rmap 也放在 task 域。** task 已经拥有所有地址空间和页表，在 task 内维护全局 rmap 最直接；virtmem 不再维护 rmap。
6. **virtmem 的职责收窄**：swap 对象页缓存、对象页生命周期、策略、配额、回收决策；文件页缓存和文件页生命周期仍归 VFS。
7. **`read()` 留在 VFS**：VFS 是文件页缓存的所有者和 read 路径；task 的文件缺页直接向 VFS 取页，不经过 virtmem。
8. **接受环**：VFS ↔ task、virtmem ↔ task 的调用环被接受；用显式锁规则和两阶段状态机管理，而不是追求结构无环。
9. **snapshot 语义是错误的**，不能作为 retire 的兜底。旧 PTE 必须被撤销或改指向，不能继续指向一个 VFS 不再更新的旧页。
10. **revoke 简化为：owner → `task.revoke` → task 查全局 rmap、撤 PTE、TLB、drop 引用 → owner 等 `map_refs == 0`。**
11. **核心不变量**：对每个 `(object, page_index)`，最多只有一个“当前”页缓存页；旧页仍被 PTE 映射时，该区间不是“无缓存”，不能在未撤销/改写 PTE 的情况下分配新页。

## 1. 概念与术语

### 1.1 层次模型

| 概念 | 本质 | 是否在页表中 | 后备 |
|---|---|---|---|
| 物理页帧 PFN | 4 KiB 物理内存 | 不一定 | 无 |
| 虚拟页 | 进程 VA 的一段 | present 时有 PTE | 无 |
| VMA / 映射 | VA 区间 + 对象 + 偏移 + 权限 | 是（通过 PTE） | 无 |
| 内存对象 | 映射的后备对象：文件 / 交换 / 匿名 | 否 | 文件 / swap |
| 对象页 | 内存对象中的一页 | 否 | 同对象 |
| 文件页缓存页 | 物理帧 + `(inode, offset)` | 可选 | 文件 |
| 匿名页 | 物理帧 + 匿名 VMA/offset | present 时有 PTE | 可选 swap |
| 交换对象 / 交换区 | 匿名页的后备存储 | 否 | 磁盘 |
| 交换槽 | 交换区中的一块 | 换出后 PTE 存 swap entry | 磁盘 |
| 块缓存页 | 内存中的块数据 | 否 | 块设备 |
| 页表页 | 存放 PTE 的物理页 | 否（被 MMU 引用） | 无 |

关键关系：

```text
PTE:        VA ──→ PFN            （present）
                └→ swap entry     （non-present，匿名页换出）

page cache: (inode, offset) ──→ PFN
anon:       (anon_vma, offset) ──→ PFN，可选绑定 swap slot
block cache: block id ──→ 内存页
```

同一个 PFN 可以同时是文件页缓存页并被多个 PTE 映射，也可以只被缓存、完全没有页表项。页缓存是所有者，PTE 只是视图。

### 1.2 cache 与 backing store

- **cache**：可丢弃、可重建；权威数据在别处。
- **backing store**：数据可能只在这里，丢了就错。

因此：

- 文件页缓存是 cache；
- 交换区是 backing store；
- Linux 的 swap cache 是换入/换出过程中的临时页缓存，不是 swap 区本身。

### 1.3 推荐术语

| 术语 | 用法 |
|---|---|
| 内存对象 | 文件对象 / 交换对象 / 匿名对象的统称 |
| 对象页 | 内存对象中的一页 |
| VMA / 映射 | VA 到内存对象的绑定 |
| 文件页缓存 | 只指 VFS 的文件数据缓存 |
| 块缓存 | `cache_blk` 的块级缓存 |
| 交换对象 / 交换区 | 匿名页的后备存储，不叫缓存 |
| 页生命周期 | 加载、驻留、脏、写回、换出、回收 |
| 内存对象管理器 | 统一管理对象页生命周期的层；本设计由 VFS（文件）+ virtmem（swap）分担 |

### 1.4 `design.md` 的术语问题

`design.md` 写“文件页和交换页共用一套页缓存和状态机”。按经典术语，这是把 cache 和 backing store 混在一起。建议改为：

> 文件对象和交换对象共用一套**对象页生命周期管理**；文件页缓存仍归文件对象所有。

## 2. AlienOS 现状

### 2.1 地址空间与页表

- **TCB**：`KERNEL_SPACE`，映射内核 text/rodata/data/bss、RAM 恒等映射、设备 MMIO、trampoline、任务内核栈。
- **域**：运行在同一个内核地址空间，S-mode；域之间没有 MMU 隔离，隔离靠接口、类型和代理边界。
- **用户进程**：task 域为每个 `Task` 持有 `VmSpace`，映射 ELF、用户栈、trap context、trampoline；trap 时 trampoline 切回内核 `satp`。
- **页表页**：由 TCB 全局帧分配器分配。

相关代码：

- `base/mem/src/vmm.rs`
- `kernel/src/domain_loader/loader.rs`
- `kernel/src/trap/mod.rs`
- `kernel/src/trap/trampoline.asm`
- `domains/common/task/task/src/task.rs`
- `domains/common/task/task/src/elf.rs`

### 2.2 物理页与域内存

- TCB：`base/mem/src/frame.rs`，默认 bitmap 分配器，`FrameTracker` RAII。
- 域通过 `corelib::alloc_raw_pages` → `sys_alloc_pages(domain_id, n)` → TCB。
- `DOMAIN_RESOURCE` 按域记账，用于清理，不是配额。
- 内核堆：64 MiB talc；共享堆 `DBox/DVec` 也走内核堆。
- 域堆：每域 buddy，向 TCB 要页，释放只回自己的 buddy，不还 TCB。

### 2.3 用户进程内存

- `brk`：立即分配并映射。
- 匿名 `mmap`：一次性分配全部帧并常驻，没有按需缺页、没有 swap。
- 文件 `mmap`：懒加载，缺页 → task 域 → VFS `get_page` → `CachedPageRef` → PTE。
- `CachedPageRef::drop` → VFS `put_page`。
- task 域已经拥有所有 `Task` 和地址空间；`GLOBAL_TASK_MANAGER` 可用来做全局 rmap。

相关代码：

- `domains/common/task/task/src/syscall/mmap.rs`
- `domains/common/task/task/src/task.rs`
- `domains/common/task/task/src/processor.rs`
- `domains/common/task/task/src/vfs_shim.rs`

### 2.4 VFS 文件页缓存与块缓存

VFS `page_cache.rs`：

- 键：`PageKey { fs, inode } + page_idx`
- 状态：`Loading / Ready / Failed`
- 上限：`MAX_CACHED_PAGES = 8192`（32 MiB）
- 淘汰：只淘汰 `Ready && map_refs == 0`，已映射页钉住
- 文件页始终干净；写文件后 invalidate
- `retired` 表按 `(key, idx, generation)` 存放已退役但仍有映射的页
- `get_or_load` 只检查 `pages`，不检查 `retired`
- `invalidate` 只扫描 `pages`，不扫描 `retired`

`cache_blk`：

- 独立块缓存，4 KiB 页，LRU + dirty 列表
- 上限：`MAX_BLOCK_CACHE_FRAMES = 1024 * 4 * 4 = 16384`（64 MiB）
- 页数据用 `DVec`（内核共享堆）
- 文件数据路径通过 fatfs `read_page` → `read_uncached` 绕过块缓存

相关代码：

- `domains/common/vfs/vfs/src/page_cache.rs`
- `domains/common/vfs/vfs/src/lib.rs`
- `domains/drivers/cache_blk/cache_blk/src/lib.rs`
- `rvfs-ref/fat-vfs-ref/src/inode/file.rs`

### 2.5 现状结论

- `read()` 和 mmap 共用 VFS 文件页缓存，这是标准 page cache 行为。
- 块缓存与页缓存分离，没有混用。
- 缺少：反向映射、匿名 swap、脏文件页写回、全局配额、策略接口。
- 已映射页不能回收；匿名页不能换出。
- 文件写路径是“直接写文件 + invalidate”，不是“更新页缓存”。

## 3. 为什么 VFS 参与页面管理

不是因为是 swap，而是因为：

1. `read()` 和 mmap 必须共用同一份文件页；
2. 文件页 miss 需要 inode、偏移、extent、EOF 等文件语义；
3. VFS 持有文件页缓存的帧（帧仍由 TCB 分配）。

准确表述：

> **TCB 是物理页分配器；VFS 是文件页缓存的所有者和 read 路径；task 是页表与 rmap 的所有者。**

## 4. 目标架构：轻量 virtmem

### 4.1 决策：页表不搬

不把 `VmSpace`/VMA/页表搬到 virtmem。原因：

- `copy_to_user`/`copy_from_user` 在 syscall 路径上高频使用；
- futex 需要原子读取用户内存；
- trap return 需要 `satp` 和 trap frame 物理地址；
- 移动这些会把热路径变成跨域调用，收益不足以抵消复杂度和性能风险。

因此：

| 组件 | 职责 |
|---|---|
| TCB | 全局帧分配、页表根、TLB shootdown、全局硬配额 |
| **task 域** | VMA、用户页表、ELF/栈/brk、缺页入口、**全局 rmap**、PTE 撤销、TLB |
| **virtmem 域** | **swap 对象页缓存**、对象页生命周期、策略、配额预算、回收决策 |
| VFS 域 | 命名空间、文件对象、**文件页缓存**、`read()`/`write()` 路径、失效通知 |
| swap 组件 | 交换对象读页/写页 |
| 策略执行器 | 预取、驻留、回收、换出决策 |

边界：

- 文件缺页：task → VFS，不经过 virtmem。
- swap 缺页：task → virtmem。
- 文件页 revoke：VFS → task。
- swap 页 revoke：virtmem → task。
- `read()`：VFS。
- rmap：task。
- 页缓存 `map_refs`/`put_page`：VFS（文件）或 virtmem（swap）。

### 4.2 数据流

```text
read:
  syscall -> VFS.read -> 文件页缓存 -> fs -> blk
  （不经过 virtmem）

文件缺页:
  task -> VFS.get_page -> 文件页缓存 -> fs -> blk
  -> task 安装 PTE
  -> task 记录 rmap

swap 缺页:
  task -> virtmem.get_swap_page -> swap 后端
  -> task 安装 PTE
  -> task 记录 rmap

文件页 revoke:
  VFS -> task.revoke(file_object, idx, gen)
  -> task 查 rmap、撤 PTE、TLB、drop CachedPageRef
  -> VFS.put_page
  -> VFS 等 map_refs == 0 后释放

swap 页 revoke:
  virtmem -> task.revoke(swap_object, idx, gen)
  -> task 查 rmap、撤 PTE、TLB、drop CachedPageRef
  -> virtmem.put_page
  -> virtmem 等 map_refs == 0 后释放
```

### 4.3 接口草案

task 新增：

```rust
// 由页缓存 owner 调用；批量撤销某个对象页范围的映射
fn revoke_pages(object: ObjectKey, start_idx: u64, count: u64, generation: u64)
    -> AlienResult<u64>;
```

task 内部维护：

```rust
struct Mapping {
    space_id: u64,   // 每个 VmSpace 一个稳定 id；CLONE_VM 共享
    va: usize,
    generation: u64,
}

rmap: BTreeMap<(ObjectKey, u64), Vec<Mapping>>
```

VFS 新增/修改：

- `get_page` / `put_page` 保持；
- `invalidate` 在移除映射页后调用 `task.revoke_pages`；
- `get_or_load` 检查 `retired`/`revoking`。

virtmem 新增：

- swap 对象页的 `get_page` / `put_page` / `try_evict`；
- 回收决策：选择受害者后调用 `task.revoke_pages`，再释放/写回；
- 策略槽位和配额。

### 4.4 状态与职责

- VFS 文件页缓存：`Loading / Ready / Failed / Retired / Revoking`。
- task：每个 `VmSpace` 的 PTE；全局 rmap；不持有页缓存数据。
- virtmem：swap 对象页状态 `Absent / Loading / Ready / Dirty / Writeback`；策略/配额。
- “统一”落在**内存对象接口**和**策略接口**，不强行统一成一个 `PageState`。

### 4.5 循环引用与锁规则（显式接受）

本设计**不追求 peer domain 无环**，接受以下环：

- `VFS -> task.revoke` 和 `task -> VFS.get_page/put_page`；
- `virtmem -> task.revoke` 和 `task -> virtmem.get_swap_page/put_page`；
- 如策略/配额需要，VFS ↔ virtmem 也可能存在调用环。

处理方式：

1. **强引用环**：域是单例，容器持有 proxy，只替换不销毁；`replace()` 走 RCU/write lock。强引用环不会 use-after-free，但会增加资源统计和热替换复杂度；不再新增无必要的环。
2. **同步调用环**：所有跨域调用遵守“**调用前释放本地锁，返回后再加锁**”。
3. **两阶段状态机**：`Retired / Revoking`、`Loading / Ready` 等状态在释放锁前设置，跨域调用返回后收尾。
4. **不在同一调用栈里递归重入**：revoke 期间不触发新的 invalidate；缺页碰到 `Revoking` 等待或重试。
5. **热替换 barrier**：VFS/virtmem 替换前等待在途 revoke；替换期间不允许新的 revoke 进入。

### 4.6 task 的改动范围

因为页表/VMA/ELF/UserStack/copy/futex 都留在 task，改动比“全搬地址空间”小很多，预计约 **15–25%** 的 task 代码：

- 新增全局 rmap，并在文件/swap 缺页、`munmap`、`madvise(DONTNEED)`、`exit`、`execve`、`clone` 时维护；
- 新增 `revoke_pages` 接口：查 rmap、清 PTE、TLB、收集并 drop `CachedPageRef`；
- `do_load_page_fault` 的 swap 分支改为向 virtmem 取页；
- `mmap` 匿名分支在启用 swap 后改为按需缺页/注册对象；
- `CachedPageRef` 的键从 `PageKey` 扩展为 `ObjectKey`，以便 swap 页也能 drop 到 virtmem；
- `copy_to_user`/`copy_from_user`/futex/trap 路径基本不变。

不搬：

- `VmSpace`、`VmArea`、`UserStack`、ELF 装载；
- `brk`/`mmap`/`munmap`/`mprotect` 的地址空间管理；
- trap frame、satp、用户内存 copy。

### 4.7 复杂度

- 主要复杂度：全局 rmap 维护、TLB shootdown、revoke 状态机。
- 比“全搬地址空间”少：热路径跨域调用、trap/copy/futex 改动、ELF/UserStack 迁移。
- 文件页 revoke 直接从 VFS 到 task，不经过 virtmem；virtmem 只处理 swap 和策略。

## 5. 一致性模型

### 5.1 retire / revoke / free

| 动作 | 含义 | 是否要同步页表 |
|---|---|---|
| invalidate | 内容不再代表文件 | 取决于语义，通常要 |
| retire | 从缓存索引移除，帧保留到映射释放 | 仅生命周期安全，不保证一致性 |
| revoke | 撤销所有 PTE，使旧页不再可见 | 是 |
| free | 帧还给分配器 | 必须先撤销/改写 PTE |

本设计选择 **retire + revoke**：retire 保证生命周期安全，revoke 保证一致性。

### 5.2 引用计数

```text
frame 引用 = cache_ref + map_refs + transient_refs
只有引用为 0 才 free
```

`map_refs + generation` 保证 retire 不悬垂；`revoke` 保证旧映射被撤销。

### 5.3 present PTE 与懒加载的边界

- 页缓存变可用、PTE 不存在：懒加载成立。
- 页缓存被替换、PTE 已存在：**不会缺页，懒加载无效**。
- 因此 present PTE 必须被主动撤销；这就是 revoke 存在的原因。

### 5.4 snapshot 语义是错误的

不能采用“旧映射看旧页、新访问看新页”的 snapshot 语义。原因：

- 同一个文件区间出现两个版本；
- 页缓存 owner 不再更新旧页；
- 对共享映射、truncate、并发写入都是错的。

### 5.5 核心不变量

> 对每个 `(object, page_index)`，最多只有一个“当前”页缓存页。  
> 如果旧页 P 仍被 PTE 映射，该区间不是“无缓存”，而是“有一个已退役但仍有映射的旧页”。  
> 在旧映射被撤销之前，不能分配新的“当前”页 P'。

### 5.6 选定的 revoke 协议

```text
owner（VFS/virtmem）:
  1. 加页缓存锁：
       把页从 pages 移到 retired，标 Revoking
       收集 (object, idx, generation)
     解锁
  2. task.revoke_pages(batch)        // 不持锁
  3. 加页缓存锁：
       map_refs == 0 的页释放，删除 retired
     解锁

task:
  1. 加 rmap 锁，找到所有映射（按 space_id 分组）
  2. 释放 rmap 锁
  3. 对每个 address space：
       加 address_space 锁，清 PTE，收集 CachedPageRef
       释放 address_space 锁
       TLB shootdown
       drop CachedPageRef -> owner.put_page
  4. 返回

owner.put_page:
  map_refs -= 1
  if map_refs == 0:
       if retired/revoking: 释放，唤醒等待者
```

关键点：

- revoke **只 unmap，不 remap**；下一次缺页自然加载新页。
- 不持页缓存锁调用 task；不持 address_space 锁 drop 引用。
- `get_or_load` 必须检查 `retired/revoking`：旧页仍映射时不能分配新页。
- `generation` 用于区分新旧页；同区间在旧页映射期间禁止新页，因此正常情况下不会新旧并存。

### 5.7 页缓存状态

```text
pages:     当前页，可被 get_page
retired:   已移出 lookup，但 map_refs > 0
revoking:  retired 中正在等待 task 撤销映射的页
```

`get_or_load`：

```text
if pages 有: 复用
else if retired 有 (object, idx) 且 map_refs > 0:
    触发/等待 revoke；不分配新页
else:
    分配新页
```

### 5.8 task 的全局 rmap

一个文件页可能被多个进程/地址空间映射，所以 rmap 必须是**全局的**：

```rust
rmap: BTreeMap<(ObjectKey, u64), Vec<Mapping>>
```

维护点：

- 文件缺页、swap 缺页映射成功：插入；
- `munmap` / `madvise(DONTNEED)`：删除；
- `exit` / `execve`：清掉该 `space_id` 的所有条目；
- `clone(CLONE_VM)`：共享 `space_id` 和 rmap；
- `clone` 非 CLONE_VM：新 `space_id`，复制页表时建立新 rmap 条目；
- `mprotect`：不改；
- `mremap`：当前未实现，实现时更新 va。

### 5.9 write 路径

- 当前 AlienOS 的 `vfs_write` 是“直接写文件 + invalidate”，不是写页缓存。
- 本设计保持该路径：写文件 → invalidate → `task.revoke_pages` → 下一次缺页加载新页。
- 不在本阶段实现可写文件页缓存（write-through + dirty/writeback）。
- 如果以后要支持共享可写映射，再考虑写穿透页缓存。

### 5.10 truncate 与共享映射

- truncate 超出新 EOF：必须 revoke PTE，并在缺页时返回 SIGBUS/EFAULT。
- 共享可写映射：必须看到同一页；当前不支持，后续用写穿透或 revoke/remap。
- 私有只读映射：也走 revoke，保持 coherent。

### 5.11 当前代码的具体缺陷

1. `get_or_load` 只检查 `pages`，不检查 `retired`，可能在旧页仍映射时插入新页。
2. `invalidate` 只扫描 `pages`，不扫描 `retired`，后续 write/truncate 找不到已退役页。
3. `vfs_write` 写文件后 invalidate，但已映射页只是 retire，没有 revoke，导致旧 PTE 指向 VFS 不再更新的旧页。
4. 缺少 rmap，无法找到映射 P 的 PTE。
5. 缺少 TLB shootdown（当前只有本地 `sfence_vma_all`）。

## 6. 建议实现顺序

1. **task 全局 rmap**
   - 给每个 `VmSpace` 分配 `space_id`；
   - 文件缺页时注册映射；
   - `munmap`/`madvise(DONTNEED)`/`exit`/`execve`/`clone` 时维护；
   - 先只做注册/注销和查询，不改变行为。

2. **task.revoke_pages**
   - 查 rmap、清 PTE、TLB、收集并 drop `CachedPageRef`；
   - 两阶段锁规则；
   - 单核先验证，再做 SMP TLB shootdown。

3. **VFS 页缓存改造**
   - `get_or_load` 检查 `retired/revoking`；
   - `invalidate` 同时扫描 `pages` 和 `retired`；
   - 对映射页调用 `task.revoke_pages`；
   - 等 `map_refs == 0` 后释放；
   - 回归 `pagecache-known-issues`、llama2.c 260K。

4. **swap 对象与 virtmem**
   - 新增 swap 对象页缓存；
   - 匿名大块 `mmap` 改为按需缺页；
   - swap 缺页：task → virtmem；
   - swap revoke：virtmem → task.revoke_pages；
   - 交换后端先做交换文件，再做裸块。

5. **策略 ABI 与执行器**
   - 事件、计划、`task.revoke` 触发回收；
   - 默认行为：文件缺页 task→VFS，swap 缺页 task→virtmem；
   - 执行器失效后回默认行为。

## 7. 待定决策

1. 文件写路径：保持“写文件 + invalidate + revoke”，还是后续做写穿透页缓存。
2. swap 后端：交换文件（走 VFS） vs 裸块设备。
3. 配额执行点：TCB 硬上限 + virtmem/VFS 异步预算，还是每次分配查询。
4. 策略事件聚合：task/virtmem/VFS 分别上报，还是中立队列汇总。
5. `space_id` 的分配和生命周期：每个 `VmSpace` 一个 id，CLONE_VM 共享。
6. TLB shootdown 实现：SBI remote fence 还是 IPI。
7. virtmem 的范围：只做 swap + 策略，还是也参与文件页的回收决策。
8. 热替换 barrier：VFS/virtmem 替换时如何等待在途 revoke。

## 8. 验收要点

- 旧 PTE 不会指向已释放帧（无悬垂）。
- 同一 `(object, page_idx)` 不会同时存在两个“当前”页。
- `retired/revoking` 页能被后续 invalidate/write 找到并处理。
- 回收已映射页时，PTE 撤销 + TLB 生效。
- `read()` 与 mmap 始终看到同一份文件页数据。
- truncate 后超出 EOF 的访问失败，而不是读旧页。
- rmap 在 fork/clone/munmap/exit/execve 后保持一致。
- 并发 write/mmap/fault/truncate 下无死锁。
- 策略执行器失效后回默认行为。

## 附录 A：代码落点

| 机制 | 位置 |
|---|---|
| 全局帧分配 | `base/mem/src/frame.rs` |
| 内核页表 | `base/mem/src/vmm.rs` |
| 域装载映射 | `kernel/src/domain_loader/loader.rs`、`base/mem/src/vmm.rs` |
| 域页记账/清理 | `domain-lib/domain_manager/src/resource.rs` |
| 内核堆 | `base/mem/src/lib.rs` |
| 域堆 | `domain-lib/malloc/src/lib.rs` |
| 共享堆 | `domain-lib/domain_manager/src/sheap.rs` |
| Task 与全局任务表 | `domains/common/task/task/src/task.rs`、`processor.rs` |
| 用户地址空间/页表 | `domains/common/task/task/src/task.rs`、`elf.rs` |
| 用户缺页 | `domains/common/task/task/src/syscall/mmap.rs` |
| VFS 文件页缓存 | `domains/common/vfs/vfs/src/page_cache.rs` |
| VFS 读写/失效 | `domains/common/vfs/vfs/src/lib.rs` |
| 块缓存 | `domains/drivers/cache_blk/cache_blk/src/lib.rs` |
| 文件数据页读取 | `rvfs-ref/fat-vfs-ref/src/inode/file.rs` |
| trap 与 satp 切换 | `kernel/src/trap/mod.rs`、`trampoline.asm` |

## 附录 B：与 `design.md` 的关系

- `design.md` 的“内核负责页表、页缓存、回收和写回”是逻辑描述，没有指定具体域。
- 本设计保留页表在 task，文件页缓存在 VFS；virtmem 只承担 swap 对象页、策略、配额和回收决策。
- `design.md` 的“文件页和交换页共用一套页缓存”在本设计中改为“共用一套对象页生命周期接口”：文件由 VFS 实现，swap 由 virtmem 实现，映射/rmap 由 task 实现。
- 本设计接受 VFS ↔ task、virtmem ↔ task 的调用环，用“两阶段 + 不持锁跨域 + 显式状态机”管理，不追求结构无环。
