#[cfg(target_os = "linux")]
mod platform {
    use ksearch::engine::{
        build_snapshot, load_latest_snapshot, read_engine, start_reindex, Engine, Shared,
    };
    use ksearch::index::QueryMode;
    use ksearch::inotify::Watcher;
    use ksearch::protocol::{hex_decode, hex_encode, one_line};
    use std::collections::HashMap;
    use std::env;
    use std::fs;
    use std::io::{BufRead, BufReader, BufWriter, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::process;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, RwLock};
    use std::thread;
    use std::time::{Duration, Instant};

    const USAGE: &str = "\
ksearchd — 阶段 1 文件搜索守护进程（每用户一个）

用法:
  ksearchd [--root <目录>] [--data-dir <目录>] [--socket <路径>]
           [--segment-size 100000] [--reindex-threshold 20000]
           [--periodic-reindex-secs 0] [--reconcile-interval-secs 60]

默认:
  --root                     $HOME
  --data-dir                 $XDG_DATA_HOME/kylin-search 或 ~/.local/share/kylin-search
  --socket                   $XDG_RUNTIME_DIR/kylin-search.sock
  --periodic-reindex-secs    0 表示不做定时全量重建；溢出/阈值/手动 REINDEX 仍会触发
  --reconcile-interval-secs  60 表示每 60 秒做一轮目录 mtime 对账；0 关闭

启动时如果数据目录里有完整的 base + dirs 快照，会直接 mmap 复用并只做目录对账，
不再全量扫描；否则先全量扫描建第一份快照。

本进程在前台运行；由用户级自启或终端手动启动，不需要 root。
";

    struct Options {
        root: PathBuf,
        data_dir: PathBuf,
        socket: PathBuf,
        segment_size: usize,
        reindex_threshold: usize,
        periodic_reindex_secs: u64,
        reconcile_interval_secs: u64,
    }

    fn arg_value(args: &[String], name: &str) -> Option<String> {
        let prefix = format!("{}=", name);
        let mut index = 0usize;
        while index < args.len() {
            let argument = &args[index];
            if argument == name {
                return args.get(index + 1).cloned();
            }
            if let Some(value) = argument.strip_prefix(&prefix) {
                return Some(value.to_string());
            }
            index += 1;
        }
        None
    }

    fn env_path(name: &str) -> Option<PathBuf> {
        env::var_os(name).map(PathBuf::from).filter(|path| !path.as_os_str().is_empty())
    }

    fn parse_options(args: &[String]) -> Result<Options, String> {
        let home = env_path("HOME").ok_or_else(|| "环境变量 HOME 未设置，请显式传 --root 和 --data-dir".to_string())?;
        let root = arg_value(args, "--root")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.clone());
        let data_dir = arg_value(args, "--data-dir")
            .map(PathBuf::from)
            .or_else(|| env_path("XDG_DATA_HOME").map(|base| base.join("kylin-search")))
            .unwrap_or_else(|| home.join(".local/share/kylin-search"));
        let socket = arg_value(args, "--socket").map(PathBuf::from).unwrap_or_else(|| {
            if let Some(runtime) = env_path("XDG_RUNTIME_DIR") {
                runtime.join("kylin-search.sock")
            } else {
                PathBuf::from(format!("/tmp/ksearchd-{}.sock", process::id()))
            }
        });
        let segment_size: usize = arg_value(args, "--segment-size")
            .unwrap_or_else(|| "100000".to_string())
            .parse()
            .map_err(|_| "--segment-size 必须是正整数".to_string())?;
        if segment_size == 0 || segment_size > 10_000_000 {
            return Err("--segment-size 取值范围为 1..10000000".to_string());
        }
        let reindex_threshold: usize = arg_value(args, "--reindex-threshold")
            .unwrap_or_else(|| "20000".to_string())
            .parse()
            .map_err(|_| "--reindex-threshold 必须是非负整数".to_string())?;
        let periodic_reindex_secs: u64 = arg_value(args, "--periodic-reindex-secs")
            .unwrap_or_else(|| "0".to_string())
            .parse()
            .map_err(|_| "--periodic-reindex-secs 必须是非负整数".to_string())?;
        let reconcile_interval_secs: u64 = arg_value(args, "--reconcile-interval-secs")
            .unwrap_or_else(|| "60".to_string())
            .parse()
            .map_err(|_| "--reconcile-interval-secs 必须是非负整数".to_string())?;
        Ok(Options {
            root,
            data_dir,
            socket,
            segment_size,
            reindex_threshold,
            periodic_reindex_secs,
            reconcile_interval_secs,
        })
    }

    fn prepare_socket(socket: &Path) -> Result<(), String> {
        if let Some(parent) = socket.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("无法创建 socket 目录 {}: {}", parent.display(), error))?;
            }
        }
        if socket.exists() {
            match UnixStream::connect(socket) {
                Ok(_) => {
                    return Err(format!(
                        "socket {} 已有守护进程在监听，拒绝重复启动",
                        socket.display()
                    ))
                }
                Err(_) => {
                    let _ = fs::remove_file(socket);
                }
            }
        }
        Ok(())
    }

    fn status_lines(shared: &Shared) -> Vec<String> {
        let engine = read_engine(shared);
        let mut lines = Vec::new();
        lines.push(format!("root_hex={}", hex_encode(&shared.root_bytes)));
        lines.push(format!("root={}", one_line(&shared.root.to_string_lossy())));
        lines.push(format!(
            "base_files={}",
            engine.base.as_ref().map(|index| index.file_count()).unwrap_or(0)
        ));
        lines.push(format!(
            "base_segments={}",
            engine.base.as_ref().map(|index| index.segment_count()).unwrap_or(0)
        ));
        lines.push(format!(
            "base_bytes={}",
            engine.base.as_ref().map(|index| index.index_bytes()).unwrap_or(0)
        ));
        lines.push(format!(
            "base_path={}",
            engine
                .base_path
                .as_ref()
                .map(|path| one_line(&path.to_string_lossy()))
                .unwrap_or_else(|| "-".to_string())
        ));
        lines.push(format!("overlay_entries={}", engine.overlay.len()));
        lines.push(format!("overlay_live={}", engine.overlay.live_entries()));
        lines.push(format!("prefix_deletes={}", engine.overlay.prefix_deletes()));
        lines.push(format!("overlay_seq={}", engine.overlay.seq()));
        lines.push(format!("rebuilding={}", shared.rebuilding.load(Ordering::Relaxed)));
        lines.push(format!("generation={}", shared.generation.load(Ordering::Relaxed)));
        lines.push(format!("reindex_count={}", shared.reindex_count.load(Ordering::Relaxed)));
        lines.push(format!("reindex_failures={}", shared.reindex_failures.load(Ordering::Relaxed)));
        lines.push(format!("queries={}", shared.queries.load(Ordering::Relaxed)));
        lines.push(format!("reindex_threshold={}", shared.reindex_threshold));
        lines.push(format!("segment_size={}", shared.segment_size));
        lines.push(format!("uptime_secs={}", shared.started.elapsed().as_secs()));
        lines
    }

    fn resolve_threads(requested: usize) -> usize {
        if requested > 0 {
            requested.min(64)
        } else {
            thread::available_parallelism()
                .map(|value| value.get())
                .unwrap_or(1)
                .min(16)
        }
    }

    fn handle_client(stream: UnixStream, shared: Arc<Shared>) -> Result<(), String> {
        let mut reader = BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
        let mut writer = BufWriter::new(stream);
        let mut line = String::new();
        let count = reader.read_line(&mut line).map_err(|error| error.to_string())?;
        if count == 0 {
            return Ok(());
        }
        if line.len() > 1_000_000 {
            writeln!(writer, "ERR request too large").map_err(|error| error.to_string())?;
            writer.flush().map_err(|error| error.to_string())?;
            return Ok(());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        let command = parts.first().copied().unwrap_or("");

        let result: Result<(), String> = (|| {
            match command {
                "PING" => {
                    writeln!(writer, "PONG").map_err(|error| error.to_string())?;
                }
                "QUERY" => {
                    if parts.len() != 5 {
                        return Err("用法: QUERY <mode> <limit> <threads> <hex-pattern>".to_string());
                    }
                    let mode = QueryMode::parse(parts[1])?;
                    let limit: usize = parts[2]
                        .parse()
                        .map_err(|_| "limit 必须是整数".to_string())?;
                    if limit == 0 || limit > 100_000 {
                        return Err("limit 取值范围为 1..100000".to_string());
                    }
                    let requested_threads: usize = parts[3]
                        .parse()
                        .map_err(|_| "threads 必须是非负整数".to_string())?;
                    let threads = resolve_threads(requested_threads);
                    let pattern_bytes = hex_decode(parts[4])?;
                    let pattern = String::from_utf8(pattern_bytes)
                        .map_err(|_| "查询文本必须是 UTF-8".to_string())?;
                    let hits = {
                        let engine = read_engine(&shared);
                        engine.query(&pattern, mode, limit, threads)?
                    };
                    shared.queries.fetch_add(1, Ordering::Relaxed);
                    writeln!(writer, "OK {}", hits.len()).map_err(|error| error.to_string())?;
                    for hit in &hits {
                        writeln!(
                            writer,
                            "HIT {} {} {} {}",
                            hit.size,
                            hit.mtime_ns,
                            if hit.from_delta { "d" } else { "b" },
                            hex_encode(&hit.path)
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    writeln!(writer, "END").map_err(|error| error.to_string())?;
                }
                "SEARCH" => {
                    if parts.len() != 4 {
                        return Err("用法: SEARCH <limit> <threads> <hex-query>".to_string());
                    }
                    let limit: usize = parts[1]
                        .parse()
                        .map_err(|_| "limit 必须是整数".to_string())?;
                    if limit == 0 || limit > 100_000 {
                        return Err("limit 取值范围为 1..100000".to_string());
                    }
                    let requested_threads: usize = parts[2]
                        .parse()
                        .map_err(|_| "threads 必须是非负整数".to_string())?;
                    let threads = resolve_threads(requested_threads);
                    let query_bytes = hex_decode(parts[3])?;
                    let query = String::from_utf8(query_bytes)
                        .map_err(|_| "查询文本必须是 UTF-8".to_string())?;
                    let hits = {
                        let engine = read_engine(&shared);
                        engine.search(&query, limit, threads)?
                    };
                    shared.queries.fetch_add(1, Ordering::Relaxed);
                    writeln!(writer, "OK {}", hits.len()).map_err(|error| error.to_string())?;
                    for hit in &hits {
                        writeln!(
                            writer,
                            "HIT {} {} {} {} {}",
                            if hit.is_dir { "dir" } else { "file" },
                            hit.size,
                            hit.mtime_ns,
                            if hit.from_delta { "d" } else { "b" },
                            hex_encode(&hit.path)
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    writeln!(writer, "END").map_err(|error| error.to_string())?;
                }
                "STATUS" => {
                    writeln!(writer, "OK").map_err(|error| error.to_string())?;
                    for line in status_lines(&shared) {
                        writeln!(writer, "{}", line).map_err(|error| error.to_string())?;
                    }
                    writeln!(writer, "END").map_err(|error| error.to_string())?;
                }
                "REINDEX" => {
                    if start_reindex(&shared) {
                        writeln!(writer, "OK reindex_started").map_err(|error| error.to_string())?;
                    } else {
                        writeln!(writer, "ERR reindex already running")
                            .map_err(|error| error.to_string())?;
                    }
                }
                "SHUTDOWN" => {
                    writeln!(writer, "OK shutdown").map_err(|error| error.to_string())?;
                    writer.flush().map_err(|error| error.to_string())?;
                    process::exit(0);
                }
                other => {
                    writeln!(writer, "ERR unknown command {}", one_line(other))
                        .map_err(|error| error.to_string())?;
                }
            }
            Ok(())
        })();

        if let Err(error) = result {
            let _ = writeln!(writer, "ERR {}", one_line(&error));
        }
        writer.flush().map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn run() -> Result<(), String> {
        let args: Vec<String> = env::args().skip(1).collect();
        if args.iter().any(|argument| argument == "--help" || argument == "-h") {
            print!("{}", USAGE);
            return Ok(());
        }
        if let Some(unknown) = args.iter().find(|argument| argument.starts_with("--")
            && !["--root", "--data-dir", "--socket", "--segment-size", "--reindex-threshold",
                 "--periodic-reindex-secs", "--reconcile-interval-secs"].contains(&argument.as_str())
            && !argument.contains('='))
        {
            return Err(format!("未知参数 {}\n{}", unknown, USAGE));
        }

        let options = parse_options(&args)?;
        let root = fs::canonicalize(&options.root)
            .map_err(|error| format!("无法解析 root {}: {}", options.root.display(), error))?;
        if !root.is_dir() {
            return Err(format!("root 不是目录: {}", root.display()));
        }
        fs::create_dir_all(&options.data_dir)
            .map_err(|error| format!("无法创建数据目录 {}: {}", options.data_dir.display(), error))?;
        let data_dir = fs::canonicalize(&options.data_dir)
            .map_err(|error| format!("无法解析数据目录 {}: {}", options.data_dir.display(), error))?;
        if root == data_dir || root.starts_with(&data_dir) {
            return Err("root 不能位于数据目录内部（数据目录里有索引文件，会造成自索引）".to_string());
        }
        let mut excludes: Vec<PathBuf> = Vec::new();
        if data_dir.starts_with(&root) {
            // 默认 root=$HOME、data_dir=~/.local/share/kylin-search 就属于这种情况。
            excludes.push(data_dir.clone());
        }
        prepare_socket(&options.socket)?;

        let root_bytes = ksearch::engine::normalize_root_bytes(&root);
        let exclude_bytes: Vec<Vec<u8>> = excludes
            .iter()
            .map(|path| ksearch::engine::normalize_root_bytes(path))
            .collect();

        let (mut watcher, base, base_path, generation, dir_count_for_log) =
            if let Some(snapshot) = load_latest_snapshot(&data_dir) {
                let generation = snapshot.generation;
                let dir_count = snapshot.dir_times.len();
                let mut watcher = Watcher::new(exclude_bytes.clone(), snapshot.dir_times)?;
                // 先给快照里的目录挂 watch，再对账；对账期间的事件会留在队列里随后处理。
                watcher.watch_dirs_from_times();
                eprintln!(
                    "[ksearchd] reusing snapshot generation={} dirs={}",
                    generation, dir_count
                );
                (watcher, snapshot.base, snapshot.base_path, generation, dir_count)
            } else {
                // 先挂 watch 再扫描：扫描期间发生的变化留在 inotify 队列里。
                let mut watcher = Watcher::new(exclude_bytes.clone(), HashMap::new())?;
                watcher.watch_tree_initial(&root_bytes);
                eprintln!("[ksearchd] no reusable snapshot; building initial index ...");
                let snapshot = build_snapshot(&root, &data_dir, 1, options.segment_size, &excludes)?;
                let dir_count = snapshot.dir_times.len();
                watcher.set_dir_times(snapshot.dir_times);
                (watcher, snapshot.base, snapshot.base_path, 1, dir_count)
            };

        let engine = Engine::new(root.clone(), base, base_path);
        let shared = Arc::new(Shared {
            root: root.clone(),
            root_bytes: ksearch::engine::normalize_root_bytes(&root),
            data_dir: data_dir.clone(),
            segment_size: options.segment_size,
            reindex_threshold: options.reindex_threshold,
            excludes,
            excludes_bytes: exclude_bytes,
            engine: RwLock::new(engine),
            rebuilding: AtomicBool::new(false),
            generation: AtomicU64::new(generation),
            queries: AtomicU64::new(0),
            reindex_count: AtomicU64::new(0),
            reindex_failures: AtomicU64::new(0),
            started: Instant::now(),
        });

        // 启动对账：补齐守护进程停机期间（快照复用路径）或扫描期间（首次构建路径）的变化，
        // 给新目录补挂 watch、摘掉消失目录的 watch。
        let plan = watcher.reconcile_once(&shared);
        {
            let engine = read_engine(&shared);
            let base_files = engine
                .base
                .as_ref()
                .map(|index| index.file_count())
                .unwrap_or(0);
            let base_segments = engine
                .base
                .as_ref()
                .map(|index| index.segment_count())
                .unwrap_or(0);
            eprintln!(
                "[ksearchd] ready to serve: base_files={} base_segments={} snapshot_dirs={} startup_reconcile(checked={} dirty={} missing={} new_dirs={}) watches={} watch_failures={}",
                base_files,
                base_segments,
                dir_count_for_log,
                plan.checked_dirs,
                plan.dirty_dirs,
                plan.missing_dirs,
                plan.new_dirs.len(),
                watcher.watched_dirs(),
                watcher.watch_failures()
            );
        }

        let watcher_shared = Arc::clone(&shared);
        let periodic = options.periodic_reindex_secs;
        let reconcile_interval = options.reconcile_interval_secs;
        thread::spawn(move || watcher.run(watcher_shared, periodic, reconcile_interval));

        let listener = UnixListener::bind(&options.socket)
            .map_err(|error| format!("无法监听 {}: {}", options.socket.display(), error))?;
        fs::set_permissions(&options.socket, fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("无法设置 socket 权限: {}", error))?;
        eprintln!(
            "[ksearchd] ready: root={} socket={}",
            root.display(),
            options.socket.display()
        );

        for connection in listener.incoming() {
            match connection {
                Ok(stream) => {
                    let shared = Arc::clone(&shared);
                    thread::spawn(move || {
                        if let Err(error) = handle_client(stream, shared) {
                            eprintln!("[ksearchd] client error: {}", error);
                        }
                    });
                }
                Err(error) => {
                    eprintln!("[ksearchd] accept failed: {}", error);
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
        Ok(())
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    {
        if let Err(error) = platform::run() {
            eprintln!("错误: {}", error);
            std::process::exit(2);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("ksearchd 目前只支持 Linux（inotify + Unix socket）。");
        std::process::exit(2);
    }
}
