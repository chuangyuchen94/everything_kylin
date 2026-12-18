#[cfg(target_os = "linux")]
mod platform {
    use ksearch::api;
    use ksearch::config::{parse_config, serialize_config, FileConfig};
    use ksearch::content::ContentMatch;
    use ksearch::engine::QueryHit;
    use ksearch::efu::{self, EfuEntry};
    use ksearch::protocol::{hex_decode, hex_encode, one_line};
    use ksearch::saved::{self, SavedSearch};
    use std::env;
    use std::fs;
    use std::io::{BufRead, BufReader, BufWriter, Write};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const USAGE: &str = "\
ksearchctl — 麒麟文件搜索命令行客户端

用法:
  ksearchctl [--socket <路径>] [--json] [--saved-file <文件>] <命令> ...

搜索:
  ksearchctl search [--limit 50] [--threads 0] <查询表达式...>
  ksearchctl query [--mode auto|prefix|substring|scan] [--limit 50] [--threads 0] <查询文本...>

状态与索引控制:
  ksearchctl status
  ksearchctl doctor            # 诊断摘要（不输出文件名/根目录路径）
  ksearchctl pause | resume | refresh
  ksearchctl reload            # 热重载内容搜索配置（根目录/exclude 变化仍需重启）
  ksearchctl reindex
  ksearchctl ping | shutdown
  ksearchctl version

EFU 文件列表:
  ksearchctl lists
  ksearchctl import-efu <文件> [--name <名称>]
  ksearchctl export-efu <输出文件>
  ksearchctl unimport-efu <名称>

内容搜索（需在配置 [content] 中启用）:
  ksearchctl content [--limit 50] <关键词或短语...>
  ksearchctl content-status
  ksearchctl content-reindex
  ksearchctl content-retry <文件路径>   # 立即重试单个文件的内容解析
  ksearchctl content-reset     # 清空内容索引后重扫

保存的搜索（与界面共享 ~/.config/kylin-search/saved.tsv）:
  ksearchctl saved list
  ksearchctl saved add <名称> <查询...>
  ksearchctl saved remove <名称>
  ksearchctl saved run <名称> [--limit 50] [--threads 0]

配置里的索引目录（修改后重启守护进程生效）:
  ksearchctl roots list
  ksearchctl roots add <目录> [--config <配置文件>]
  ksearchctl roots remove <目录> [--config <配置文件>]

全局选项:
  --socket <路径>      默认 $XDG_RUNTIME_DIR/kylin-search.sock
  --json               输出稳定 JSON（schema_version=1）
  --saved-file <文件>  覆盖保存的搜索文件路径

查询语法：空格 AND、| OR、! NOT、引号、通配符 * ?、ext: type: size: dm: path:
regex: content: sort: order:；详情见 README。
";

    struct Context {
        json: bool,
        socket: Option<PathBuf>,
        saved_file: Option<PathBuf>,
    }

    enum ReqErr {
        Local(String),
        Daemon(String),
    }

    impl ReqErr {
        fn message(&self) -> &str {
            match self {
                ReqErr::Local(value) | ReqErr::Daemon(value) => value,
            }
        }
    }

    struct Reply {
        reader: BufReader<UnixStream>,
        first: String,
    }

    fn default_socket() -> Result<PathBuf, String> {
        match env::var_os("XDG_RUNTIME_DIR") {
            Some(value) if !value.is_empty() => Ok(PathBuf::from(value).join("kylin-search.sock")),
            _ => Err("未设置 XDG_RUNTIME_DIR，请使用 --socket 指定守护进程的 socket 路径".to_string()),
        }
    }

    fn socket_path(ctx: &Context) -> Result<PathBuf, String> {
        match &ctx.socket {
            Some(value) => Ok(value.clone()),
            None => default_socket(),
        }
    }

    fn saved_path(ctx: &Context) -> Result<PathBuf, String> {
        if let Some(value) = &ctx.saved_file {
            return Ok(value.clone());
        }
        if let Some(value) = env::var_os("KSEARCH_SAVED_FILE") {
            if !value.is_empty() {
                return Ok(PathBuf::from(value));
            }
        }
        saved::default_saved_path()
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

    fn report_request_error(ctx: &Context, command: &str, error: ReqErr) -> i32 {
        let message = error.message().to_string();
        if ctx.json {
            println!("{}", api::error_json(Some(command), &message));
        } else {
            eprintln!("错误: {}", message);
        }
        match error {
            ReqErr::Daemon(_) => 1,
            ReqErr::Local(_) => 2,
        }
    }

    fn send_request(socket: &Path, request: &str) -> Result<Reply, ReqErr> {
        let stream = UnixStream::connect(socket)
            .map_err(|error| ReqErr::Local(format!("无法连接 {}: {}", socket.display(), error)))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        {
            let mut writer = BufWriter::new(
                stream
                    .try_clone()
                    .map_err(|error| ReqErr::Local(error.to_string()))?,
            );
            writeln!(writer, "{}", request).map_err(|error| ReqErr::Local(error.to_string()))?;
            writer.flush().map_err(|error| ReqErr::Local(error.to_string()))?;
        }
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        let count = reader
            .read_line(&mut first)
            .map_err(|error| ReqErr::Local(error.to_string()))?;
        if count == 0 {
            return Err(ReqErr::Local("守护进程没有返回任何内容".to_string()));
        }
        let first = first.trim_end_matches(['\r', '\n']).to_string();
        if let Some(message) = first.strip_prefix("ERR ") {
            return Err(ReqErr::Daemon(message.to_string()));
        }
        Ok(Reply { reader, first })
    }

    fn read_until_end(reader: &mut BufReader<UnixStream>) -> Result<Vec<String>, String> {
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            let count = reader.read_line(&mut line).map_err(|error| error.to_string())?;
            if count == 0 {
                return Err("响应在 END 之前中断".to_string());
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line == "END" {
                break;
            }
            lines.push(line.to_string());
        }
        Ok(lines)
    }

    fn parse_declared_count(first: &str) -> Result<usize, String> {
        first
            .strip_prefix("OK ")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .ok_or_else(|| format!("无法解析守护进程响应: {}", one_line(first)))
    }

    fn parse_hit(line: &str, legacy: bool) -> Option<QueryHit> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if legacy {
            if fields.len() != 5 || fields[0] != "HIT" {
                return None;
            }
            Some(QueryHit {
                size: fields[1].parse().ok()?,
                mtime_ns: fields[2].parse().ok()?,
                from_delta: fields[3] == "d",
                from_list: fields[3] == "e",
                is_dir: false,
                path: hex_decode(fields[4]).ok()?,
            })
        } else {
            if fields.len() != 6 || fields[0] != "HIT" {
                return None;
            }
            Some(QueryHit {
                is_dir: fields[1] == "dir",
                size: fields[2].parse().ok()?,
                mtime_ns: fields[3].parse().ok()?,
                from_delta: fields[4] == "d",
                from_list: fields[4] == "e",
                path: hex_decode(fields[5]).ok()?,
            })
        }
    }

    enum SearchFlavor<'a> {
        Query { mode: &'a str },
        Search,
        SavedRun { name: &'a str },
    }

    fn perform_search(
        ctx: &Context,
        command: &str,
        query: &str,
        limit: usize,
        threads: usize,
        flavor: SearchFlavor<'_>,
    ) -> Result<i32, String> {
        let legacy = matches!(flavor, SearchFlavor::Query { .. });
        let request = match &flavor {
            SearchFlavor::Query { mode } => format!(
                "QUERY {} {} {} {}",
                mode,
                limit,
                threads,
                hex_encode(query.as_bytes())
            ),
            SearchFlavor::Search | SearchFlavor::SavedRun { .. } => format!(
                "SEARCH {} {} {}",
                limit,
                threads,
                hex_encode(query.as_bytes())
            ),
        };
        let socket = socket_path(ctx)?;
        let started = Instant::now();
        let mut reply = match send_request(&socket, &request) {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, command, error)),
        };
        let declared = match parse_declared_count(&reply.first) {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, command, ReqErr::Local(error))),
        };
        let mut hits: Vec<QueryHit> = Vec::new();
        loop {
            let mut line = String::new();
            let count = reply
                .reader
                .read_line(&mut line)
                .map_err(|error| error.to_string())?;
            if count == 0 {
                return Err("响应在 END 之前中断".to_string());
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line == "END" {
                break;
            }
            if !line.starts_with("HIT ") {
                continue;
            }
            if let Some(hit) = parse_hit(line, legacy) {
                hits.push(hit);
            }
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        if ctx.json {
            let body = match &flavor {
                SearchFlavor::SavedRun { name } => {
                    api::saved_run_json(query, name, limit, threads, elapsed_ms, &hits)
                }
                _ => api::search_json(command, query, limit, threads, elapsed_ms, &hits),
            };
            println!("{}", body);
        } else {
            for hit in &hits {
                let source = api::hit_source(hit);
                let path = String::from_utf8_lossy(&hit.path);
                if legacy {
                    println!(
                        "{}\t{}\t{}\t{}",
                        source,
                        hit.size,
                        hit.mtime_ns,
                        escape_for_terminal(&path)
                    );
                } else {
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        if hit.is_dir { "dir" } else { "file" },
                        source,
                        hit.size,
                        hit.mtime_ns,
                        escape_for_terminal(&path)
                    );
                }
            }
            eprintln!("共 {} 条结果", declared);
        }
        if hits.len() != declared {
            if !ctx.json {
                eprintln!(
                    "警告: 收到 {} 条，但守护进程声明 {} 条",
                    hits.len(),
                    declared
                );
            }
            return Ok(1);
        }
        Ok(0)
    }

    fn handle_search(ctx: &Context, command: &str, args: &[String]) -> Result<i32, String> {
        let mut mode = "auto".to_string();
        let mut limit_text = "50".to_string();
        let mut threads_text = "0".to_string();
        let mut parts: Vec<String> = Vec::new();
        let mut index = 0usize;
        while index < args.len() {
            let argument = &args[index];
            let take_value = |index: usize, name: &str| -> Result<String, String> {
                args.get(index + 1)
                    .cloned()
                    .ok_or_else(|| format!("{} 后面缺少值", name))
            };
            if argument == "--mode" {
                mode = take_value(index, "--mode")?;
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--mode=") {
                mode = value.to_string();
                index += 1;
            } else if argument == "--limit" {
                limit_text = take_value(index, "--limit")?;
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--limit=") {
                limit_text = value.to_string();
                index += 1;
            } else if argument == "--threads" {
                threads_text = take_value(index, "--threads")?;
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--threads=") {
                threads_text = value.to_string();
                index += 1;
            } else if argument.starts_with("--") {
                return Err(format!("未知参数 {}", argument));
            } else {
                parts.push(argument.clone());
                index += 1;
            }
        }
        if parts.is_empty() {
            return Err(if command == "query" {
                "query 需要查询文本".to_string()
            } else {
                "search 需要查询表达式".to_string()
            });
        }
        if mode.contains(char::is_whitespace) {
            return Err("--mode 不能包含空白".to_string());
        }
        let limit: usize = limit_text
            .trim()
            .parse()
            .map_err(|_| format!("--limit 数值无效: {}", limit_text))?;
        if limit == 0 || limit > 100_000 {
            return Err("limit 取值范围为 1..100000".to_string());
        }
        let threads: usize = threads_text
            .trim()
            .parse()
            .map_err(|_| format!("--threads 数值无效: {}", threads_text))?;
        if threads > 64 {
            return Err("threads 取值范围为 0..64".to_string());
        }
        let query = parts.join(" ");
        let flavor = if command == "query" {
            SearchFlavor::Query { mode: &mode }
        } else {
            SearchFlavor::Search
        };
        perform_search(ctx, command, &query, limit, threads, flavor)
    }

    fn handle_status(ctx: &Context) -> Result<i32, String> {
        let socket = socket_path(ctx)?;
        let mut reply = match send_request(&socket, "STATUS") {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "status", error)),
        };
        if reply.first != "OK" {
            return Ok(report_request_error(
                ctx,
                "status",
                ReqErr::Local(format!("无法解析守护进程响应: {}", one_line(&reply.first))),
            ));
        }
        let lines = read_until_end(&mut reply.reader)?;
        if ctx.json {
            println!("{}", api::status_lines_to_json(&lines));
        } else {
            for line in &lines {
                println!("{}", line);
            }
        }
        Ok(0)
    }

    fn handle_simple(ctx: &Context, command: &str) -> Result<i32, String> {
        let request = command.to_ascii_uppercase();
        let socket = socket_path(ctx)?;
        let reply = match send_request(&socket, &request) {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, command, error)),
        };
        if command == "ping" {
            if ctx.json {
                println!("{}", api::simple_ok_json(command, &reply.first));
            } else {
                println!("{}", reply.first);
            }
            return Ok(if reply.first == "PONG" { 0 } else { 1 });
        }
        if reply.first.starts_with("OK") {
            if ctx.json {
                println!("{}", api::simple_ok_json(command, &reply.first));
            } else {
                println!("{}", reply.first);
            }
            Ok(0)
        } else {
            Ok(report_request_error(
                ctx,
                command,
                ReqErr::Daemon(reply.first),
            ))
        }
    }

    fn handle_content(ctx: &Context, args: &[String]) -> Result<i32, String> {
        let mut limit_text = "50".to_string();
        let mut parts: Vec<String> = Vec::new();
        let mut index = 0usize;
        while index < args.len() {
            let argument = &args[index];
            if argument == "--limit" {
                limit_text = args
                    .get(index + 1)
                    .cloned()
                    .ok_or_else(|| "--limit 后面缺少值".to_string())?;
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--limit=") {
                limit_text = value.to_string();
                index += 1;
            } else if argument.starts_with("--") {
                return Err(format!("未知参数 {}", argument));
            } else {
                parts.push(argument.clone());
                index += 1;
            }
        }
        if parts.is_empty() {
            return Err("content 需要关键词或短语".to_string());
        }
        let limit: usize = limit_text
            .trim()
            .parse()
            .map_err(|_| format!("--limit 数值无效: {}", limit_text))?;
        if limit == 0 || limit > 100_000 {
            return Err("limit 取值范围为 1..100000".to_string());
        }
        let query = parts.join(" ");
        let socket = socket_path(ctx)?;
        let request = format!("CONTENT {} {}", limit, hex_encode(query.as_bytes()));
        let started = Instant::now();
        let mut reply = match send_request(&socket, &request) {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "content", error)),
        };
        let declared = match parse_declared_count(&reply.first) {
            Ok(value) => value,
            Err(error) => {
                return Ok(report_request_error(
                    ctx,
                    "content",
                    ReqErr::Local(error),
                ))
            }
        };
        let mut hits: Vec<ContentMatch> = Vec::new();
        loop {
            let mut line = String::new();
            let count = reply
                .reader
                .read_line(&mut line)
                .map_err(|error| error.to_string())?;
            if count == 0 {
                return Err("响应在 END 之前中断".to_string());
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line == "END" {
                break;
            }
            if !line.starts_with("CHIT ") {
                continue;
            }
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() != 8 {
                continue;
            }
            let size: u64 = fields[1].parse().unwrap_or(0);
            let mtime_ns: i64 = fields[2].parse().unwrap_or(0);
            let ext = fields[3].to_string();
            let truncated = fields[4] == "1";
            let score: f64 = fields[5].parse().unwrap_or(0.0);
            let path = match hex_decode(fields[6]) {
                Ok(value) => value,
                Err(_) => continue,
            };
            let snippet = match hex_decode(fields[7]) {
                Ok(value) => String::from_utf8_lossy(&value).into_owned(),
                Err(_) => continue,
            };
            hits.push(ContentMatch {
                path,
                size,
                mtime_ns,
                ext,
                snippet,
                truncated,
                score,
            });
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        if ctx.json {
            println!(
                "{}",
                api::content_search_json(&query, limit, elapsed_ms, &hits)
            );
        } else {
            for hit in &hits {
                let path = String::from_utf8_lossy(&hit.path);
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    escape_for_terminal(&path),
                    hit.size,
                    hit.mtime_ns,
                    hit.ext,
                    escape_for_terminal(&hit.snippet)
                );
            }
            eprintln!("共 {} 条内容命中", declared);
        }
        Ok(if hits.len() == declared { 0 } else { 1 })
    }

    fn handle_content_status(ctx: &Context) -> Result<i32, String> {
        let socket = socket_path(ctx)?;
        let mut reply = match send_request(&socket, "CONTENT_STATUS") {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "content-status", error)),
        };
        if reply.first != "OK" {
            return Ok(report_request_error(
                ctx,
                "content-status",
                ReqErr::Local(format!("无法解析守护进程响应: {}", one_line(&reply.first))),
            ));
        }
        let lines = read_until_end(&mut reply.reader)?;
        if ctx.json {
            println!("{}", api::status_lines_to_json_as(&lines, "content-status"));
        } else {
            for line in &lines {
                println!("{}", line);
            }
        }
        Ok(0)
    }

    fn handle_doctor(ctx: &Context) -> Result<i32, String> {
        let socket = socket_path(ctx)?;
        let mut reply = match send_request(&socket, "STATUS") {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "doctor", error)),
        };
        if reply.first != "OK" {
            return Ok(report_request_error(
                ctx,
                "doctor",
                ReqErr::Local(format!("无法解析守护进程响应: {}", one_line(&reply.first))),
            ));
        }
        let lines = read_until_end(&mut reply.reader)?;
        let mut values: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        for line in &lines {
            if let Some((key, value)) = line.split_once('=') {
                if !key.starts_with("root[")
                    && !key.starts_with("list[")
                    && !key.starts_with("content_dir[")
                    && !key.starts_with("content_error[")
                    && !key.starts_with("content_skip[")
                {
                    values.insert(key.to_string(), value.to_string());
                }
            }
        }
        let get = |key: &str| values.get(key).map(String::as_str).unwrap_or("");
        let get_num = |key: &str| -> u64 { get(key).parse().unwrap_or(0) };
        let daemon_version = get("daemon_version");
        let protocol = get_num("protocol");
        let roots = get_num("roots");
        let base_files = get_num("base_files");
        let base_segments = get_num("base_segments");
        let base_bytes = get_num("base_bytes");
        let generation = get_num("generation");
        let rebuilding = get("rebuilding") == "true";
        let paused = get("paused") == "true";
        let reindex_count = get_num("reindex_count");
        let reindex_failures = get_num("reindex_failures");
        let queries = get_num("queries");
        let uptime_secs = get_num("uptime_secs");
        let content_enabled = get("content_enabled") == "true";
        let content_scanning = get("content_scanning") == "true";
        let content_indexed = get_num("content_indexed");
        let content_errors = get_num("content_errors");
        let content_skipped = get_num("content_skipped");
        let content_used_bytes = get_num("content_used_bytes");
        let content_quota_bytes = get_num("content_quota_bytes");
        let content_dir_count = get_num("content_dir_count");
        let mut warnings: Vec<String> = Vec::new();
        if paused {
            warnings.push("索引处于暂停状态".to_string());
        }
        if rebuilding {
            warnings.push("索引正在重建".to_string());
        }
        if reindex_failures > 0 {
            warnings.push(format!("有 {} 次重建失败", reindex_failures));
        }
        if content_enabled && content_errors > 0 {
            warnings.push(format!(
                "有 {} 个文件内容解析失败（用 content-status 查看原因）",
                content_errors
            ));
        }
        if content_enabled && content_skipped > 0 {
            warnings.push(format!(
                "有 {} 个文件因大小/配额被跳过（用 content-status 查看原因）",
                content_skipped
            ));
        }
        if ctx.json {
            let mut out = String::new();
            out.push('{');
            out.push_str(&format!("\"schema_version\":{}", api::SCHEMA_VERSION));
            out.push_str(",\"ok\":true,\"command\":\"doctor\",\"daemon_ok\":true");
            out.push_str(&format!(",\"daemon_version\":{}", api::json_string(daemon_version)));
            out.push_str(&format!(",\"protocol\":{}", protocol));
            out.push_str(&format!(",\"schema\":{}", api::SCHEMA_VERSION));
            out.push_str(&format!(
                ",\"summary\":{{\"roots\":{},\"base_files\":{},\"base_segments\":{},\"base_bytes\":{},\"generation\":{},\"rebuilding\":{},\"paused\":{},\"reindex_count\":{},\"reindex_failures\":{},\"queries\":{},\"uptime_secs\":{},\"content_enabled\":{},\"content_scanning\":{},\"content_indexed\":{},\"content_errors\":{},\"content_skipped\":{},\"content_used_bytes\":{},\"content_quota_bytes\":{},\"content_dir_count\":{}}}",
                roots,
                base_files,
                base_segments,
                base_bytes,
                generation,
                rebuilding,
                paused,
                reindex_count,
                reindex_failures,
                queries,
                uptime_secs,
                content_enabled,
                content_scanning,
                content_indexed,
                content_errors,
                content_skipped,
                content_used_bytes,
                content_quota_bytes,
                content_dir_count
            ));
            out.push_str(",\"warnings\":[");
            for (index, warning) in warnings.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&api::json_string(warning));
            }
            out.push_str("]}");
            println!("{}", out);
        } else {
            println!("守护进程: 可达");
            println!("版本: {} (protocol {})", daemon_version, protocol);
            println!(
                "文件名索引: 根目录 {} 个，基础文件 {}，段 {}，索引 {} 字节",
                roots, base_files, base_segments, base_bytes
            );
            println!(
                "快照 generation={}，重建中={}，暂停={}，重建次数={}，重建失败={}",
                generation, rebuilding, paused, reindex_count, reindex_failures
            );
            println!("查询次数: {}，运行时间: {} 秒", queries, uptime_secs);
            if content_enabled {
                println!(
                    "内容搜索: 开启，目录 {} 个，已索引 {}，解析失败 {}，跳过 {}，配额 {}/{} 字节，扫描中={}",
                    content_dir_count,
                    content_indexed,
                    content_errors,
                    content_skipped,
                    content_used_bytes,
                    content_quota_bytes,
                    content_scanning
                );
            } else {
                println!("内容搜索: 关闭");
            }
            if warnings.is_empty() {
                println!("警告: 无");
            } else {
                println!("警告:");
                for warning in &warnings {
                    println!("  - {}", warning);
                }
            }
        }
        Ok(0)
    }

    fn handle_content_retry(ctx: &Context, args: &[String]) -> Result<i32, String> {
        if args.len() != 1 || args[0].starts_with("--") {
            return Err("用法: ksearchctl content-retry <文件路径>".to_string());
        }
        let path = std::path::Path::new(&args[0]);
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let socket = socket_path(ctx)?;
        let request = format!(
            "CONTENT_RETRY {}",
            hex_encode(&ksearch::engine::path_bytes(&canonical))
        );
        let reply = match send_request(&socket, &request) {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "content-retry", error)),
        };
        if ctx.json {
            println!("{}", api::simple_ok_json("content-retry", &reply.first));
        } else {
            println!("{}", reply.first);
        }
        Ok(0)
    }

    fn handle_content_reset(ctx: &Context) -> Result<i32, String> {
        let socket = socket_path(ctx)?;
        let reply = match send_request(&socket, "CONTENT_RESET") {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "content-reset", error)),
        };
        if ctx.json {
            println!("{}", api::simple_ok_json("content-reset", &reply.first));
        } else {
            println!("{}", reply.first);
        }
        Ok(0)
    }

    fn handle_content_reindex(ctx: &Context) -> Result<i32, String> {
        let socket = socket_path(ctx)?;
        let reply = match send_request(&socket, "CONTENT_REINDEX") {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "content-reindex", error)),
        };
        if ctx.json {
            println!(
                "{}",
                api::simple_ok_json("content-reindex", &reply.first)
            );
        } else {
            println!("{}", reply.first);
        }
        Ok(0)
    }

    fn handle_version(ctx: &Context) -> Result<i32, String> {
        let socket = socket_path(ctx)?;
        let reply = match send_request(&socket, "VERSION") {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "version", error)),
        };
        let mut daemon_version: Option<String> = None;
        for token in reply.first.split_whitespace() {
            if let Some(value) = token.strip_prefix("daemon=") {
                daemon_version = Some(value.to_string());
            }
        }
        if ctx.json {
            println!("{}", api::version_json(daemon_version.as_deref()));
        } else {
            println!(
                "{} client={}",
                reply.first,
                api::DAEMON_VERSION
            );
        }
        Ok(0)
    }

    fn handle_lists(ctx: &Context) -> Result<i32, String> {
        let socket = socket_path(ctx)?;
        let mut reply = match send_request(&socket, "LISTS") {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "lists", error)),
        };
        let declared = match parse_declared_count(&reply.first) {
            Ok(value) => value,
            Err(error) => {
                return Ok(report_request_error(
                    ctx,
                    "lists",
                    ReqErr::Local(error),
                ))
            }
        };
        let lines = read_until_end(&mut reply.reader)?;
        let mut lists: Vec<(String, usize, usize, usize)> = Vec::new();
        for line in &lines {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() != 5 || fields[0] != "LIST" {
                continue;
            }
            let name = hex_decode(fields[1])
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .unwrap_or_default();
            let entries: usize = fields[2].parse().unwrap_or(0);
            let files: usize = fields[3].parse().unwrap_or(0);
            let dirs: usize = fields[4].parse().unwrap_or(0);
            lists.push((name, entries, files, dirs));
        }
        if ctx.json {
            println!("{}", api::lists_json(&lists));
        } else {
            for (name, entries, files, dirs) in &lists {
                println!(
                    "{}\t{}\t{}\t{}",
                    escape_for_terminal(name),
                    entries,
                    files,
                    dirs
                );
            }
            eprintln!("共 {} 个导入列表", declared);
        }
        Ok(if lists.len() == declared { 0 } else { 1 })
    }

    fn parse_summary(summary: &str) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        for token in summary.split_whitespace() {
            if let Some((key, value)) = token.split_once('=') {
                if let Ok(number) = value.parse::<usize>() {
                    out.push((key.to_string(), number));
                }
            }
        }
        out
    }

    fn summary_value(values: &[(String, usize)], key: &str) -> usize {
        values
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| *value)
            .unwrap_or(0)
    }

    fn handle_import(ctx: &Context, args: &[String]) -> Result<i32, String> {
        let mut file: Option<String> = None;
        let mut name: Option<String> = None;
        let mut index = 0usize;
        while index < args.len() {
            let argument = &args[index];
            if argument == "--name" {
                name = Some(
                    args.get(index + 1)
                        .cloned()
                        .ok_or_else(|| "--name 后面缺少值".to_string())?,
                );
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--name=") {
                name = Some(value.to_string());
                index += 1;
            } else if argument.starts_with("--") {
                return Err(format!("未知参数 {}", argument));
            } else if file.is_none() {
                file = Some(argument.clone());
                index += 1;
            } else {
                return Err("import-efu 只需要一个文件参数".to_string());
            }
        }
        let file = file.ok_or_else(|| "import-efu 需要 EFU 文件路径".to_string())?;
        let source = fs::canonicalize(&file)
            .map_err(|error| format!("无法解析 EFU 文件 {}: {}", file, error))?;
        let name = match name {
            Some(value) => value,
            None => source
                .file_stem()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|| "efu".to_string()),
        };
        let socket = socket_path(ctx)?;
        let request = format!(
            "IMPORT {} {}",
            hex_encode(name.as_bytes()),
            hex_encode(&ksearch::engine::path_bytes(&source))
        );
        let reply = match send_request(&socket, &request) {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "import-efu", error)),
        };
        let summary_text = reply.first.strip_prefix("OK ").unwrap_or("");
        let values = parse_summary(summary_text);
        if ctx.json {
            println!(
                "{{\"schema_version\":{},\"ok\":true,\"command\":\"import-efu\",\"name\":{},\"path\":{},\"entries\":{},\"files\":{},\"dirs\":{}}}",
                api::SCHEMA_VERSION,
                api::json_string(&name),
                api::json_string(&source.to_string_lossy()),
                summary_value(&values, "entries"),
                summary_value(&values, "files"),
                summary_value(&values, "dirs")
            );
        } else {
            println!("已导入列表 {}: {}", name, summary_text);
        }
        Ok(0)
    }

    fn handle_unimport(ctx: &Context, args: &[String]) -> Result<i32, String> {
        if args.len() != 1 || args[0].starts_with("--") {
            return Err("用法: ksearchctl unimport-efu <名称>".to_string());
        }
        let name = args[0].clone();
        let socket = socket_path(ctx)?;
        let request = format!("UNIMPORT {}", hex_encode(name.as_bytes()));
        let reply = match send_request(&socket, &request) {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "unimport-efu", error)),
        };
        if ctx.json {
            println!(
                "{{\"schema_version\":{},\"ok\":true,\"command\":\"unimport-efu\",\"name\":{},\"message\":{}}}",
                api::SCHEMA_VERSION,
                api::json_string(&name),
                api::json_string(&reply.first)
            );
        } else {
            println!("{}", reply.first);
        }
        Ok(0)
    }

    fn handle_export(ctx: &Context, args: &[String]) -> Result<i32, String> {
        if args.len() != 1 || args[0].starts_with("--") {
            return Err("用法: ksearchctl export-efu <输出文件>".to_string());
        }
        let output = PathBuf::from(&args[0]);
        let temp = PathBuf::from(format!("{}.tmp.{}", output.display(), std::process::id()));
        let socket = socket_path(ctx)?;
        let mut reply = match send_request(&socket, "EXPORT") {
            Ok(value) => value,
            Err(error) => return Ok(report_request_error(ctx, "export-efu", error)),
        };
        let declared = match parse_declared_count(&reply.first) {
            Ok(value) => value,
            Err(error) => {
                return Ok(report_request_error(
                    ctx,
                    "export-efu",
                    ReqErr::Local(error),
                ))
            }
        };
        let write_result: Result<usize, String> = (|| {
            let file = fs::File::create(&temp)
                .map_err(|error| format!("无法创建 {}: {}", temp.display(), error))?;
            let mut writer = BufWriter::new(file);
            efu::write_efu_header(&mut writer).map_err(|error| error.to_string())?;
            let mut count = 0usize;
            loop {
                let mut line = String::new();
                let read = reply
                    .reader
                    .read_line(&mut line)
                    .map_err(|error| error.to_string())?;
                if read == 0 {
                    return Err("响应在 END 之前中断".to_string());
                }
                let line = line.trim_end_matches(['\r', '\n']);
                if line == "END" {
                    break;
                }
                if !line.starts_with("ENTRY ") {
                    continue;
                }
                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.len() != 7 {
                    return Err("ENTRY 行字段数量错误".to_string());
                }
                let is_dir = fields[1] == "dir";
                let size: u64 = fields[2]
                    .parse()
                    .map_err(|_| "ENTRY size 无效".to_string())?;
                let mtime_ns: i64 = fields[3]
                    .parse()
                    .map_err(|_| "ENTRY mtime 无效".to_string())?;
                let created_ns: i64 = fields[4]
                    .parse()
                    .map_err(|_| "ENTRY created 无效".to_string())?;
                let attributes: u32 = fields[5]
                    .parse()
                    .map_err(|_| "ENTRY attributes 无效".to_string())?;
                let path = hex_decode(fields[6])?;
                let entry = EfuEntry {
                    path,
                    size,
                    mtime_ns,
                    created_ns,
                    attributes,
                    is_dir,
                };
                efu::write_efu_entry(&mut writer, &entry).map_err(|error| error.to_string())?;
                count += 1;
            }
            writer.flush().map_err(|error| error.to_string())?;
            Ok(count)
        })();
        let count = match write_result {
            Ok(value) => value,
            Err(error) => {
                let _ = fs::remove_file(&temp);
                return Ok(report_request_error(
                    ctx,
                    "export-efu",
                    ReqErr::Local(error),
                ));
            }
        };
        if count != declared {
            let _ = fs::remove_file(&temp);
            return Ok(report_request_error(
                ctx,
                "export-efu",
                ReqErr::Local(format!(
                    "导出条目数不一致: 收到 {}，守护进程声明 {}",
                    count, declared
                )),
            ));
        }
        if let Err(error) = fs::rename(&temp, &output) {
            let _ = fs::remove_file(&temp);
            return Ok(report_request_error(
                ctx,
                "export-efu",
                ReqErr::Local(format!("无法写入 {}: {}", output.display(), error)),
            ));
        }
        let bytes = fs::metadata(&output).map(|value| value.len()).unwrap_or(0);
        if ctx.json {
            println!(
                "{{\"schema_version\":{},\"ok\":true,\"command\":\"export-efu\",\"path\":{},\"count\":{},\"bytes\":{}}}",
                api::SCHEMA_VERSION,
                api::json_string(&output.to_string_lossy()),
                count,
                bytes
            );
        } else {
            println!("已导出 {} 条到 {}", count, output.display());
        }
        Ok(0)
    }

    fn saved_list_json(items: &[SavedSearch]) -> String {
        let mut out = String::new();
        out.push('{');
        out.push_str(&format!("\"schema_version\":{}", api::SCHEMA_VERSION));
        out.push_str(",\"ok\":true,\"command\":\"saved-list\"");
        out.push_str(&format!(",\"count\":{}", items.len()));
        out.push_str(",\"saved\":[");
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"name\":{},\"query\":{}}}",
                api::json_string(&item.name),
                api::json_string(&item.query)
            ));
        }
        out.push_str("]}");
        out
    }

    fn handle_saved(ctx: &Context, args: &[String]) -> Result<i32, String> {
        let sub = args.first().map(String::as_str).unwrap_or("");
        let rest = if args.is_empty() { &args[..] } else { &args[1..] };
        let file = saved_path(ctx)?;
        match sub {
            "list" => {
                if !rest.is_empty() {
                    return Err("用法: ksearchctl saved list".to_string());
                }
                let items = saved::load_saved(&file)?;
                if ctx.json {
                    println!("{}", saved_list_json(&items));
                } else {
                    for item in &items {
                        println!("{}\t{}", escape_for_terminal(&item.name), escape_for_terminal(&item.query));
                    }
                }
                Ok(0)
            }
            "add" => {
                if rest.len() < 2 {
                    return Err("用法: ksearchctl saved add <名称> <查询...>".to_string());
                }
                let name = rest[0].as_str();
                let query = rest[1..].join(" ");
                let mut items = saved::load_saved(&file)?;
                saved::add_saved(&mut items, name, &query)?;
                saved::save_saved(&file, &items)?;
                let trimmed_name = saved::validate_name(name)?;
                if ctx.json {
                    println!(
                        "{{\"schema_version\":{},\"ok\":true,\"command\":\"saved-add\",\"name\":{},\"query\":{},\"file\":{}}}",
                        api::SCHEMA_VERSION,
                        api::json_string(&trimmed_name),
                        api::json_string(query.trim()),
                        api::json_string(&file.to_string_lossy())
                    );
                } else {
                    println!("已保存搜索 {} -> {}", trimmed_name, file.display());
                }
                Ok(0)
            }
            "remove" => {
                if rest.len() != 1 {
                    return Err("用法: ksearchctl saved remove <名称>".to_string());
                }
                let mut items = saved::load_saved(&file)?;
                if !saved::remove_saved(&mut items, &rest[0]) {
                    return Err(format!("未找到保存的搜索: {}", rest[0]));
                }
                saved::save_saved(&file, &items)?;
                if ctx.json {
                    println!(
                        "{{\"schema_version\":{},\"ok\":true,\"command\":\"saved-remove\",\"name\":{},\"file\":{}}}",
                        api::SCHEMA_VERSION,
                        api::json_string(&rest[0]),
                        api::json_string(&file.to_string_lossy())
                    );
                } else {
                    println!("已删除保存的搜索 {}", rest[0]);
                }
                Ok(0)
            }
            "run" => {
                let mut limit_text = "50".to_string();
                let mut threads_text = "0".to_string();
                let mut name: Option<String> = None;
                let mut index = 0usize;
                while index < rest.len() {
                    let argument = &rest[index];
                    if argument == "--limit" {
                        limit_text = rest
                            .get(index + 1)
                            .cloned()
                            .ok_or_else(|| "--limit 后面缺少值".to_string())?;
                        index += 2;
                    } else if let Some(value) = argument.strip_prefix("--limit=") {
                        limit_text = value.to_string();
                        index += 1;
                    } else if argument == "--threads" {
                        threads_text = rest
                            .get(index + 1)
                            .cloned()
                            .ok_or_else(|| "--threads 后面缺少值".to_string())?;
                        index += 2;
                    } else if let Some(value) = argument.strip_prefix("--threads=") {
                        threads_text = value.to_string();
                        index += 1;
                    } else if argument.starts_with("--") {
                        return Err(format!("未知参数 {}", argument));
                    } else if name.is_none() {
                        name = Some(argument.clone());
                        index += 1;
                    } else {
                        return Err("saved run 只需要一个名称".to_string());
                    }
                }
                let name = name.ok_or_else(|| "用法: ksearchctl saved run <名称>".to_string())?;
                let limit: usize = limit_text
                    .trim()
                    .parse()
                    .map_err(|_| format!("--limit 数值无效: {}", limit_text))?;
                if limit == 0 || limit > 100_000 {
                    return Err("limit 取值范围为 1..100000".to_string());
                }
                let threads: usize = threads_text
                    .trim()
                    .parse()
                    .map_err(|_| format!("--threads 数值无效: {}", threads_text))?;
                if threads > 64 {
                    return Err("threads 取值范围为 0..64".to_string());
                }
                let items = saved::load_saved(&file)?;
                let item = items
                    .iter()
                    .find(|item| item.name == name)
                    .ok_or_else(|| format!("未找到保存的搜索: {}", name))?;
                perform_search(
                    ctx,
                    "saved-run",
                    &item.query,
                    limit,
                    threads,
                    SearchFlavor::SavedRun { name: &name },
                )
            }
            _ => Err(format!("未知 saved 子命令 {}（可用 list/add/remove/run）", sub)),
        }
    }

    fn expand_home(raw: &str) -> PathBuf {
        if raw == "~" {
            if let Some(home) = env::var_os("HOME") {
                return PathBuf::from(home);
            }
        } else if let Some(rest) = raw.strip_prefix("~/") {
            if let Some(home) = env::var_os("HOME") {
                return PathBuf::from(home).join(rest);
            }
        }
        PathBuf::from(raw)
    }

    fn default_config_path() -> Result<PathBuf, String> {
        if let Some(base) = env::var_os("XDG_CONFIG_HOME") {
            if !base.is_empty() {
                return Ok(PathBuf::from(base).join("kylin-search/config.ini"));
            }
        }
        match env::var_os("HOME") {
            Some(home) if !home.is_empty() => Ok(PathBuf::from(home).join(".config/kylin-search/config.ini")),
            _ => Err("无法确定配置路径，请用 --config 指定".to_string()),
        }
    }

    fn load_file_config(path: &Path) -> Result<(FileConfig, bool), String> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let config = parse_config(&text)
                    .map_err(|error| format!("配置文件 {}: {}", path.display(), error))?;
                Ok((config, true))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok((FileConfig::default(), false))
            }
            Err(error) => Err(format!("无法读取配置文件 {}: {}", path.display(), error)),
        }
    }

    fn config_roots_json(path: &Path, config: &FileConfig) -> String {
        let mut out = String::new();
        out.push('{');
        out.push_str(&format!("\"schema_version\":{}", api::SCHEMA_VERSION));
        out.push_str(",\"ok\":true,\"command\":\"roots-edit\"");
        out.push_str(&format!(",\"config\":{}", api::json_string(&path.to_string_lossy())));
        out.push_str(",\"restart_required\":true,\"roots\":[");
        for (index, root) in config.roots.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&api::json_string(&root.to_string_lossy()));
        }
        out.push_str("]}");
        out
    }

    fn handle_roots(ctx: &Context, args: &[String]) -> Result<i32, String> {
        let sub = args.first().map(String::as_str).unwrap_or("");
        let rest = if args.is_empty() { &args[..] } else { &args[1..] };
        match sub {
            "list" => {
                let socket = socket_path(ctx)?;
                let mut reply = match send_request(&socket, "STATUS") {
                    Ok(value) => value,
                    Err(error) => return Ok(report_request_error(ctx, "roots-list", error)),
                };
                if reply.first != "OK" {
                    return Ok(report_request_error(
                        ctx,
                        "roots-list",
                        ReqErr::Local(format!("无法解析守护进程响应: {}", one_line(&reply.first))),
                    ));
                }
                let lines = read_until_end(&mut reply.reader)?;
                let mut roots: Vec<(String, usize, usize, Option<String>)> = Vec::new();
                let mut indices: Vec<(usize, String, usize, usize, Option<String>)> = Vec::new();
                for line in &lines {
                    if let Some((key, value)) = line.split_once('=') {
                        if let Some(rest) = key.strip_prefix("root[") {
                            if let Some((index_part, field)) = rest.split_once('.') {
                                if let Ok(index) = index_part.trim_end_matches(']').parse::<usize>() {
                                    while indices.len() <= index {
                                        indices.push((indices.len(), String::new(), 0, 0, None));
                                    }
                                    let slot = &mut indices[index];
                                    match field {
                                        "path" => slot.1 = value.to_string(),
                                        "base_files" => slot.2 = value.parse().unwrap_or(0),
                                        "base_segments" => slot.3 = value.parse().unwrap_or(0),
                                        "base_path" => {
                                            slot.4 = if value == "-" {
                                                None
                                            } else {
                                                Some(value.to_string())
                                            };
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }
                for (_, path, files, segments, base_path) in indices {
                    roots.push((path, files, segments, base_path));
                }
                if ctx.json {
                    let mut out = String::new();
                    out.push('{');
                    out.push_str(&format!("\"schema_version\":{}", api::SCHEMA_VERSION));
                    out.push_str(",\"ok\":true,\"command\":\"roots-list\"");
                    out.push_str(&format!(",\"count\":{}", roots.len()));
                    out.push_str(",\"roots\":[");
                    for (index, (path, files, segments, base_path)) in roots.iter().enumerate() {
                        if index > 0 {
                            out.push(',');
                        }
                        let base_json = match base_path {
                            Some(value) => api::json_string(value),
                            None => "null".to_string(),
                        };
                        out.push_str(&format!(
                            "{{\"path\":{},\"base_files\":{},\"base_segments\":{},\"base_path\":{}}}",
                            api::json_string(path),
                            files,
                            segments,
                            base_json
                        ));
                    }
                    out.push_str("]}");
                    println!("{}", out);
                } else {
                    for (path, _, _, _) in &roots {
                        println!("{}", escape_for_terminal(path));
                    }
                }
                Ok(0)
            }
            "add" | "remove" => {
                let mut config_path: Option<PathBuf> = None;
                let mut target: Option<String> = None;
                let mut index = 0usize;
                while index < rest.len() {
                    let argument = &rest[index];
                    if argument == "--config" {
                        let value = rest
                            .get(index + 1)
                            .ok_or_else(|| "--config 后面缺少值".to_string())?;
                        config_path = Some(expand_home(value));
                        index += 2;
                    } else if let Some(value) = argument.strip_prefix("--config=") {
                        config_path = Some(expand_home(value));
                        index += 1;
                    } else if argument.starts_with("--") {
                        return Err(format!("未知参数 {}", argument));
                    } else if target.is_none() {
                        target = Some(argument.clone());
                        index += 1;
                    } else {
                        return Err(format!("roots {} 只需要一个目录参数", sub));
                    }
                }
                let target = target.ok_or_else(|| format!("用法: ksearchctl roots {} <目录>", sub))?;
                let config_path = match config_path {
                    Some(value) => value,
                    None => default_config_path()?,
                };
                let (mut config, existed) = load_file_config(&config_path)?;
                if !existed && sub == "remove" {
                    return Err(format!("配置文件不存在: {}", config_path.display()));
                }
                let expanded = expand_home(&target);
                let canonical = fs::canonicalize(&expanded).unwrap_or(expanded.clone());
                if sub == "add" {
                    if !canonical.is_dir() {
                        return Err(format!("目录不存在或不是目录: {}", expanded.display()));
                    }
                    for root in &config.roots {
                        let existing = expand_home(&root.to_string_lossy());
                        let existing_canonical =
                            fs::canonicalize(&existing).unwrap_or(existing.clone());
                        if existing_canonical == canonical || existing == canonical {
                            return Err(format!("根目录已在配置中: {}", canonical.display()));
                        }
                    }
                    config.roots.push(canonical.clone());
                } else {
                    let before = config.roots.len();
                    config.roots.retain(|root| {
                        let existing = expand_home(&root.to_string_lossy());
                        let existing_canonical =
                            fs::canonicalize(&existing).unwrap_or_else(|_| existing.clone());
                        !(existing_canonical == canonical
                            || existing == canonical
                            || existing == expanded
                            || root.as_path() == canonical.as_path())
                    });
                    if config.roots.len() == before {
                        return Err(format!("配置里没有这个根目录: {}", target));
                    }
                    if config.roots.is_empty() {
                        return Err("不能删除最后一个根目录".to_string());
                    }
                }
                if let Some(parent) = config_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(|error| {
                            format!("无法创建配置目录 {}: {}", parent.display(), error)
                        })?;
                    }
                }
                let text = serialize_config(&config);
                let temp = PathBuf::from(format!(
                    "{}.tmp.{}",
                    config_path.display(),
                    std::process::id()
                ));
                fs::write(&temp, text)
                    .map_err(|error| format!("无法写入 {}: {}", temp.display(), error))?;
                if let Err(error) = fs::rename(&temp, &config_path) {
                    let _ = fs::remove_file(&temp);
                    return Err(format!("无法替换 {}: {}", config_path.display(), error));
                }
                if ctx.json {
                    println!("{}", config_roots_json(&config_path, &config));
                } else {
                    println!("已更新配置 {}（重启 ksearchd 后生效）", config_path.display());
                    for root in &config.roots {
                        println!("  {}", root.display());
                    }
                }
                Ok(0)
            }
            _ => Err(format!("未知 roots 子命令 {}（可用 list/add/remove）", sub)),
        }
    }

    pub fn run() -> Result<i32, String> {
        let args: Vec<String> = env::args().skip(1).collect();
        if args.is_empty() || args.iter().any(|argument| argument == "--help" || argument == "-h") {
            print!("{}", USAGE);
            return Ok(0);
        }
        let json_requested = args.iter().any(|argument| argument == "--json");
        match run_with(args) {
            Ok(code) => Ok(code),
            Err(error) => {
                if json_requested {
                    println!("{}", api::error_json(None, &error));
                } else {
                    eprintln!("错误: {}", error);
                }
                Ok(2)
            }
        }
    }

    fn run_with(args: Vec<String>) -> Result<i32, String> {
        let mut socket: Option<PathBuf> = None;
        let mut saved_file: Option<PathBuf> = None;
        let mut json = false;
        let mut rest: Vec<String> = Vec::new();
        let mut index = 0usize;
        while index < args.len() {
            let argument = &args[index];
            if argument == "--json" {
                json = true;
                index += 1;
            } else if argument == "--socket" {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--socket 后面缺少路径".to_string())?;
                socket = Some(PathBuf::from(value));
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--socket=") {
                socket = Some(PathBuf::from(value));
                index += 1;
            } else if argument == "--saved-file" {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--saved-file 后面缺少路径".to_string())?;
                saved_file = Some(PathBuf::from(value));
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--saved-file=") {
                saved_file = Some(PathBuf::from(value));
                index += 1;
            } else {
                rest.push(argument.clone());
                index += 1;
            }
        }
        let ctx = Context {
            json,
            socket,
            saved_file,
        };
        let command = rest.first().map(String::as_str).unwrap_or("");
        let command_args = if rest.is_empty() { &rest[..] } else { &rest[1..] };
        match command {
            "query" | "search" => handle_search(&ctx, command, command_args),
            "status" => handle_status(&ctx),
            "reindex" | "pause" | "resume" | "refresh" | "reload" | "ping" | "shutdown" => {
                if !command_args.is_empty() {
                    return Err(format!("{} 不接受参数", command));
                }
                handle_simple(&ctx, command)
            }
            "version" => handle_version(&ctx),
            "content" => handle_content(&ctx, command_args),
            "content-status" => {
                if !command_args.is_empty() {
                    return Err("content-status 不接受参数".to_string());
                }
                handle_content_status(&ctx)
            }
            "content-reindex" => {
                if !command_args.is_empty() {
                    return Err("content-reindex 不接受参数".to_string());
                }
                handle_content_reindex(&ctx)
            }
            "content-retry" => handle_content_retry(&ctx, command_args),
            "content-reset" => {
                if !command_args.is_empty() {
                    return Err("content-reset 不接受参数".to_string());
                }
                handle_content_reset(&ctx)
            }
            "doctor" => {
                if !command_args.is_empty() {
                    return Err("doctor 不接受参数".to_string());
                }
                handle_doctor(&ctx)
            }
            "lists" => {
                if !command_args.is_empty() {
                    return Err("lists 不接受参数".to_string());
                }
                handle_lists(&ctx)
            }
            "import-efu" => handle_import(&ctx, command_args),
            "unimport-efu" => handle_unimport(&ctx, command_args),
            "export-efu" => handle_export(&ctx, command_args),
            "saved" => handle_saved(&ctx, command_args),
            "roots" => handle_roots(&ctx, command_args),
            "" => Err("缺少子命令".to_string()),
            other => Err(format!("未知子命令 {}", other)),
        }
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    {
        match platform::run() {
            Ok(code) => process_exit(code),
            Err(error) => {
                eprintln!("错误: {}", error);
                process_exit(2);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("ksearchctl 目前只支持 Linux（Unix socket 客户端）。");
        std::process::exit(2);
    }
}

#[cfg(target_os = "linux")]
fn process_exit(code: i32) -> ! {
    std::process::exit(code);
}
