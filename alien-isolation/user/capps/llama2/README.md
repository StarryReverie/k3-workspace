# llama2.c

`run.c` 来自 [karpathy/llama2.c](https://github.com/karpathy/llama2.c)，
提交 `350e04fe35433e6d2941dce5a1f53308f87058eb`，许可证见同目录 `LICENSE`。

本目录只保留上游单文件推理程序，不做修改；构建由 `../Makefile` 负责，
使用仓库 dev shell 中的 `riscv64-linux-musl-gcc` 生成静态二进制。

## 模型

测试使用 TinyStories 260K：

```text
https://huggingface.co/karpathy/tinyllamas/resolve/main/stories260K/stories260K.bin
https://huggingface.co/karpathy/tinyllamas/resolve/main/stories260K/tok512.bin
```

两个文件都不入库，下载后放到镜像的 FAT 根目录即可。

## 注意

上游 `run.c` 用 `mmap(MAP_PRIVATE, PROT_READ)` 读取权重，因此它依赖
AlienOS 的文件映射支持。在文件映射实现之前，运行会读到全零页，表现为
`Bad magic number in model file`。
