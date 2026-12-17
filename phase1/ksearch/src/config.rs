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
                other => {
                    return Err(format!("第 {} 行: 未知配置项 {}", line_no, other));
                }
            },
        }
    }
    finish_root(section, root_has_path, text.lines().count() + 1)?;
    if config.roots.is_empty() {
        return Err("配置至少需要一个 [root] path".to_string());
    }
    Ok(config)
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
    }
}
