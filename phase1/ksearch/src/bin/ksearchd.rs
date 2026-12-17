#[cfg(target_os = "linux")]
mod platform {
    use ksearch::config::{parse_config, FileConfig};
    use ksearch::engine::{
        build_snapshot_multi, load_latest_snapshot_multi, read_engine, start_reindex, Engine,
        Shared,
    };
    use ksearch::index::QueryMode;
    use ksearch::inotify::Watcher;
    use ksearch::protocol::{hex_decode, hex_encode, one_line};
    use std::collections::{HashMap, HashSet};
    use std::env;
    use std::fs;
    use std::io::{BufRead, BufReader, BufWriter, Write};
    use std::os::raw::c_int;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Component, Path, PathBuf};
    use std::process;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, RwLock};
    use std::thread;
    use std::time::{Duration, Instant};

    const USAGE: &str = "\
ksearchd — 文件搜索守护进程（每用户一个，支持多根目录和配置文件）

用法:
  ksearchd [--config <文件>] [--root <目录>] [--data-dir <目录>] [--socket <路径>]
           [--segment-size 100000] [--reindex-threshold 20000]
           [--periodic-reindex-secs 0] [--reconcile-interval-secs 60]
  ksearchd [现有参数...] --install-autostart     # 写用户级 ~/.config/autostart/ksearchd.desktop
  ksearchd --uninstall-autostart                 # 删除该自启动项

配置:
  --config 指向一个 INI 风格配置文件；配置文件里可写多个 [root] 和 exclude。
  不传 --root 且默认配置 ~/.config/kylin-search/config.ini 存在时会自动使用它。
  --config 与 --root 不能同时使用；其余命令行参数会覆盖配置文件里的同名项。

配置示例:
  [general]
  data_dir = ~/.local/share/kylin-search
  socket = /tmp/ksearchd.sock
  segment_size = 100000
  reindex_threshold = 20000
  reconcile_interval_secs = 60
  exclude = .cache
  exclude = /mnt/backup

  [root]
  path = ~/Documents
  [root]
  path = /data/work

默认:
  --root                     $HOME
  --data-dir                 $XDG_DATA_HOME/kylin-search 或 ~/.local/share/kylin-search
  --socket                   $XDG_RUNTIME_DIR/kylin-search.sock
  --periodic-reindex-secs    0 表示不做定时全量重建；溢出/阈值/手动 REINDEX 仍会触发
  --reconcile-interval-secs  60 表示每 60 秒做一轮目录 mtime 对账；0 关闭

exclude 为绝对路径时直接排除该目录；为相对路径时按每个根目录解析（例如 .cache
表示 <root>/.cache）。启动时若数据目录里有与当前根目录/排除规则匹配的快照，会直接
mmap 复用；否则全量构建。本进程在前台运行，不需要 root。
";

    struct Options {
        roots: Vec<PathBuf>,
        excludes: Vec<PathBuf>,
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

    fn expand_user_path(raw: &str, home: &Path) -> PathBuf {
        if raw == "~" {
            home.to_path_buf()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            home.join(rest)
        } else {
            PathBuf::from(raw)
        }
    }

    fn clean_lexical(path: PathBuf) -> PathBuf {
        let mut out = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    fn number_arg<T: std::str::FromStr>(
        args: &[String],
        cli_name: &str,
        config_value: Option<T>,
        default: T,
    ) -> Result<T, String> {
        match arg_value(args, cli_name) {
            Some(raw) => raw
                .parse::<T>()
                .map_err(|_| format!("{} 的数值无效: {}", cli_name, raw)),
            None => Ok(config_value.unwrap_or(default)),
        }
    }

    fn parse_options(args: &[String]) -> Result<Options, String> {
        let home = env_path("HOME")
            .ok_or_else(|| "环境变量 HOME 未设置，请显式传 --root 和 --data-dir".to_string())?;
        let explicit_config = arg_value(args, "--config");
        let cli_root = arg_value(args, "--root");
        if explicit_config.is_some() && cli_root.is_some() {
            return Err("--config 和 --root 不能同时使用；根目录写在配置文件的 [root] 里".to_string());
        }

        let default_config = env_path("XDG_CONFIG_HOME")
            .map(|base| base.join("kylin-search/config.ini"))
            .unwrap_or_else(|| home.join(".config/kylin-search/config.ini"));
        let config_path = if let Some(raw) = explicit_config {
            Some(expand_user_path(&raw, &home))
        } else if cli_root.is_none() && default_config.is_file() {
            Some(default_config)
        } else {
            None
        };
        let file_config: FileConfig = if let Some(path) = &config_path {
            if !path.is_file() {
                return Err(format!("配置文件不存在: {}", path.display()));
            }
            let text = fs::read_to_string(path)
                .map_err(|error| format!("无法读取配置文件 {}: {}", path.display(), error))?;
            parse_config(&text).map_err(|error| format!("配置文件 {}: {}", path.display(), error))?
        } else {
            FileConfig::default()
        };

        let raw_roots: Vec<PathBuf> = if config_path.is_some() {
            file_config.roots.clone()
        } else {
            vec![PathBuf::from(cli_root.unwrap_or_else(|| home.to_string_lossy().into_owned()))]
        };
        let mut roots: Vec<PathBuf> = Vec::new();
        let mut seen_roots: HashSet<PathBuf> = HashSet::new();
        for raw in raw_roots {
            let candidate = expand_user_path(&raw.to_string_lossy(), &home);
            let canonical = fs::canonicalize(&candidate)
                .map_err(|error| format!("根目录不可用 {}: {}", candidate.display(), error))?;
            if !canonical.is_dir() {
                return Err(format!("根路径不是目录: {}", canonical.display()));
            }
            if seen_roots.insert(canonical.clone()) {
                roots.push(canonical);
            }
        }
        if roots.is_empty() {
            return Err("至少需要一个根目录".to_string());
        }
        for (i, left) in roots.iter().enumerate() {
            for (j, right) in roots.iter().enumerate() {
                if i != j && (left == right || left.starts_with(right)) {
                    return Err(format!(
                        "根目录不能相同或互相包含: {} 与 {}",
                        left.display(),
                        right.display()
                    ));
                }
            }
        }

        let data_dir_raw = arg_value(args, "--data-dir").map(PathBuf::from)
            .or_else(|| file_config.data_dir.as_ref().map(|path| expand_user_path(&path.to_string_lossy(), &home)))
            .or_else(|| env_path("XDG_DATA_HOME").map(|base| base.join("kylin-search")))
            .unwrap_or_else(|| home.join(".local/share/kylin-search"));
        let data_dir = clean_lexical(data_dir_raw);

        let socket = arg_value(args, "--socket").map(PathBuf::from)
            .map(|path| expand_user_path(&path.to_string_lossy(), &home))
            .or_else(|| file_config.socket.as_ref().map(|path| expand_user_path(&path.to_string_lossy(), &home)))
            .unwrap_or_else(|| {
                if let Some(runtime) = env_path("XDG_RUNTIME_DIR") {
                    runtime.join("kylin-search.sock")
                } else {
                    PathBuf::from(format!("/tmp/ksearchd-{}.sock", process::id()))
                }
            });

        let segment_size: usize = number_arg(args, "--segment-size", file_config.segment_size, 100_000)?;
        if segment_size == 0 || segment_size > 10_000_000 {
            return Err("--segment-size 取值范围为 1..10000000".to_string());
        }
        let reindex_threshold: usize = number_arg(args, "--reindex-threshold", file_config.reindex_threshold, 20_000)?;
        let periodic_reindex_secs: u64 = number_arg(args, "--periodic-reindex-secs", file_config.periodic_reindex_secs, 0)?;
        let reconcile_interval_secs: u64 = number_arg(
            args,
            "--reconcile-interval-secs",
            file_config.reconcile_interval_secs,
            60,
        )?;

        let mut excludes: Vec<PathBuf> = Vec::new();
        for raw in &file_config.excludes {
            let expanded = expand_user_path(raw, &home);
            if expanded.is_absolute() {
                excludes.push(clean_lexical(expanded));
            } else {
                for root in &roots {
                    excludes.push(clean_lexical(root.join(raw)));
                }
            }
        }
        excludes.sort();
        excludes.dedup();

        Ok(Options {
            roots,
            excludes,
            data_dir,
            socket,
            segment_size,
            reindex_threshold,
            periodic_reindex_secs,
            reconcile_interval_secs,
        })
    }

    extern "C" {
        fn flock(fd: c_int, operation: c_int) -> c_int;
    }
    const LOCK_EX: c_int = 2;
    const LOCK_NB: c_int = 4;

    struct InstanceLock {
        _file: fs::File,
    }

    fn acquire_instance_lock(data_dir: &Path) -> Result<InstanceLock, String> {
        let path = data_dir.join("ksearchd.lock");
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|error| format!("无法打开锁文件 {}: {}", path.display(), error))?;
        let result = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if result != 0 {
            return Err(format!(
                "已有守护进程在运行或启动中（数据目录锁 {} 被占用）",
                path.display()
            ));
        }
        Ok(InstanceLock { _file: file })
    }

    fn desktop_quote(value: &str) -> String {
        let mut out = String::from("\"");
        for ch in value.chars() {
            match ch {
                '"' | '`' | '$' | '\\' => {
                    out.push('\\');
                    out.push(ch);
                }
                _ => out.push(ch),
            }
        }
        out.push('"');
        out
    }

    fn autostart_file_path(home: &Path) -> PathBuf {
        env_path("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home.join(".config"))
            .join("autostart/ksearchd.desktop")
    }

    fn manage_autostart(args: &[String], install: bool) -> Result<(), String> {
        let home = env_path("HOME").ok_or_else(|| "环境变量 HOME 未设置".to_string())?;
        let path = autostart_file_path(&home);
        if !install {
            match fs::remove_file(&path) {
                Ok(_) => println!("已移除开机自启动: {}", path.display()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    println!("开机自启动项本来就不存在: {}", path.display())
                }
                Err(error) => return Err(format!("无法删除 {}: {}", path.display(), error)),
            }
            return Ok(());
        }
        let program = env::current_exe()
            .map_err(|error| format!("无法获取当前可执行文件路径: {}", error))?;
        let mut exec_parts = vec![desktop_quote(&program.to_string_lossy())];
        for arg in args {
            if arg == "--install-autostart" || arg == "--uninstall-autostart" {
                continue;
            }
            exec_parts.push(desktop_quote(arg));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("无法创建自启动目录 {}: {}", parent.display(), error))?;
        }
        let content = format!(
            "[Desktop Entry]\nType=Application\nName=Kylin Search Indexer\nComment=Kylin file search daemon\nExec={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            exec_parts.join(" ")
        );
        fs::write(&path, content)
            .map_err(|error| format!("无法写入 {}: {}", path.display(), error))?;
        println!("已启用开机自启动: {}", path.display());
        println!("每次登录会自动运行: {}", exec_parts.join(" "));
        Ok(())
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
        let root_hex: Vec<String> = engine
            .roots
            .iter()
            .map(|root| hex_encode(&root.root_bytes))
            .collect();
        let root_text: Vec<String> = engine
            .roots
            .iter()
            .map(|root| one_line(&root.root.to_string_lossy()))
            .collect();
        let total_files: usize = engine
            .roots
            .iter()
            .map(|root| root.base.as_ref().map(|index| index.file_count()).unwrap_or(0))
            .sum();
        let total_segments: usize = engine
            .roots
            .iter()
            .map(|root| root.base.as_ref().map(|index| index.segment_count()).unwrap_or(0))
            .sum();
        let total_bytes: u64 = engine
            .roots
            .iter()
            .map(|root| root.base.as_ref().map(|index| index.index_bytes()).unwrap_or(0))
            .sum();
        let base_paths: Vec<String> = engine
            .roots
            .iter()
            .filter_map(|root| root.base_path.as_ref())
            .map(|path| one_line(&path.to_string_lossy()))
            .collect();
        lines.push(format!("roots={}", engine.roots.len()));
        lines.push(format!("root_hex={}", root_hex.join(",")));
        lines.push(format!("root={}", root_text.join(",")));
        lines.push(format!("base_files={}", total_files));
        lines.push(format!("base_segments={}", total_segments));
        lines.push(format!("base_bytes={}", total_bytes));
        lines.push(format!(
            "base_path={}",
            if base_paths.is_empty() { "-".to_string() } else { base_paths.join(",") }
        ));
        for (index, root) in engine.roots.iter().enumerate() {
            lines.push(format!(
                "root[{}].path={}",
                index,
                one_line(&root.root.to_string_lossy())
            ));
            lines.push(format!(
                "root[{}].base_files={}",
                index,
                root.base.as_ref().map(|value| value.file_count()).unwrap_or(0)
            ));
            lines.push(format!(
                "root[{}].base_segments={}",
                index,
                root.base.as_ref().map(|value| value.segment_count()).unwrap_or(0)
            ));
            lines.push(format!(
                "root[{}].base_path={}",
                index,
                root.base_path
                    .as_ref()
                    .map(|path| one_line(&path.to_string_lossy()))
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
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
        let install_autostart = args.iter().any(|arg| arg == "--install-autostart");
        let uninstall_autostart = args.iter().any(|arg| arg == "--uninstall-autostart");
        if install_autostart && uninstall_autostart {
            return Err("--install-autostart 和 --uninstall-autostart 不能同时使用".to_string());
        }
        if install_autostart || uninstall_autostart {
            return manage_autostart(&args, install_autostart);
        }
        if let Some(unknown) = args.iter().find(|argument| argument.starts_with("--")
            && !["--config", "--root", "--data-dir", "--socket", "--segment-size",
                 "--reindex-threshold", "--periodic-reindex-secs", "--reconcile-interval-secs",
                 "--install-autostart", "--uninstall-autostart"]
                .contains(&argument.as_str())
            && !argument.contains('='))
        {
            return Err(format!("未知参数 {}\n{}", unknown, USAGE));
        }

        let options = parse_options(&args)?;
        fs::create_dir_all(&options.data_dir)
            .map_err(|error| format!("无法创建数据目录 {}: {}", options.data_dir.display(), error))?;
        let data_dir = fs::canonicalize(&options.data_dir)
            .map_err(|error| format!("无法解析数据目录 {}: {}", options.data_dir.display(), error))?;

        let _instance_lock = acquire_instance_lock(&data_dir)?;
        let mut excludes = options.excludes.clone();
        for root in &options.roots {
            if root == &data_dir || root.starts_with(&data_dir) {
                return Err(format!(
                    "根目录 {} 不能位于数据目录 {} 内部（会造成自索引）",
                    root.display(),
                    data_dir.display()
                ));
            }
            if data_dir.starts_with(root) {
                // 例如根目录是 $HOME、数据目录在 ~/.local/share/kylin-search。
                excludes.push(data_dir.clone());
            }
        }
        excludes.sort();
        excludes.dedup();
        prepare_socket(&options.socket)?;

        let root_bytes_list: Vec<Vec<u8>> = options
            .roots
            .iter()
            .map(|root| ksearch::engine::normalize_root_bytes(root))
            .collect();
        let exclude_bytes: Vec<Vec<u8>> = excludes
            .iter()
            .map(|path| ksearch::engine::normalize_root_bytes(path))
            .collect();

        let (mut watcher, root_bases, generation, dir_count_for_log) =
            if let Some(snapshot) = load_latest_snapshot_multi(&options.roots, &excludes, &data_dir) {
                let generation = snapshot.generation;
                let dir_count = snapshot.dir_times.len();
                let mut watcher = Watcher::new(exclude_bytes.clone(), snapshot.dir_times)?;
                watcher.watch_dirs_from_times();
                eprintln!(
                    "[ksearchd] reusing snapshot generation={} roots={} dirs={}",
                    generation,
                    options.roots.len(),
                    dir_count
                );
                (watcher, snapshot.roots, generation, dir_count)
            } else {
                let mut watcher = Watcher::new(exclude_bytes.clone(), HashMap::new())?;
                watcher.watch_trees_initial(&root_bytes_list);
                eprintln!(
                    "[ksearchd] no reusable snapshot; building initial index for {} root(s) ...",
                    options.roots.len()
                );
                let snapshot = build_snapshot_multi(
                    &options.roots,
                    &excludes,
                    &data_dir,
                    1,
                    options.segment_size,
                )?;
                let dir_count = snapshot.dir_times.len();
                watcher.set_dir_times(snapshot.dir_times);
                (watcher, snapshot.roots, 1, dir_count)
            };

        let engine = Engine::new(root_bases);
        let shared = Arc::new(Shared {
            roots: options.roots.clone(),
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

        // 启动对账：补齐停机期间或扫描期间的变化，并给新目录补挂 watch。
        let plan = watcher.reconcile_once(&shared);
        {
            let engine = read_engine(&shared);
            let base_files: usize = engine
                .roots
                .iter()
                .map(|root| root.base.as_ref().map(|index| index.file_count()).unwrap_or(0))
                .sum();
            let base_segments: usize = engine
                .roots
                .iter()
                .map(|root| root.base.as_ref().map(|index| index.segment_count()).unwrap_or(0))
                .sum();
            eprintln!(
                "[ksearchd] ready to serve: roots={} base_files={} base_segments={} snapshot_dirs={} startup_reconcile(checked={} dirty={} missing={} new_dirs={}) watches={} watch_failures={}",
                engine.roots.len(),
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
        let root_text: Vec<String> = options
            .roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        eprintln!(
            "[ksearchd] ready: roots=[{}] socket={}",
            root_text.join(", "),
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
