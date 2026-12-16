# 阶段 0：索引与查询原型 v2

这是阶段 0 的第二个原型，重点验证三件事：

1. **分段流式建索引**：每 `--segment-size` 个文件（默认 100000）为一个段，单段内建倒排、排序、写盘后释放内存，不再把全部倒排放在一个 `HashMap` 里；
2. **mmap 查询**：Linux 上默认把索引文件只读映射进地址空间，按需触页，不再整文件读入堆；
3. **短查询并行扫描**：1–2 字节子串没有倒排可用时，先串行扫描少量块，命中够一页就立即返回；不够时用多线程分块扫描剩余部分。

它仍然只是测量工具，不是正式产品。

## 做什么

- `index`：递归扫描目录，只为普通文件建索引（目录用于还原路径，符号链接不跟随），生成 v2 格式索引文件。
- `query`：支持三种查询路径：
  - `prefix`：在每段按折叠名字排序的表上二分，返回以查询开头的文件；
  - 长度不小于 3 字节的子串（`auto`/`substring`）：每段的三元组倒排 + 回表验证；
  - 更短的子串或 `scan`：文件名扫描；`--threads 0`（默认）自动选线程数，先串行试扫少量块，不够再并行。
- `info`：打印索引大小、各段合计的段大小、每段文件数、加载耗时和内存。

当前限制：

- 只索引文件，不索引目录名；
- 大小写折叠只处理 ASCII 字母，不做完整 Unicode 规范化和折叠；
- 不支持布尔表达式、正则、大小/时间筛选、增量更新和 inotify；
- 字典没有做前缀压缩，索引体积与 v1 接近；
- 查询会遍历所有索引段，延迟随段数增加；正式实现需要后台合并小段或做分层段。默认 10 万文件一段，500k 语料（500,001 个文件）会切成 6 段，5M 是 51 段；
- 三元组按 UTF-8 字节切分：一个汉字占 3 字节，所以单个汉字能命中倒排；1–2 个 ASCII 字符会走扫描。

## 在麒麟上运行

压缩包里的 `kylin-phase0-probe` 是静态链接的 Linux x86_64 可执行文件，不依赖目标机的 Rust、g++ 或 glibc 版本。解压后：

```bash
cd kylin-phase0-index-proto

# v1 的 ~/bench/everything-500k.kidx 是旧格式，不能给 v2 用；换一个新文件名
./kylin-phase0-probe index \
    --root ~/bench/everything-corpus-500k \
    --output ~/bench/everything-500k-v2.kidx
```

记录输出里的 `segments`、`index_bytes`、`total_ms`、`trigram_ms`、`write_ms`、`scan_sort_ms`、`peak_rss_kib`，与 v1 的 55.0 MiB 索引、137.4 MiB 建索引峰值内存、9.14 秒总耗时对比。

查看索引构成和加载后的内存：

```bash
./kylin-phase0-probe info --index ~/bench/everything-500k-v2.kidx
```

### 必测查询

```bash
# 前缀查询（mmap）
./kylin-phase0-probe query --index ~/bench/everything-500k-v2.kidx \
    --pattern "项目" --mode prefix --limit 50 --repeat 50

# 三元组子串查询（mmap）
./kylin-phase0-probe query --index ~/bench/everything-500k-v2.kidx \
    --pattern "报告" --mode substring --limit 50 --repeat 50

# 短串无命中：会扫完全部文件，验证并行效果（默认线程数=CPU 核数）
./kylin-phase0-probe query --index ~/bench/everything-500k-v2.kidx \
    --pattern "zz" --mode substring --limit 50 --repeat 30

# 同一个查询只用一个线程，对比并行收益
./kylin-phase0-probe query --index ~/bench/everything-500k-v2.kidx \
    --pattern "zz" --mode substring --limit 50 --repeat 30 --threads 1

# 短串很快命中：验证会走串行快速路径
./kylin-phase0-probe query --index ~/bench/everything-500k-v2.kidx \
    --pattern "a" --mode substring --limit 50 --repeat 50

# mmap 与整文件读入对比：看 load_ms、rss_anon_kib、rss_file_kib
./kylin-phase0-probe query --index ~/bench/everything-500k-v2.kidx \
    --pattern "zz" --mode substring --limit 50 --repeat 30 --threads 1 --no-mmap
```

每次查询会先预热一次，不计入计时。`--repeat` 越大统计越稳。

重点看：

- `backing=mmap` 时 `load_ms` 是否接近 0，`rss_anon_kib` 是否很小，`rss_file_kib` 是否只随实际访问的页增长；
- `--no-mmap` 时 `rss_anon_kib` 是否接近整个索引大小；
- `mode=scan-par` 与 `--threads 1` 的 `mode=scan` 在“zz”上的耗时对比；
- `mode=scan`（快速路径）在“a”上的耗时是否接近 v1 的 0.007 ms 量级；
- 分段后前缀/三元组查询比 v1 慢多少（v1 是单段）。

## 从源码构建

源码在 `source/` 下，没有第三方 crate 依赖，需要 Rust 1.63 及以上（用到 `std::thread::scope`）。在装有 Rust 的 Linux 机器上：

```bash
cd source
cargo build --release
./target/release/kylin-phase0-probe --help
```

交付的 Linux 可执行文件是在 Windows 上用 `x86_64-unknown-linux-musl` 目标交叉编译、Rust 自带 lld 链接的静态 ELF，已在 Linux 容器中验证过建索引、查询和 mmap；目标机行为以麒麟实测为准。

## 测试

源码自带 3 个单元测试，覆盖 varint 编解码、ASCII 折叠子串匹配，以及强制分成两段的临时索引上的前缀、中文/ASCII 三元组、单线程与多线程短串扫描：

```bash
cargo test
```
