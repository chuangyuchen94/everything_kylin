mod index;

use index::{build_index, Index, QueryMode, DIR_SECTION_NAMES, SEG_SECTION_NAMES};
use std::env;
#[cfg(target_os = "linux")]
use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::Instant;

const USAGE: &str = "\
kylin-phase0-probe v2 — 阶段 0 索引与查询原型

用法:
  kylin-phase0-probe index --root <语料目录> --output <索引文件>
                          [--segment-size 100000]
  kylin-phase0-probe query --index <索引文件> --pattern <查询文本>
                          [--mode auto|prefix|substring|scan]
                          [--limit 50] [--repeat 1] [--show 5]
                          [--threads 0] [--no-mmap]
  kylin-phase0-probe info  --index <索引文件> [--no-mmap]

说明:
  - 只读取语料目录，索引写入 --output 指定的新文件。
  - 索引按 --segment-size 个文件一段流式构建，每段独立排序和建倒排。
  - Linux 上查询默认 mmap 索引；--no-mmap 可退回整文件读入做对比。
  - 索引只包含普通文件，目录用于还原路径；符号链接不跟随、不入索引。
  - 大小写折叠只处理 ASCII 字母，Unicode 规范化留到正式实现。
  - 3 字节及以上子串走三元组倒排；更短的走扫描，--threads 0 表示自动。
";

fn arg_value(args: &[String], name: &str) -> Option<String> {
    let prefix = format!("{}=", name);
    let mut position = 0usize;
    while position < args.len() {
        let argument = &args[position];
        if argument == name {
            return args.get(position + 1).cloned();
        }
        if let Some(value) = argument.strip_prefix(&prefix) {
            return Some(value.to_string());
        }
        position += 1;
    }
    None
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|argument| argument == name)
}

fn required(args: &[String], name: &str) -> Result<String, String> {
    arg_value(args, name).ok_or_else(|| format!("缺少参数 {}", name))
}

fn expand_tilde(input: &str) -> PathBuf {
    if input == "~" {
        if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
            return PathBuf::from(home);
        }
    }
    if let Some(rest) = input.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(input)
}

#[cfg(target_os = "linux")]
fn status_kb(key: &str) -> Option<u64> {
    let text = fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let number = rest.split_whitespace().next()?;
            return number.parse::<u64>().ok();
        }
    }
    None
}

struct MemoryInfo {
    rss: u64,
    anon: u64,
    file: u64,
    peak: u64,
}

fn memory_info() -> Option<MemoryInfo> {
    #[cfg(target_os = "linux")]
    {
        Some(MemoryInfo {
            rss: status_kb("VmRSS:")?,
            anon: status_kb("RssAnon:").unwrap_or(0),
            file: status_kb("RssFile:").unwrap_or(0),
            peak: status_kb("VmHWM:").unwrap_or(0),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn print_memory() {
    match memory_info() {
        Some(info) => {
            println!("rss_kib={}", info.rss);
            println!("rss_anon_kib={}", info.anon);
            println!("rss_file_kib={}", info.file);
            println!("peak_rss_kib={}", info.peak);
        }
        None => println!("rss_kib=unavailable"),
    }
}

fn resolve_threads(requested: usize) -> usize {
    if requested > 0 {
        return requested.min(64);
    }
    std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .min(16)
}

fn command_index(args: &[String]) -> Result<(), String> {
    let root = expand_tilde(&required(args, "--root")?);
    let output = expand_tilde(&required(args, "--output")?);
    let segment_size: usize = arg_value(args, "--segment-size")
        .unwrap_or_else(|| "100000".to_string())
        .parse()
        .map_err(|_| "--segment-size 必须是正整数".to_string())?;
    if segment_size == 0 || segment_size > 10_000_000 {
        return Err("--segment-size 取值范围为 1..10000000".to_string());
    }
    if output.exists() {
        return Err(format!(
            "输出索引文件已存在，请换一个路径或先手工删除: {}",
            output.display()
        ));
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(format!(
                "索引输出目录不存在，请先创建: {}",
                parent.display()
            ));
        }
    }

    let summary = build_index(&root, &output, segment_size)?;
    println!("index_path={}", output.display());
    println!("index_bytes={}", summary.index_bytes);
    println!("index_mib={:.2}", summary.index_bytes as f64 / (1024.0 * 1024.0));
    println!("files={}", summary.file_count);
    println!("dirs={}", summary.dir_count);
    println!("segments={}", summary.segment_count);
    println!("segment_size={}", summary.segment_size);
    println!("io_errors={}", summary.io_errors);
    println!("unique_trigrams={}", summary.unique_trigrams);
    println!("postings={}", summary.posting_count);
    println!("trigram_ms={:.1}", summary.trigram_ms);
    println!("write_ms={:.1}", summary.write_ms);
    println!("scan_sort_ms={:.1}", summary.scan_sort_ms);
    println!("total_ms={:.1}", summary.total_ms);
    print_memory();
    Ok(())
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let position = ((sorted.len() as f64 * fraction).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[position]
}

fn command_query(args: &[String]) -> Result<(), String> {
    let index_path = expand_tilde(&required(args, "--index")?);
    let pattern = required(args, "--pattern")?;
    let mode_text = arg_value(args, "--mode").unwrap_or_else(|| "auto".to_string());
    let mode = QueryMode::parse(&mode_text)?;
    let limit: usize = arg_value(args, "--limit")
        .unwrap_or_else(|| "50".to_string())
        .parse()
        .map_err(|_| "--limit 必须是正整数".to_string())?;
    if limit == 0 {
        return Err("--limit 必须大于 0".to_string());
    }
    let repeat: usize = arg_value(args, "--repeat")
        .unwrap_or_else(|| "1".to_string())
        .parse()
        .map_err(|_| "--repeat 必须是 1 到 10000 之间的整数".to_string())?;
    if repeat == 0 || repeat > 10_000 {
        return Err("--repeat 必须在 1 到 10000 之间".to_string());
    }
    let show: usize = arg_value(args, "--show")
        .unwrap_or_else(|| "5".to_string())
        .parse()
        .map_err(|_| "--show 必须是非负整数".to_string())?;
    let requested_threads: usize = arg_value(args, "--threads")
        .unwrap_or_else(|| "0".to_string())
        .parse()
        .map_err(|_| "--threads 必须是非负整数".to_string())?;
    let threads = resolve_threads(requested_threads);
    let use_mmap = !has_flag(args, "--no-mmap");

    let load_started = Instant::now();
    let index = Index::open_with(&index_path, use_mmap)?;
    let load_ms = load_started.elapsed().as_secs_f64() * 1000.0;

    // 预热一次，不计入计时。
    let warm = index.query(&pattern, mode, limit, threads)?;
    let method = warm.method;
    let mut last_hits = warm.hits;

    let mut durations_ms: Vec<f64> = Vec::with_capacity(repeat);
    for _ in 0..repeat {
        let started = Instant::now();
        let result = index.query(&pattern, mode, limit, threads)?;
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        durations_ms.push(elapsed);
        last_hits = result.hits;
    }
    let mut sorted = durations_ms.clone();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let average = durations_ms.iter().sum::<f64>() / durations_ms.len() as f64;

    println!("index_path={}", index_path.display());
    println!("index_bytes={}", index.index_bytes());
    println!("files={}", index.file_count());
    println!("dirs={}", index.dir_count());
    println!("segments={}", index.segment_count());
    println!("backing={}", index.backing_kind());
    println!("threads={}", threads);
    println!("pattern_bytes={}", pattern.as_bytes().len());
    println!("mode={}", method);
    println!("limit={}", limit);
    println!("repeat={}", repeat);
    println!("load_ms={:.3}", load_ms);
    println!("min_ms={:.4}", sorted[0]);
    println!("median_ms={:.4}", percentile(&sorted, 0.5));
    println!("p95_ms={:.4}", percentile(&sorted, 0.95));
    println!("max_ms={:.4}", sorted[sorted.len() - 1]);
    println!("avg_ms={:.4}", average);
    println!("returned={}", last_hits.len());
    print_memory();

    for (rank, hit) in last_hits.iter().take(show).enumerate() {
        let segment = hit.segment as usize;
        let id = hit.id as usize;
        let path = index.hit_path_lossy(*hit);
        let display = escape_for_terminal(&path);
        println!(
            "result[{}] segment={} id={} size={} mtime_ns={} path=\"{}\"",
            rank,
            segment,
            id,
            index.file_size(segment, id),
            index.file_mtime_ns(segment, id),
            display
        );
    }
    Ok(())
}

fn escape_for_terminal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() || character == '"' || character == '\\' {
            for escaped in character.escape_default() {
                out.push(escaped);
            }
        } else {
            out.push(character);
        }
    }
    out
}

fn command_info(args: &[String]) -> Result<(), String> {
    let index_path = expand_tilde(&required(args, "--index")?);
    let use_mmap = !has_flag(args, "--no-mmap");
    let load_started = Instant::now();
    let index = Index::open_with(&index_path, use_mmap)?;
    let load_ms = load_started.elapsed().as_secs_f64() * 1000.0;
    println!("index_path={}", index_path.display());
    println!("index_bytes={}", index.index_bytes());
    println!("files={}", index.file_count());
    println!("dirs={}", index.dir_count());
    println!("segments={}", index.segment_count());
    println!("backing={}", index.backing_kind());
    println!("load_ms={:.3}", load_ms);
    println!("unique_trigrams={}", index.total_grams());
    for (section, name) in SEG_SECTION_NAMES.iter().enumerate() {
        let total: usize = (0..index.segment_count())
            .map(|segment| index.segment_section_length(segment, section))
            .sum();
        println!("section.{}={}", name, total);
    }
    for (section, name) in DIR_SECTION_NAMES.iter().enumerate() {
        println!("section.{}={}", name, index.dir_section_length(section));
    }
    for segment in 0..index.segment_count() {
        println!("segment[{}].files={}", segment, index.segment_files(segment));
    }
    print_memory();
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    if args.len() < 2 || has_flag(args, "--help") || has_flag(args, "-h") {
        print!("{}", USAGE);
        return Ok(());
    }
    let command = args[1].as_str();
    let rest = &args[2..];
    match command {
        "index" => command_index(rest),
        "query" => command_query(rest),
        "info" => command_info(rest),
        other => Err(format!(
            "未知子命令 \"{}\"，可用: index / query / info",
            other
        )),
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if let Err(error) = run(&args) {
        eprintln!("错误: {}", error);
        if args.len() < 2 {
            eprint!("{}", USAGE);
            process::exit(2);
        }
        process::exit(1);
    }
}
