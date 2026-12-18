#[cfg(target_os = "linux")]
mod platform {
    use ksearch::api;
    use ksearch::config::{parse_config, FileConfig};
    use ksearch::content::{ContentConfig, ContentService};
    use ksearch::content_extract;
    use ksearch::efu;
    use ksearch::engine::{
        build_snapshot_multi, bytes_to_path, load_latest_snapshot_multi, read_engine,
        start_reindex, write_engine, Engine, ImportedList, Shared,
    };
    use ksearch::http;
    use ksearch::index::QueryMode;
    use ksearch::inotify::Watcher;
    use ksearch::protocol::{hex_decode, hex_encode, one_line};
    use ksearch::saved::validate_name;
    use std::collections::{HashMap, HashSet};
    use std::env;
    use std::fs;
    use std::io::{BufRead, BufReader, BufWriter, Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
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
           [--http-bind <IP:端口>] [--http-token <令牌>] [--http-allow-remote]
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
  # HTTP JSON 接口默认关闭；建议只绑定回环地址
  http_bind = 127.0.0.1:8765
  # http_token = 至少8位的访问令牌（也可用 KSEARCH_HTTP_TOKEN）
  # http_allow_remote = true 必须显式打开；非回环绑定同时要求令牌

  # 内容搜索（阶段 4）：默认关闭；开启后只扫描下面指定的内容目录。
  # [content]
  # enabled = true
  # dir = ~/Documents
  # max_file_size = 10485760
  # max_index_bytes = 268435456
  # parse_timeout_secs = 10
  # scan_interval_secs = 60
  # worker_memory_mb = 256
  # types = txt,md,html,htm,docx,xlsx,pptx,odt,ods,odp,pdf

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
  --http-bind                不设置表示关闭 HTTP 接口；127.0.0.1:0 可让系统分配端口
  --http-token               HTTP Bearer 令牌（也可用环境变量 KSEARCH_HTTP_TOKEN）
  --http-allow-remote        显式确认允许监听非回环地址（同时必须设置令牌）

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
        http_bind: Option<SocketAddr>,
        http_token: Option<String>,
        http_allow_remote: bool,
        content: Option<ContentConfig>,
        config_path: Option<PathBuf>,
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

    fn build_content_config(
        file_config: &FileConfig,
        home: &Path,
    ) -> Result<Option<ContentConfig>, String> {
        if !file_config.content_enabled.unwrap_or(false) {
            return Ok(None);
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        for raw in &file_config.content_dirs {
            let expanded = expand_user_path(&raw.to_string_lossy(), home);
            let canonical = fs::canonicalize(&expanded)
                .map_err(|error| format!("内容目录不可用 {}: {}", expanded.display(), error))?;
            if !canonical.is_dir() {
                return Err(format!("内容目录不是目录: {}", canonical.display()));
            }
            if !dirs.contains(&canonical) {
                dirs.push(canonical);
            }
        }
        if dirs.is_empty() {
            return Err("[content] enabled = true 时至少需要一个 dir = <目录>".to_string());
        }
        let mut types: Vec<String> = if file_config.content_types.is_empty() {
            content_extract::SUPPORTED_TYPES
                .iter()
                .map(|value| value.to_string())
                .collect()
        } else {
            file_config.content_types.clone()
        };
        types.sort();
        types.dedup();
        for content_type in &types {
            if !content_extract::is_supported_type(content_type) {
                return Err(format!(
                    "不支持的内容类型 \"{}\"；首期支持: {}（旧版 Office 和 WPS 私有格式不在支持范围）",
                    content_type,
                    content_extract::SUPPORTED_TYPES.join(",")
                ));
            }
        }
        let max_file_size = file_config
            .content_max_file_size
            .unwrap_or(10 * 1024 * 1024);
        let max_index_bytes = file_config
            .content_max_index_bytes
            .unwrap_or(256 * 1024 * 1024);
        let parse_timeout_secs = file_config.content_parse_timeout_secs.unwrap_or(10);
        let scan_interval_secs = file_config.content_scan_interval_secs.unwrap_or(60);
        let worker_memory_mb = file_config.content_worker_memory_mb.unwrap_or(256);
        let workers = file_config.content_workers.unwrap_or(2);
        let worker_nice = file_config.content_worker_nice.unwrap_or(10);
        let throttle_ms = file_config.content_throttle_ms.unwrap_or(0);
        Ok(Some(ContentConfig {
            enabled: true,
            dirs,
            types,
            max_file_size,
            max_index_bytes,
            parse_timeout_secs,
            scan_interval_secs,
            worker_memory_mb,
            workers,
            worker_nice,
            throttle_ms,
        }))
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

        let raw_bind = arg_value(args, "--http-bind").or_else(|| file_config.http_bind.clone());
        let mut http_token = arg_value(args, "--http-token")
            .or_else(|| file_config.http_token.clone())
            .or_else(|| env::var("KSEARCH_HTTP_TOKEN").ok())
            .filter(|value| !value.trim().is_empty());
        if let Some(token) = &http_token {
            if token.chars().count() < 8 {
                return Err("HTTP 令牌长度至少为 8 个字符".to_string());
            }
        }
        let http_allow_remote = args.iter().any(|arg| arg == "--http-allow-remote")
            || file_config.http_allow_remote.unwrap_or(false);
        let http_bind = match raw_bind {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err("--http-bind 不能为空".to_string());
                }
                let normalized = if let Some(rest) = trimmed.strip_prefix("localhost:") {
                    format!("127.0.0.1:{}", rest)
                } else {
                    trimmed.to_string()
                };
                let address: SocketAddr = normalized.parse().map_err(|_| {
                    format!("--http-bind 需要 IP:端口 格式（例如 127.0.0.1:8765）: {}", raw)
                })?;
                if !address.ip().is_loopback() {
                    if !http_allow_remote {
                        return Err(format!(
                            "HTTP 绑定到非回环地址 {} 需要显式加 --http-allow-remote（或配置 http_allow_remote = true）",
                            address
                        ));
                    }
                    if http_token.is_none() {
                        return Err(format!(
                            "HTTP 绑定到非回环地址 {} 必须同时设置访问令牌（--http-token / http_token / KSEARCH_HTTP_TOKEN）",
                            address
                        ));
                    }
                }
                Some(address)
            }
            None => {
                if args.iter().any(|arg| arg == "--http-allow-remote") {
                    return Err("--http-allow-remote 需要与 --http-bind 一起使用".to_string());
                }
                http_token = None;
                None
            }
        };

        let content = build_content_config(&file_config, &home)?;

        Ok(Options {
            roots,
            excludes,
            data_dir,
            socket,
            segment_size,
            reindex_threshold,
            periodic_reindex_secs,
            reconcile_interval_secs,
            http_bind,
            http_token,
            http_allow_remote: http_allow_remote && http_bind.is_some(),
            content,
            config_path,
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

    fn lists_dir(data_dir: &Path) -> PathBuf {
        data_dir.join("lists")
    }

    fn persisted_list_path(data_dir: &Path, name: &str) -> PathBuf {
        lists_dir(data_dir).join(format!("{}.efu", hex_encode(name.as_bytes())))
    }

    fn load_persisted_lists(data_dir: &Path) -> Vec<ImportedList> {
        let mut lists: Vec<ImportedList> = Vec::new();
        let entries = match fs::read_dir(lists_dir(data_dir)) {
            Ok(value) => value,
            Err(_) => return lists,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("efu") {
                continue;
            }
            let stem = match path.file_stem().and_then(|value| value.to_str()) {
                Some(value) => value,
                None => continue,
            };
            let name = match hex_decode(stem).ok().and_then(|bytes| String::from_utf8(bytes).ok()) {
                Some(value) => value,
                None => {
                    eprintln!("[ksearchd] 忽略无法识别的导入列表文件: {}", path.display());
                    continue;
                }
            };
            match efu::parse_efu_file(&path) {
                Ok(entries) => {
                    eprintln!(
                        "[ksearchd] loaded imported list name={:?} entries={}",
                        name,
                        entries.len()
                    );
                    lists.push(ImportedList::new(name, entries));
                }
                Err(error) => {
                    eprintln!(
                        "[ksearchd] 忽略损坏的导入列表 {}: {}",
                        path.display(),
                        error
                    );
                }
            }
        }
        lists.sort_by(|left, right| left.name.cmp(&right.name));
        lists
    }

    fn import_list(shared: &Arc<Shared>, name_hex: &str, path_hex: &str) -> Result<String, String> {
        let name_bytes = hex_decode(name_hex)?;
        let raw_name = String::from_utf8(name_bytes)
            .map_err(|_| "列表名称必须是 UTF-8".to_string())?;
        let name = validate_name(&raw_name)?;
        let path_bytes = hex_decode(path_hex)?;
        let source_path = bytes_to_path(&path_bytes);
        let bytes = fs::read(&source_path)
            .map_err(|error| format!("无法读取 {}: {}", source_path.display(), error))?;
        let entries = efu::parse_efu_bytes(&bytes)
            .map_err(|error| format!("{}: {}", source_path.display(), error))?;
        let list = ImportedList::new(name.clone(), entries);
        let summary = format!(
            "entries={} files={} dirs={}",
            list.entries.len(),
            list.file_count,
            list.dir_count
        );
        let dir = lists_dir(&shared.data_dir);
        fs::create_dir_all(&dir)
            .map_err(|error| format!("无法创建导入列表目录 {}: {}", dir.display(), error))?;
        let target = persisted_list_path(&shared.data_dir, &name);
        let temp = PathBuf::from(format!("{}.tmp.{}.efu", target.display(), process::id()));
        fs::write(&temp, &bytes)
            .map_err(|error| format!("无法写入导入列表缓存 {}: {}", temp.display(), error))?;
        if let Err(error) = fs::rename(&temp, &target) {
            let _ = fs::remove_file(&temp);
            return Err(format!("无法保存导入列表 {}: {}", target.display(), error));
        }
        write_engine(shared).add_list(list);
        Ok(summary)
    }

    fn unimport_list(shared: &Arc<Shared>, name_hex: &str) -> Result<String, String> {
        let name_bytes = hex_decode(name_hex)?;
        let name = String::from_utf8(name_bytes)
            .map_err(|_| "列表名称必须是 UTF-8".to_string())?;
        let removed = write_engine(shared).remove_list(&name);
        if !removed {
            return Err(format!("导入列表不存在: {}", name));
        }
        let path = persisted_list_path(&shared.data_dir, &name);
        match fs::remove_file(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => eprintln!("[ksearchd] 无法删除导入列表缓存 {}: {}", path.display(), error),
        }
        Ok(format!("unimported name={}", one_line(&name)))
    }

    fn content_status_lines(shared: &Shared) -> Vec<String> {
        if let Some(content) = shared.content_service() {
            content.status_lines()
        } else {
            vec![
                "content_enabled=false".to_string(),
                "content_scanning=false".to_string(),
                "content_generation=0".to_string(),
                "content_scan_count=0".to_string(),
                "content_indexed=0".to_string(),
                "content_errors=0".to_string(),
                "content_skipped=0".to_string(),
                "content_used_bytes=0".to_string(),
                "content_quota_bytes=0".to_string(),
                "content_types=".to_string(),
                format!(
                    "content_unsupported_types={}",
                    content_extract::UNSUPPORTED_TYPES.join(",")
                ),
                "content_dir_count=0".to_string(),
                "content_last_scan_unix=0".to_string(),
                "content_last_scan_ms=0".to_string(),
                "content_last_error=".to_string(),
            ]
        }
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
        lines.push(format!("paused={}", shared.paused.load(Ordering::Relaxed)));
        lines.push(format!("generation={}", shared.generation.load(Ordering::Relaxed)));
        lines.push(format!("reindex_count={}", shared.reindex_count.load(Ordering::Relaxed)));
        lines.push(format!("reindex_failures={}", shared.reindex_failures.load(Ordering::Relaxed)));
        lines.push(format!("reconcile_count={}", shared.reconcile_count.load(Ordering::Relaxed)));
        lines.push(format!("queries={}", shared.queries.load(Ordering::Relaxed)));
        lines.push(format!("reindex_threshold={}", shared.reindex_threshold));
        lines.push(format!("segment_size={}", shared.segment_size));
        lines.push(format!("protocol={}", api::PROTOCOL_VERSION));
        lines.push(format!("daemon_version={}", api::DAEMON_VERSION));
        lines.push(format!("http_enabled={}", shared.http_bind.is_some()));
        lines.push(format!(
            "http_bind={}",
            shared
                .http_bind
                .as_deref()
                .map(one_line)
                .unwrap_or_else(|| "-".to_string())
        ));
        lines.push(format!("http_allow_remote={}", shared.http_allow_remote));
        lines.push(format!("http_token_required={}", shared.http_token_required));
        lines.push(format!("list_count={}", engine.lists.len()));
        for (index, list) in engine.lists.iter().enumerate() {
            lines.push(format!("list[{}].name={}", index, one_line(&list.name)));
            lines.push(format!("list[{}].entries={}", index, list.entries.len()));
            lines.push(format!("list[{}].files={}", index, list.file_count));
            lines.push(format!("list[{}].dirs={}", index, list.dir_count));
        }
        lines.extend(content_status_lines(shared));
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

    fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
        if left.len() != right.len() {
            return false;
        }
        let mut diff = 0u8;
        for (a, b) in left.iter().zip(right.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }

    fn http_authorized(request: &http::HttpRequest, token: Option<&str>) -> bool {
        let expected = match token {
            Some(value) => value,
            None => return true,
        };
        if let Some(header) = request.header("authorization") {
            if let Some((scheme, value)) = header.split_once(' ') {
                if scheme.eq_ignore_ascii_case("bearer")
                    && constant_time_eq(value.trim().as_bytes(), expected.as_bytes())
                {
                    return true;
                }
            }
        }
        if let Some(value) = request.param("token") {
            if constant_time_eq(value.as_bytes(), expected.as_bytes()) {
                return true;
            }
        }
        false
    }

    fn parse_http_usize(
        raw: Option<&str>,
        default: usize,
        min: usize,
        max: usize,
        name: &str,
    ) -> Result<usize, String> {
        let value = match raw {
            Some(text) => text
                .parse::<usize>()
                .map_err(|_| format!("{} 必须是整数", name))?,
            None => default,
        };
        if value < min || value > max {
            return Err(format!("{} 取值范围为 {}..{}", name, min, max));
        }
        Ok(value)
    }

    fn read_http_request(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
        let mut data: Vec<u8> = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            if data.len() > 64 * 1024 {
                return Err("HTTP 请求头过大".to_string());
            }
            let count = stream
                .read(&mut buffer)
                .map_err(|error| format!("读取 HTTP 请求失败: {}", error))?;
            if count == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..count]);
            if data.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        if data.is_empty() {
            return Err("空请求".to_string());
        }
        Ok(data)
    }

    fn send_http_json(
        stream: &mut TcpStream,
        status: u16,
        body: &str,
        extra_headers: &[(&str, &str)],
    ) {
        let bytes = http::response(
            status,
            "application/json; charset=utf-8",
            body,
            extra_headers,
        );
        let _ = stream.write_all(&bytes);
        let _ = stream.flush();
    }

    fn handle_http_client(mut stream: TcpStream, shared: Arc<Shared>, token: Option<String>) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let raw = match read_http_request(&mut stream) {
            Ok(value) => value,
            Err(error) => {
                send_http_json(
                    &mut stream,
                    400,
                    &api::error_json(Some("http"), &error),
                    &[],
                );
                return;
            }
        };
        let request = match http::parse_request(&raw) {
            Ok(value) => value,
            Err(error) => {
                send_http_json(
                    &mut stream,
                    400,
                    &api::error_json(Some("http"), &error),
                    &[],
                );
                return;
            }
        };
        if request.method != "GET" {
            send_http_json(
                &mut stream,
                405,
                &api::error_json(Some("http"), "只支持 GET"),
                &[("Allow", "GET")],
            );
            return;
        }
        if !http_authorized(&request, token.as_deref()) {
            send_http_json(
                &mut stream,
                401,
                &api::error_json(Some("http"), "未授权：需要 Bearer 令牌或 token 查询参数"),
                &[("WWW-Authenticate", "Bearer")],
            );
            return;
        }
        match request.path.as_str() {
            "/v1/health" | "/v1/ping" => {
                send_http_json(&mut stream, 200, &api::health_json(), &[]);
            }
            "/v1/status" => {
                let lines = status_lines(&shared);
                send_http_json(
                    &mut stream,
                    200,
                    &api::status_lines_to_json(&lines),
                    &[],
                );
            }
            "/v1/lists" => {
                let lists = {
                    let engine = read_engine(&shared);
                    engine
                        .lists
                        .iter()
                        .map(|list| {
                            (
                                list.name.clone(),
                                list.entries.len(),
                                list.file_count,
                                list.dir_count,
                            )
                        })
                        .collect::<Vec<_>>()
                };
                send_http_json(&mut stream, 200, &api::lists_json(&lists), &[]);
            }
            "/v1/content" => {
                let query = match request.param("q") {
                    Some(value) if !value.is_empty() => value.to_string(),
                    _ => {
                        send_http_json(
                            &mut stream,
                            400,
                            &api::error_json(Some("content"), "缺少非空的 q 参数"),
                            &[],
                        );
                        return;
                    }
                };
                let limit = match parse_http_usize(request.param("limit"), 50, 1, 100_000, "limit")
                {
                    Ok(value) => value,
                    Err(error) => {
                        send_http_json(
                            &mut stream,
                            400,
                            &api::error_json(Some("content"), &error),
                            &[],
                        );
                        return;
                    }
                };
                let content = match shared.content_service() {
                    Some(value) => value,
                    None => {
                        send_http_json(
                            &mut stream,
                            400,
                            &api::error_json(Some("content"), "内容索引未启用"),
                            &[],
                        );
                        return;
                    }
                };
                let started = Instant::now();
                let hits = content.search(&query, limit);
                shared.queries.fetch_add(1, Ordering::Relaxed);
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let body = api::content_search_json(&query, limit, elapsed_ms, &hits);
                send_http_json(&mut stream, 200, &body, &[]);
            }
            "/v1/content/status" => {
                let lines = content_status_lines(&shared);
                let body = api::status_lines_to_json_as(&lines, "content-status");
                send_http_json(&mut stream, 200, &body, &[]);
            }
            "/v1/search" => {
                let query = match request.param("q") {
                    Some(value) if !value.is_empty() => value.to_string(),
                    _ => {
                        send_http_json(
                            &mut stream,
                            400,
                            &api::error_json(Some("search"), "缺少非空的 q 参数"),
                            &[],
                        );
                        return;
                    }
                };
                let limit = match parse_http_usize(request.param("limit"), 50, 1, 100_000, "limit")
                {
                    Ok(value) => value,
                    Err(error) => {
                        send_http_json(
                            &mut stream,
                            400,
                            &api::error_json(Some("search"), &error),
                            &[],
                        );
                        return;
                    }
                };
                let threads =
                    match parse_http_usize(request.param("threads"), 0, 0, 64, "threads") {
                        Ok(value) => value,
                        Err(error) => {
                            send_http_json(
                                &mut stream,
                                400,
                                &api::error_json(Some("search"), &error),
                                &[],
                            );
                            return;
                        }
                    };
                let started = Instant::now();
                let result = {
                    let engine = read_engine(&shared);
                    match shared.content_service() {
                        Some(content) => {
                            let content_index = content.index_read();
                            engine.search_with_content(
                                &query,
                                limit,
                                resolve_threads(threads),
                                Some(&content_index),
                            )
                        }
                        None => engine.search(&query, limit, resolve_threads(threads)),
                    }
                };
                match result {
                    Ok(hits) => {
                        shared.queries.fetch_add(1, Ordering::Relaxed);
                        let elapsed_ms = started.elapsed().as_millis() as u64;
                        let body = api::search_json(
                            "search",
                            &query,
                            limit,
                            threads,
                            elapsed_ms,
                            &hits,
                        );
                        send_http_json(&mut stream, 200, &body, &[]);
                    }
                    Err(error) => {
                        send_http_json(
                            &mut stream,
                            400,
                            &api::error_json(Some("search"), &error),
                            &[],
                        );
                    }
                }
            }
            other => {
                send_http_json(
                    &mut stream,
                    404,
                    &api::error_json(Some("http"), &format!("未知路径 {}", other)),
                    &[],
                );
            }
        }
    }

    fn http_server(listener: TcpListener, shared: Arc<Shared>, token: Option<String>) {
        for connection in listener.incoming() {
            match connection {
                Ok(stream) => {
                    let shared = Arc::clone(&shared);
                    let token = token.clone();
                    thread::spawn(move || handle_http_client(stream, shared, token));
                }
                Err(error) => {
                    eprintln!("[ksearchd] http accept failed: {}", error);
                    thread::sleep(Duration::from_millis(100));
                }
            }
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
                "RELOAD" => {
                    let config_path = shared
                        .config_path
                        .clone()
                        .ok_or_else(|| "守护进程未通过配置文件启动，无法热重载".to_string())?;
                    let text = fs::read_to_string(&config_path).map_err(|error| {
                        format!("无法读取配置文件 {}: {}", config_path.display(), error)
                    })?;
                    let file_config = parse_config(&text)
                        .map_err(|error| format!("配置文件 {}: {}", config_path.display(), error))?;
                    let home = env_path("HOME")
                        .ok_or_else(|| "环境变量 HOME 未设置，无法热重载".to_string())?;
                    let mut new_roots: Vec<PathBuf> = Vec::new();
                    let mut seen_roots: HashSet<PathBuf> = HashSet::new();
                    for raw in &file_config.roots {
                        let expanded = expand_user_path(&raw.to_string_lossy(), &home);
                        let canonical = fs::canonicalize(&expanded)
                            .map_err(|error| format!("根目录不可用 {}: {}", expanded.display(), error))?;
                        if !canonical.is_dir() {
                            return Err(format!("根路径不是目录: {}", canonical.display()));
                        }
                        if seen_roots.insert(canonical.clone()) {
                            new_roots.push(canonical);
                        }
                    }
                    if new_roots.is_empty() {
                        return Err("至少需要一个根目录".to_string());
                    }
                    if new_roots != shared.roots {
                        return Err("根目录变化需要重启守护进程".to_string());
                    }
                    if let Some(raw) = &file_config.data_dir {
                        let candidate = clean_lexical(expand_user_path(&raw.to_string_lossy(), &home));
                        if candidate != shared.data_dir {
                            return Err("data_dir 变化需要重启守护进程".to_string());
                        }
                    }
                    let mut new_excludes: Vec<PathBuf> = Vec::new();
                    for raw in &file_config.excludes {
                        let expanded = expand_user_path(raw, &home);
                        if expanded.is_absolute() {
                            new_excludes.push(clean_lexical(expanded));
                        } else {
                            for root in &new_roots {
                                new_excludes.push(clean_lexical(root.join(raw)));
                            }
                        }
                    }
                    for root in &new_roots {
                        if shared.data_dir.starts_with(root) {
                            new_excludes.push(shared.data_dir.clone());
                        }
                    }
                    new_excludes.sort();
                    new_excludes.dedup();
                    if new_excludes != shared.excludes {
                        return Err("exclude 规则变化需要重启守护进程".to_string());
                    }
                    let new_config = build_content_config(&file_config, &home)?;
                    if let Some(old) = shared.content_service() {
                        old.stop();
                        let started = Instant::now();
                        while !old.manager_done() && started.elapsed() < Duration::from_secs(10) {
                            thread::sleep(Duration::from_millis(20));
                        }
                        if !old.manager_done() {
                            return Err("旧内容扫描正在停止，请稍后重试".to_string());
                        }
                    }
                    let new_service = new_config
                        .map(|config| ContentService::load(config, shared.data_dir.clone()));
                    if shared.paused.load(Ordering::SeqCst) {
                        if let Some(service) = &new_service {
                            service.set_paused(true);
                        }
                    }
                    shared.replace_content(new_service.clone());
                    if let Some(service) = new_service {
                        ContentService::spawn_manager(service);
                    }
                    writeln!(
                        writer,
                        "OK config_reloaded content={}",
                        if shared.content_service().is_some() {
                            "on"
                        } else {
                            "off"
                        }
                    )
                    .map_err(|error| error.to_string())?;
                }
                "PING" => {
                    writeln!(writer, "PONG").map_err(|error| error.to_string())?;
                }
                "VERSION" => {
                    writeln!(
                        writer,
                        "OK protocol={} schema={} daemon={}",
                        api::PROTOCOL_VERSION,
                        api::SCHEMA_VERSION,
                        api::DAEMON_VERSION
                    )
                    .map_err(|error| error.to_string())?;
                }
                "PAUSE" => {
                    shared.paused.store(true, Ordering::SeqCst);
                    if let Some(content) = shared.content_service() {
                        content.set_paused(true);
                    }
                    writeln!(writer, "OK paused").map_err(|error| error.to_string())?;
                }
                "RESUME" => {
                    shared.paused.store(false, Ordering::SeqCst);
                    if let Some(content) = shared.content_service() {
                        content.set_paused(false);
                    }
                    writeln!(writer, "OK resumed").map_err(|error| error.to_string())?;
                }
                "REFRESH" => {
                    if shared.paused.load(Ordering::SeqCst) {
                        return Err("索引已暂停，先执行 RESUME".to_string());
                    }
                    let before = shared.refresh_done.load(Ordering::SeqCst);
                    shared.refresh_requested.store(true, Ordering::SeqCst);
                    let started = Instant::now();
                    loop {
                        if shared.refresh_done.load(Ordering::SeqCst) > before {
                            break;
                        }
                        if shared.paused.load(Ordering::SeqCst) {
                            shared.refresh_requested.store(false, Ordering::SeqCst);
                            return Err("索引已暂停，先执行 RESUME".to_string());
                        }
                        if started.elapsed() > Duration::from_secs(60) {
                            return Err("refresh 超时".to_string());
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    if let Some(content) = shared.content_service() {
                        content.request_scan();
                    }
                    writeln!(writer, "OK refreshed").map_err(|error| error.to_string())?;
                }
                "CONTENT_STATUS" => {
                    writeln!(writer, "OK").map_err(|error| error.to_string())?;
                    for line in content_status_lines(&shared) {
                        writeln!(writer, "{}", line).map_err(|error| error.to_string())?;
                    }
                    writeln!(writer, "END").map_err(|error| error.to_string())?;
                }
                "CONTENT_RESET" => {
                    match shared.content_service() {
                        Some(content) => {
                            content.reset_index()?;
                            writeln!(writer, "OK content_reset")
                                .map_err(|error| error.to_string())?;
                        }
                        None => return Err("内容索引未启用".to_string()),
                    }
                }
                "PREVIEW" => {
                    if parts.len() != 2 && parts.len() != 3 {
                        return Err("用法: PREVIEW <hex-path> [<hex-query>]".to_string());
                    }
                    let path = hex_decode(parts[1])?;
                    let content = match shared.content_service() {
                        Some(value) => value,
                        None => return Err("内容索引未启用".to_string()),
                    };
                    let mut content_queries: Vec<String> = Vec::new();
                    if parts.len() == 3 {
                        if let Ok(query_bytes) = hex_decode(parts[2]) {
                            if let Ok(query_text) = String::from_utf8(query_bytes) {
                                if let Ok(parsed) = ksearch::query::parse_query_full(&query_text) {
                                    if let Ok(prepared) = ksearch::query::PreparedQuery::new(parsed) {
                                        content_queries = prepared.content_queries().to_vec();
                                    }
                                }
                            }
                        }
                    }
                    let preview = if content_queries.is_empty() {
                        content.preview(&path, 1600)
                    } else {
                        content.preview_with_queries(&path, &content_queries, 1600)
                    };
                    match preview {
                        Some(text) => {
                            writeln!(writer, "OK {}", hex_encode(text.as_bytes()))
                                .map_err(|error| error.to_string())?;
                        }
                        None => return Err("该文件没有可用的内容索引文本".to_string()),
                    }
                }
                "CONTENT_RETRY" => {
                    if parts.len() != 2 {
                        return Err("用法: CONTENT_RETRY <hex-path>".to_string());
                    }
                    let path = hex_decode(parts[1])?;
                    let content = match shared.content_service() {
                        Some(value) => value,
                        None => return Err("内容索引未启用".to_string()),
                    };
                    content.request_retry(path);
                    writeln!(writer, "OK content_retry_requested")
                        .map_err(|error| error.to_string())?;
                }
                "CONTENT_REINDEX" => {
                    if shared.paused.load(Ordering::SeqCst) {
                        return Err("索引已暂停，先执行 RESUME".to_string());
                    }
                    match shared.content_service() {
                        Some(content) => {
                            content.request_scan();
                            writeln!(writer, "OK content_scan_requested")
                                .map_err(|error| error.to_string())?;
                        }
                        None => return Err("内容索引未启用".to_string()),
                    }
                }
                "CONTENT" => {
                    if parts.len() != 3 {
                        return Err("用法: CONTENT <limit> <hex-query>".to_string());
                    }
                    let limit: usize = parts[1]
                        .parse()
                        .map_err(|_| "limit 必须是整数".to_string())?;
                    if limit == 0 || limit > 100_000 {
                        return Err("limit 取值范围为 1..100000".to_string());
                    }
                    let query_bytes = hex_decode(parts[2])?;
                    let query = String::from_utf8(query_bytes)
                        .map_err(|_| "查询文本必须是 UTF-8".to_string())?;
                    let content = match shared.content_service() {
                        Some(value) => value,
                        None => return Err("内容索引未启用".to_string()),
                    };
                    let hits = content.search(&query, limit);
                    shared.queries.fetch_add(1, Ordering::Relaxed);
                    writeln!(writer, "OK {}", hits.len()).map_err(|error| error.to_string())?;
                    for hit in &hits {
                        writeln!(
                            writer,
                            "CHIT {} {} {} {} {:.4} {} {}",
                            hit.size,
                            hit.mtime_ns,
                            hit.ext,
                            if hit.truncated { 1 } else { 0 },
                            hit.score,
                            hex_encode(&hit.path),
                            hex_encode(hit.snippet.as_bytes())
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    writeln!(writer, "END").map_err(|error| error.to_string())?;
                }
                "LISTS" => {
                    let lists: Vec<(String, usize, usize, usize)> = {
                        let engine = read_engine(&shared);
                        engine
                            .lists
                            .iter()
                            .map(|list| {
                                (
                                    list.name.clone(),
                                    list.entries.len(),
                                    list.file_count,
                                    list.dir_count,
                                )
                            })
                            .collect()
                    };
                    writeln!(writer, "OK {}", lists.len()).map_err(|error| error.to_string())?;
                    for (name, entries, files, dirs) in &lists {
                        writeln!(
                            writer,
                            "LIST {} {} {} {}",
                            hex_encode(name.as_bytes()),
                            entries,
                            files,
                            dirs
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    writeln!(writer, "END").map_err(|error| error.to_string())?;
                }
                "IMPORT" => {
                    if parts.len() != 3 {
                        return Err("用法: IMPORT <hex-name> <hex-path>".to_string());
                    }
                    let summary = import_list(&shared, parts[1], parts[2])?;
                    writeln!(writer, "OK {}", summary).map_err(|error| error.to_string())?;
                }
                "UNIMPORT" => {
                    if parts.len() != 2 {
                        return Err("用法: UNIMPORT <hex-name>".to_string());
                    }
                    let summary = unimport_list(&shared, parts[1])?;
                    writeln!(writer, "OK {}", summary).map_err(|error| error.to_string())?;
                }
                "EXPORT" => {
                    let entries = {
                        let engine = read_engine(&shared);
                        engine.export_efu_entries()
                    };
                    writeln!(writer, "OK {}", entries.len()).map_err(|error| error.to_string())?;
                    for entry in &entries {
                        writeln!(
                            writer,
                            "ENTRY {} {} {} {} {} {}",
                            if entry.is_dir { "dir" } else { "file" },
                            entry.size,
                            entry.mtime_ns,
                            entry.created_ns,
                            entry.attributes,
                            hex_encode(&entry.path)
                        )
                        .map_err(|error| error.to_string())?;
                    }
                    writeln!(writer, "END").map_err(|error| error.to_string())?;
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
                            api::hit_source_token(hit),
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
                        match shared.content_service() {
                            Some(content) => {
                                let content_index = content.index_read();
                                engine.search_with_content(
                                    &query,
                                    limit,
                                    threads,
                                    Some(&content_index),
                                )?
                            }
                            None => engine.search(&query, limit, threads)?,
                        }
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
                            api::hit_source_token(hit),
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
                    if shared.paused.load(Ordering::SeqCst) {
                        return Err("索引已暂停，先执行 RESUME".to_string());
                    }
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
                    let _ = fs::remove_file(&shared.socket_path);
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
        if args.iter().any(|argument| argument == "--content-worker") {
            if args.iter().any(|argument| argument != "--content-worker") {
                return Err("--content-worker 是内部参数，不能和其他参数一起使用".to_string());
            }
            return ksearch::content::run_worker();
        }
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
                 "--http-bind", "--http-token", "--http-allow-remote",
                 "--install-autostart", "--uninstall-autostart"]
                .contains(&argument.as_str())
            && !argument.contains('='))
        {
            return Err(format!("未知参数 {}\n{}", unknown, USAGE));
        }

        let options = parse_options(&args)?;
        if let Some(config) = &options.content {
            for dir in &config.dirs {
                if !options
                    .roots
                    .iter()
                    .any(|root| dir == root || dir.starts_with(root))
                {
                    eprintln!(
                        "[ksearchd] 警告: 内容目录 {} 不在普通索引根目录内，内容命中不会出现在 search 结果中（可用 content 命令单独查询）",
                        dir.display()
                    );
                }
            }
        }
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

        let http_listener = match options.http_bind {
            Some(address) => {
                let listener = TcpListener::bind(address)
                    .map_err(|error| format!("无法监听 HTTP {}: {}", address, error))?;
                let actual = listener
                    .local_addr()
                    .map_err(|error| format!("无法读取 HTTP 监听地址: {}", error))?;
                Some((listener, actual))
            }
            None => None,
        };
        let http_bind_text = http_listener.as_ref().map(|(_, actual)| actual.to_string());
        let http_token_required = options.http_bind.is_some() && options.http_token.is_some();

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

        let mut engine = Engine::new(root_bases);
        for list in load_persisted_lists(&data_dir) {
            engine.add_list(list);
        }
        let content_service = options
            .content
            .as_ref()
            .map(|config| ContentService::load(config.clone(), data_dir.clone()));
        let shared = Arc::new(Shared {
            roots: options.roots.clone(),
            data_dir: data_dir.clone(),
            segment_size: options.segment_size,
            reindex_threshold: options.reindex_threshold,
            excludes,
            excludes_bytes: exclude_bytes,
            engine: RwLock::new(engine),
            rebuilding: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            refresh_requested: AtomicBool::new(false),
            refresh_done: AtomicU64::new(0),
            generation: AtomicU64::new(generation),
            queries: AtomicU64::new(0),
            reindex_count: AtomicU64::new(0),
            reindex_failures: AtomicU64::new(0),
            reconcile_count: AtomicU64::new(0),
            http_bind: http_bind_text.clone(),
            http_token_required,
            http_allow_remote: options.http_allow_remote,
            content: RwLock::new(content_service.clone()),
            config_path: options.config_path.clone(),
            socket_path: options.socket.clone(),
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
        if let Some(service) = content_service {
            eprintln!(
                "[ksearchd] content search enabled: dirs={} types={}",
                service.config.dirs.len(),
                service.config.types.join(",")
            );
            ContentService::spawn_manager(service);
        }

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
        if let Some((http_listener, actual)) = http_listener {
            eprintln!(
                "[ksearchd] http listening on http://{} (token_required={}, loopback={})",
                actual,
                options.http_token.is_some(),
                actual.ip().is_loopback()
            );
            if !actual.ip().is_loopback() {
                eprintln!(
                    "[ksearchd] 警告: HTTP 正在监听非回环地址 {}；查询内容和文件名会以明文传输，请确认网络边界并妥善保管访问令牌",
                    actual
                );
            }
            let shared_http = Arc::clone(&shared);
            let token_for_thread = options.http_token.clone();
            thread::spawn(move || http_server(http_listener, shared_http, token_for_thread));
        }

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
