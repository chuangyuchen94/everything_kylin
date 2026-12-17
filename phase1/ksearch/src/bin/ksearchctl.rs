#[cfg(target_os = "linux")]
mod platform {
    use ksearch::protocol::{hex_decode, hex_encode, one_line};
    use std::env;
    use std::io::{BufRead, BufReader, BufWriter, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::time::Duration;

    const USAGE: &str = "\
ksearchctl — 阶段 1 搜索结果查询客户端

用法:
  ksearchctl [--socket <路径>] query [--mode auto|prefix|substring|scan]
            [--limit 50] [--threads 0] <查询文本...>
  ksearchctl [--socket <路径>] search [--limit 50] [--threads 0] <查询表达式...>
            （支持 空格AND、|OR、!NOT、引号、通配符 * ?、ext: type: size: dm: path:）
  ksearchctl [--socket <路径>] status
  ksearchctl [--socket <路径>] reindex
  ksearchctl [--socket <路径>] ping
  ksearchctl [--socket <路径>] shutdown

默认 socket: $XDG_RUNTIME_DIR/kylin-search.sock
";

    fn default_socket() -> Result<PathBuf, String> {
        match env::var_os("XDG_RUNTIME_DIR") {
            Some(value) if !value.is_empty() => Ok(PathBuf::from(value).join("kylin-search.sock")),
            _ => Err("未设置 XDG_RUNTIME_DIR，请使用 --socket 指定守护进程的 socket 路径".to_string()),
        }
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

    pub fn run() -> Result<i32, String> {
        let args: Vec<String> = env::args().skip(1).collect();
        if args.is_empty() || args.iter().any(|argument| argument == "--help" || argument == "-h") {
            print!("{}", USAGE);
            return Ok(0);
        }

        let mut socket: Option<PathBuf> = None;
        let mut rest: Vec<String> = Vec::new();
        let mut index = 0usize;
        while index < args.len() {
            let argument = &args[index];
            if argument == "--socket" {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--socket 后面缺少路径".to_string())?;
                socket = Some(PathBuf::from(value));
                index += 2;
                continue;
            }
            if let Some(value) = argument.strip_prefix("--socket=") {
                socket = Some(PathBuf::from(value));
                index += 1;
                continue;
            }
            rest.push(argument.clone());
            index += 1;
        }
        let socket = match socket {
            Some(value) => value,
            None => default_socket()?,
        };
        let command = rest.first().map(|value| value.as_str()).unwrap_or("");
        let command_args = if rest.is_empty() { &rest[..] } else { &rest[1..] };

        let request = match command {
            "query" => build_query_request(command_args)?,
            "search" => build_search_request(command_args)?,
            "status" | "reindex" | "ping" | "shutdown" => command.to_uppercase(),
            "" => return Err("缺少子命令".to_string()),
            other => return Err(format!("未知子命令 {}", other)),
        };

        let stream = UnixStream::connect(&socket)
            .map_err(|error| format!("无法连接 {}: {}", socket.display(), error))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        let mut writer = BufWriter::new(stream.try_clone().map_err(|error| error.to_string())?);
        writeln!(writer, "{}", request).map_err(|error| error.to_string())?;
        writer.flush().map_err(|error| error.to_string())?;
        let mut reader = BufReader::new(stream);

        let mut first = String::new();
        let count = reader.read_line(&mut first).map_err(|error| error.to_string())?;
        if count == 0 {
            return Err("守护进程没有返回任何内容".to_string());
        }
        let first = first.trim_end_matches(['\r', '\n']);
        if let Some(message) = first.strip_prefix("ERR ") {
            eprintln!("错误: {}", message);
            return Ok(1);
        }

        if command == "query" {
            let declared: usize = first
                .strip_prefix("OK ")
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("无法解析守护进程响应: {}", one_line(first)))?;
            let mut shown = 0usize;
            loop {
                let mut line = String::new();
                let read = reader.read_line(&mut line).map_err(|error| error.to_string())?;
                if read == 0 {
                    return Err("响应在 END 之前中断".to_string());
                }
                let line = line.trim_end_matches(['\r', '\n']);
                if line == "END" {
                    break;
                }
                if !line.starts_with("HIT ") {
                    continue;
                }
                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.len() != 5 {
                    continue;
                }
                let size = fields[1];
                let mtime_ns = fields[2];
                let source = fields[3];
                let path_bytes = match hex_decode(fields[4]) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                let path = String::from_utf8_lossy(&path_bytes);
                println!(
                    "{}\t{}\t{}\t{}",
                    if source == "d" { "delta" } else { "base" },
                    size,
                    mtime_ns,
                    escape_for_terminal(&path)
                );
                shown += 1;
            }
            eprintln!("共 {} 条结果", declared);
            if shown != declared {
                eprintln!("警告: 收到 {} 条，但守护进程声明 {} 条", shown, declared);
                return Ok(1);
            }
            return Ok(0);
        }

        if command == "search" {
            let declared: usize = first
                .strip_prefix("OK ")
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("无法解析守护进程响应: {}", one_line(first)))?;
            let mut shown = 0usize;
            loop {
                let mut line = String::new();
                let read = reader.read_line(&mut line).map_err(|error| error.to_string())?;
                if read == 0 {
                    return Err("响应在 END 之前中断".to_string());
                }
                let line = line.trim_end_matches(['\r', '\n']);
                if line == "END" {
                    break;
                }
                if !line.starts_with("HIT ") {
                    continue;
                }
                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.len() != 6 {
                    continue;
                }
                let kind = fields[1];
                let size = fields[2];
                let mtime_ns = fields[3];
                let source = fields[4];
                let path_bytes = match hex_decode(fields[5]) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                let path = String::from_utf8_lossy(&path_bytes);
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    kind,
                    if source == "d" { "delta" } else { "base" },
                    size,
                    mtime_ns,
                    escape_for_terminal(&path)
                );
                shown += 1;
            }
            eprintln!("共 {} 条结果", declared);
            if shown != declared {
                eprintln!("警告: 收到 {} 条，但守护进程声明 {} 条", shown, declared);
                return Ok(1);
            }
            return Ok(0);
        }

        if command == "status" {
            if first == "OK" {
                loop {
                    let mut line = String::new();
                    let read = reader.read_line(&mut line).map_err(|error| error.to_string())?;
                    if read == 0 {
                        break;
                    }
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line == "END" {
                        break;
                    }
                    println!("{}", line);
                }
                return Ok(0);
            }
        }
        println!("{}", first);
        if first.starts_with("OK") || first == "PONG" {
            Ok(0)
        } else {
            Ok(1)
        }
    }

    fn build_query_request(args: &[String]) -> Result<String, String> {
        let mut mode = "auto".to_string();
        let mut limit = "50".to_string();
        let mut threads = "0".to_string();
        let mut pattern_parts: Vec<String> = Vec::new();
        let mut index = 0usize;
        while index < args.len() {
            let argument = &args[index];
            if argument == "--mode" {
                mode = args
                    .get(index + 1)
                    .ok_or_else(|| "--mode 后面缺少值".to_string())?
                    .clone();
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--mode=") {
                mode = value.to_string();
                index += 1;
            } else if argument == "--limit" {
                limit = args
                    .get(index + 1)
                    .ok_or_else(|| "--limit 后面缺少值".to_string())?
                    .clone();
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--limit=") {
                limit = value.to_string();
                index += 1;
            } else if argument == "--threads" {
                threads = args
                    .get(index + 1)
                    .ok_or_else(|| "--threads 后面缺少值".to_string())?
                    .clone();
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--threads=") {
                threads = value.to_string();
                index += 1;
            } else if argument.starts_with("--") {
                return Err(format!("未知参数 {}", argument));
            } else {
                pattern_parts.push(argument.clone());
                index += 1;
            }
        }
        if pattern_parts.is_empty() {
            return Err("query 需要查询文本".to_string());
        }
        let pattern = pattern_parts.join(" ");
        // mode/limit/threads 交给守护进程校验；这里只校验不夹带空白。
        if mode.contains(char::is_whitespace)
            || limit.contains(char::is_whitespace)
            || threads.contains(char::is_whitespace)
        {
            return Err("--mode/--limit/--threads 不能包含空白".to_string());
        }
        Ok(format!(
            "QUERY {} {} {} {}",
            mode,
            limit,
            threads,
            hex_encode(pattern.as_bytes())
        ))
    }

    fn build_search_request(args: &[String]) -> Result<String, String> {
        let mut limit = "50".to_string();
        let mut threads = "0".to_string();
        let mut query_parts: Vec<String> = Vec::new();
        let mut index = 0usize;
        while index < args.len() {
            let argument = &args[index];
            if argument == "--limit" {
                limit = args
                    .get(index + 1)
                    .ok_or_else(|| "--limit 后面缺少值".to_string())?
                    .clone();
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--limit=") {
                limit = value.to_string();
                index += 1;
            } else if argument == "--threads" {
                threads = args
                    .get(index + 1)
                    .ok_or_else(|| "--threads 后面缺少值".to_string())?
                    .clone();
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--threads=") {
                threads = value.to_string();
                index += 1;
            } else if argument.starts_with("--") {
                return Err(format!("未知参数 {}", argument));
            } else {
                query_parts.push(argument.clone());
                index += 1;
            }
        }
        if query_parts.is_empty() {
            return Err("search 需要查询表达式".to_string());
        }
        let query = query_parts.join(" ");
        if limit.contains(char::is_whitespace) || threads.contains(char::is_whitespace) {
            return Err("--limit/--threads 不能包含空白".to_string());
        }
        Ok(format!(
            "SEARCH {} {} {}",
            limit,
            threads,
            hex_encode(query.as_bytes())
        ))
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
