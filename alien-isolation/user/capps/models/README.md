# 测试模型

模型文件不纳入版本库。构建镜像前把 llama2.c 的 checkpoint 和 tokenizer
放到本目录，文件名固定为：

```text
models/model.bin    stories260K.bin
models/tok512.bin   tok512.bin
```

下载地址：

```text
https://huggingface.co/karpathy/tinyllamas/resolve/main/stories260K/stories260K.bin
https://huggingface.co/karpathy/tinyllamas/resolve/main/stories260K/tok512.bin
```

`build-qemu.sh` 在文件存在时会自动把它们复制到 FAT 根目录；不存在时镜像
仍然可以构建，只是不能运行 llama2。
