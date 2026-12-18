use std::path::PathBuf;

/// 配置文件解析结果（尚未做 ~ 展开、canonicalize 和环境默认值填充）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileConfig {
    pub roots: Vec<PathBuf>,
    pub excludes: Vec<String>,
    pub data_dir: Option<PathBuf>,
    pub socket: Option<PathBuf>,
    pub segment_size: Option<usize>,
    pub reindex_threshold: Option<usize>,
    pub periodic_reindex_secs: Option<u64>,
    pub reconcile_interval_secs: Option<u64>,
    pub http_bind: Option<String>,
    pub http_token: Option<String>,
    pub http_allow_remote: Option<bool>,
    pub content_enabled: Option<bool>,
    pub content_dirs: Vec<PathBuf>,
    pub content_types: Vec<String>,
    pub content_max_file_size: Option<u64>,
    pub content_max_index_bytes: Option<u64>,
    pub content_parse_timeout_secs: Option<u64>,
    pub content_scan_interval_secs: Option<u64>,
    pub content_worker_memory_mb: Option<u64>,
    pub content_workers: Option<usize>,
    pub content_worker_nice: Option<u64>,
    pub content_throttle_ms: Option<u64>,
}

fn parse_bool(key: &str, value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(format!("配置项 {} 的布尔值无效: \"{}\"", key, value)),
    }
}

fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

fn parse_number<T: std::str::FromStr>(key: &str, value: &str) -> Result<T, String> {
    value
        .trim()
        .parse::<T>()
        .map_err(|_| format!("配置项 {} 的数值无效: \"{}\"", key, value))
}

/// 解析简单的 INI 风格配置：
///
/// ```ini
/// [general]
/// data_dir = ~/.local/share/kylin-search
/// socket = /run/user/1000/kylin-search.sock
/// segment_size = 100000
/// reindex_threshold = 20000
/// periodic_reindex_secs = 0
/// reconcile_interval_secs = 60
/// exclude = .cache
/// exclude = /absolute/path
///
/// [root]
/// path = ~/Documents
///
/// [root]
/// path = /data/work
/// ```
pub fn parse_config(text: &str) -> Result<FileConfig, String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Section {
        None,
        General,
        Root,
        Content,
    }

    let mut config = FileConfig::default();
    let mut section = Section::None;
    let mut root_has_path = false;

    fn finish_root(section: Section, root_has_path: bool, line_no: usize) -> Result<(), String> {
        if section == Section::Root && !root_has_path {
            return Err(format!("第 {} 行前的 [root] 缺少 path", line_no));
        }
        Ok(())
    }

    for (index, raw_line) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(format!("第 {} 行: 节名缺少右方括号", line_no));
            }
            finish_root(section, root_has_path, line_no)?;
            let name = line[1..line.len() - 1].trim().to_ascii_lowercase();
            match name.as_str() {
                "general" => {
                    section = Section::General;
                }
                "root" => {
                    section = Section::Root;
                    config.roots.push(PathBuf::new());
                    root_has_path = false;
                }
                "content" => {
                    section = Section::Content;
                }
                other => {
                    return Err(format!("第 {} 行: 未知配置节 [{}]", line_no, other));
                }
            }
            continue;
        }
        let (key, value) = match line.find('=') {
            Some(position) => (
                line[..position].trim().to_ascii_lowercase(),
                unquote(&line[position + 1..]),
            ),
            None => return Err(format!("第 {} 行: 缺少 = 号", line_no)),
        };
        match section {
            Section::None => {
                return Err(format!("第 {} 行: 配置项必须写在 [general] 或 [root] 节中", line_no));
            }
            Section::Root => {
                if key != "path" {
                    return Err(format!("第 {} 行: [root] 节只支持 path", line_no));
                }
                if root_has_path {
                    return Err(format!("第 {} 行: 一个 [root] 节只能有一个 path", line_no));
                }
                if value.trim().is_empty() {
                    return Err(format!("第 {} 行: root path 不能为空", line_no));
                }
                if let Some(last) = config.roots.last_mut() {
                    *last = PathBuf::from(value.trim());
                }
                root_has_path = true;
            }
            Section::General => match key.as_str() {
                "data_dir" => {
                    if value.trim().is_empty() {
                        return Err(format!("第 {} 行: data_dir 不能为空", line_no));
                    }
                    config.data_dir = Some(PathBuf::from(value.trim()));
                }
                "socket" => {
                    if value.trim().is_empty() {
                        return Err(format!("第 {} 行: socket 不能为空", line_no));
                    }
                    config.socket = Some(PathBuf::from(value.trim()));
                }
                "segment_size" => {
                    let number: usize = parse_number(&key, &value)?;
                    if number == 0 || number > 10_000_000 {
                        return Err(format!("第 {} 行: segment_size 超出范围 1..10000000", line_no));
                    }
                    config.segment_size = Some(number);
                }
                "reindex_threshold" => {
                    config.reindex_threshold = Some(parse_number(&key, &value)?);
                }
                "periodic_reindex_secs" => {
                    config.periodic_reindex_secs = Some(parse_number(&key, &value)?);
                }
                "reconcile_interval_secs" => {
                    config.reconcile_interval_secs = Some(parse_number(&key, &value)?);
                }
                "exclude" => {
                    let value = value.trim();
                    if value.is_empty() {
                        return Err(format!("第 {} 行: exclude 不能为空", line_no));
                    }
                    config.excludes.push(value.to_string());
                }
                "http_bind" => {
                    let value = value.trim();
                    if value.is_empty() {
                        return Err(format!("第 {} 行: http_bind 不能为空", line_no));
                    }
                    config.http_bind = Some(value.to_string());
                }
                "http_token" => {
                    let value = value.trim();
                    if value.is_empty() {
                        return Err(format!("第 {} 行: http_token 不能为空", line_no));
                    }
                    config.http_token = Some(value.to_string());
                }
                "http_allow_remote" => {
                    config.http_allow_remote = Some(parse_bool(&key, &value)?);
                }
                other => {
                    return Err(format!("第 {} 行: 未知配置项 {}", line_no, other));
                }
            },
            Section::Content => {
                let trimmed = value.trim();
                match key.as_str() {
                    "enabled" | "enable" => {
                        config.content_enabled = Some(parse_bool(&key, &value)?);
                    }
                    "dir" | "path" => {
                        if trimmed.is_empty() {
                            return Err(format!("第 {} 行: 内容目录不能为空", line_no));
                        }
                        config.content_dirs.push(PathBuf::from(trimmed));
                    }
                    "max_file_size" => {
                        let number: u64 = parse_number(&key, &value)?;
                        if number == 0 {
                            return Err(format!("第 {} 行: max_file_size 必须大于 0", line_no));
                        }
                        config.content_max_file_size = Some(number);
                    }
                    "max_index_bytes" => {
                        config.content_max_index_bytes = Some(parse_number(&key, &value)?);
                    }
                    "parse_timeout_secs" => {
                        let number: u64 = parse_number(&key, &value)?;
                        if number == 0 || number > 600 {
                            return Err(format!("第 {} 行: parse_timeout_secs 取值范围为 1..600", line_no));
                        }
                        config.content_parse_timeout_secs = Some(number);
                    }
                    "scan_interval_secs" => {
                        config.content_scan_interval_secs = Some(parse_number(&key, &value)?);
                    }
                    "worker_memory_mb" => {
                        let number: u64 = parse_number(&key, &value)?;
                        if number < 32 || number > 8192 {
                            return Err(format!("第 {} 行: worker_memory_mb 取值范围为 32..8192", line_no));
                        }
                        config.content_worker_memory_mb = Some(number);
                    }
                    "workers" => {
                        let number: usize = parse_number(&key, &value)?;
                        if number == 0 || number > 16 {
                            return Err(format!("第 {} 行: workers 取值范围为 1..16", line_no));
                        }
                        config.content_workers = Some(number);
                    }
                    "worker_nice" => {
                        let number: u64 = parse_number(&key, &value)?;
                        if number > 19 {
                            return Err(format!("第 {} 行: worker_nice 取值范围为 0..19", line_no));
                        }
                        config.content_worker_nice = Some(number);
                    }
                    "throttle_ms" => {
                        config.content_throttle_ms = Some(parse_number(&key, &value)?);
                    }
                    "types" | "type" => {
                        let mut added = 0usize;
                        for part in trimmed.split(|ch: char| ch == ',' || ch.is_whitespace()) {
                            let cleaned = part.trim().trim_start_matches('.').to_ascii_lowercase();
                            if !cleaned.is_empty() {
                                config.content_types.push(cleaned);
                                added += 1;
                            }
                        }
                        if added == 0 {
                            return Err(format!("第 {} 行: {} 不能为空", line_no, key));
                        }
                    }
                    other => {
                        return Err(format!("第 {} 行: 未知内容配置项 {}", line_no, other));
                    }
                }
            }
        }
    }
    finish_root(section, root_has_path, text.lines().count() + 1)?;
    if config.roots.is_empty() {
        return Err("配置至少需要一个 [root] path".to_string());
    }
    Ok(config)
}

/// 把配置结构重新序列化为 INI 文本（不保留原文件注释）。
pub fn serialize_config(config: &FileConfig) -> String {
    let mut out = String::new();
    let mut wrote_general = false;
    let mut write_general = |line: String| {
        if !wrote_general {
            out.push_str("[general]\n");
            wrote_general = true;
        }
        out.push_str(&line);
    };
    if let Some(value) = &config.data_dir {
        write_general(format!("data_dir = {}\n", value.display()));
    }
    if let Some(value) = &config.socket {
        write_general(format!("socket = {}\n", value.display()));
    }
    if let Some(value) = config.segment_size {
        write_general(format!("segment_size = {}\n", value));
    }
    if let Some(value) = config.reindex_threshold {
        write_general(format!("reindex_threshold = {}\n", value));
    }
    if let Some(value) = config.periodic_reindex_secs {
        write_general(format!("periodic_reindex_secs = {}\n", value));
    }
    if let Some(value) = config.reconcile_interval_secs {
        write_general(format!("reconcile_interval_secs = {}\n", value));
    }
    if let Some(value) = &config.http_bind {
        write_general(format!("http_bind = {}\n", value));
    }
    if let Some(value) = &config.http_token {
        write_general(format!("http_token = {}\n", value));
    }
    if let Some(value) = config.http_allow_remote {
        write_general(format!("http_allow_remote = {}\n", value));
    }
    for value in &config.excludes {
        write_general(format!("exclude = {}\n", value));
    }
    let has_content = config.content_enabled.is_some()
        || !config.content_dirs.is_empty()
        || !config.content_types.is_empty()
        || config.content_max_file_size.is_some()
        || config.content_max_index_bytes.is_some()
        || config.content_parse_timeout_secs.is_some()
        || config.content_scan_interval_secs.is_some()
        || config.content_worker_memory_mb.is_some()
        || config.content_workers.is_some()
        || config.content_worker_nice.is_some()
        || config.content_throttle_ms.is_some();
    if has_content {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[content]\n");
        if let Some(value) = config.content_enabled {
            out.push_str(&format!("enabled = {}\n", value));
        }
        if let Some(value) = config.content_max_file_size {
            out.push_str(&format!("max_file_size = {}\n", value));
        }
        if let Some(value) = config.content_max_index_bytes {
            out.push_str(&format!("max_index_bytes = {}\n", value));
        }
        if let Some(value) = config.content_parse_timeout_secs {
            out.push_str(&format!("parse_timeout_secs = {}\n", value));
        }
        if let Some(value) = config.content_scan_interval_secs {
            out.push_str(&format!("scan_interval_secs = {}\n", value));
        }
        if let Some(value) = config.content_worker_memory_mb {
            out.push_str(&format!("worker_memory_mb = {}\n", value));
        }
        if let Some(value) = config.content_workers {
            out.push_str(&format!("workers = {}\n", value));
        }
        if let Some(value) = config.content_worker_nice {
            out.push_str(&format!("worker_nice = {}\n", value));
        }
        if let Some(value) = config.content_throttle_ms {
            out.push_str(&format!("throttle_ms = {}\n", value));
        }
        if !config.content_types.is_empty() {
            out.push_str(&format!("types = {}\n", config.content_types.join(",")));
        }
        for dir in &config.content_dirs {
            out.push_str(&format!("dir = {}\n", dir.display()));
        }
    }
    for root in &config.roots {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[root]\n");
        out.push_str(&format!("path = {}\n", root.display()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_roots_excludes_and_general() {
        let text = r#"
# demo
[general]
data_dir = ~/.local/share/kylin-search
socket = "/tmp/ksearch demo.sock"
segment_size = 50000
reindex_threshold = 100
reconcile_interval_secs = 30
exclude = .cache
exclude = /mnt/backup

[root]
path = ~/Documents

[root]
path = '/data/work space'
"#;
        let config = parse_config(text).unwrap();
        assert_eq!(config.roots, vec![PathBuf::from("~/Documents"), PathBuf::from("/data/work space")]);
        assert_eq!(config.excludes, vec![".cache".to_string(), "/mnt/backup".to_string()]);
        assert_eq!(config.data_dir, Some(PathBuf::from("~/.local/share/kylin-search")));
        assert_eq!(config.socket, Some(PathBuf::from("/tmp/ksearch demo.sock")));
        assert_eq!(config.segment_size, Some(50000));
        assert_eq!(config.reindex_threshold, Some(100));
        assert_eq!(config.reconcile_interval_secs, Some(30));
    }

    #[test]
    fn rejects_invalid_configs() {
        assert!(parse_config("").is_err());
        assert!(parse_config("[root]\n[general]\n").is_err());
        assert!(parse_config("[general]\nsegment_size = abc\n[root]\npath=/a\n").is_err());
        assert!(parse_config("[general]\nunknown = 1\n[root]\npath=/a\n").is_err());
        assert!(parse_config("[root]\npath=/a\nother=1\n").is_err());
        assert!(parse_config("[general]\nsocket=/tmp/x\n").is_err());
        assert!(parse_config("[general]\nhttp_allow_remote=maybe\n[root]\npath=/a\n").is_err());
    }

    #[test]
    fn parses_and_serializes_http_options() {
        let text = "[general]\nhttp_bind = 127.0.0.1:8765\nhttp_token = secret-token\nhttp_allow_remote = true\n[root]\npath = /a\n";
        let config = parse_config(text).unwrap();
        assert_eq!(config.http_bind, Some("127.0.0.1:8765".to_string()));
        assert_eq!(config.http_token, Some("secret-token".to_string()));
        assert_eq!(config.http_allow_remote, Some(true));
        let serialized = serialize_config(&config);
        assert_eq!(parse_config(&serialized).unwrap(), config);
    }

    #[test]
    fn serialize_round_trips_roots_and_options() {
        let config = FileConfig {
            roots: vec![PathBuf::from("/a"), PathBuf::from("/b c")],
            excludes: vec![".cache".to_string(), "/mnt/x".to_string()],
            data_dir: Some(PathBuf::from("/data/dir")),
            socket: Some(PathBuf::from("/tmp/x.sock")),
            segment_size: Some(50000),
            reindex_threshold: Some(100),
            periodic_reindex_secs: Some(0),
            reconcile_interval_secs: Some(30),
            http_bind: Some("127.0.0.1:9000".to_string()),
            http_token: None,
            http_allow_remote: Some(false),
            content_enabled: None,
            content_dirs: Vec::new(),
            content_types: Vec::new(),
            content_max_file_size: None,
            content_max_index_bytes: None,
            content_parse_timeout_secs: None,
            content_scan_interval_secs: None,
            content_worker_memory_mb: None,
            content_workers: None,
            content_worker_nice: None,
            content_throttle_ms: None,
        };
        let serialized = serialize_config(&config);
        assert_eq!(parse_config(&serialized).unwrap(), config);
    }

    #[test]
    fn parses_and_serializes_content_section() {
        let text = r#"
[general]
data_dir = /tmp/data

[content]
enabled = true
dir = ~/Documents
dir = /data/work
max_file_size = 5242880
max_index_bytes = 1048576
parse_timeout_secs = 5
scan_interval_secs = 0
worker_memory_mb = 128
workers = 2
worker_nice = 10
throttle_ms = 5
types = txt, md, pdf
type = docx

[root]
path = /home/user
"#;
        let config = parse_config(text).unwrap();
        assert_eq!(config.content_enabled, Some(true));
        assert_eq!(
            config.content_dirs,
            vec![PathBuf::from("~/Documents"), PathBuf::from("/data/work")]
        );
        assert_eq!(config.content_types, vec!["txt", "md", "pdf", "docx"]);
        assert_eq!(config.content_max_file_size, Some(5_242_880));
        assert_eq!(config.content_max_index_bytes, Some(1_048_576));
        assert_eq!(config.content_parse_timeout_secs, Some(5));
        assert_eq!(config.content_scan_interval_secs, Some(0));
        assert_eq!(config.content_worker_memory_mb, Some(128));
        assert_eq!(config.content_workers, Some(2));
        assert_eq!(config.content_worker_nice, Some(10));
        assert_eq!(config.content_throttle_ms, Some(5));
        let serialized = serialize_config(&config);
        assert_eq!(parse_config(&serialized).unwrap(), config);
        assert!(parse_config("[content]\nunknown = 1\n[root]\npath=/a\n").is_err());
        assert!(parse_config("[content]\nenabled = maybe\n[root]\npath=/a\n").is_err());
    }
}
