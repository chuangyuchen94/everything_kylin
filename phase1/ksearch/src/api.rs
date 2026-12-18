use crate::content::ContentMatch;
use crate::engine::{display_name_component, QueryHit};
use std::collections::BTreeMap;

/// 自动化 JSON 契约版本。字段只增不改，破坏性变更必须升版本号。
pub const SCHEMA_VERSION: u32 = 1;
/// Unix socket 行协议版本。
pub const PROTOCOL_VERSION: u32 = 1;
pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", other as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

pub fn hit_source(hit: &QueryHit) -> &'static str {
    if hit.from_list {
        "efu"
    } else if hit.from_delta {
        "delta"
    } else {
        "base"
    }
}

pub fn hit_source_token(hit: &QueryHit) -> &'static str {
    if hit.from_list {
        "e"
    } else if hit.from_delta {
        "d"
    } else {
        "b"
    }
}

pub fn hit_to_json(hit: &QueryHit) -> String {
    let path = String::from_utf8_lossy(&hit.path);
    let name = String::from_utf8_lossy(display_name_component(&hit.path));
    format!(
        "{{\"name\":{},\"path\":{},\"path_hex\":{},\"kind\":{},\"size\":{},\"mtime_ns\":{},\"source\":{}}}",
        json_string(&name),
        json_string(&path),
        json_string(&crate::protocol::hex_encode(&hit.path)),
        json_string(if hit.is_dir { "dir" } else { "file" }),
        hit.size,
        hit.mtime_ns,
        json_string(hit_source(hit))
    )
}

fn search_json_inner(
    ok: bool,
    command: &str,
    query: Option<&str>,
    limit: Option<usize>,
    threads: Option<usize>,
    elapsed_ms: Option<u64>,
    hits: &[QueryHit],
    extra_field: Option<(&str, &str)>,
) -> String {
    let mut out = String::new();
    out.push('{');
    out.push_str(&format!("\"schema_version\":{}", SCHEMA_VERSION));
    out.push_str(&format!(",\"ok\":{}", if ok { "true" } else { "false" }));
    out.push_str(&format!(",\"command\":{}", json_string(command)));
    if let Some(query) = query {
        out.push_str(&format!(",\"query\":{}", json_string(query)));
    }
    if let Some(limit) = limit {
        out.push_str(&format!(",\"limit\":{}", limit));
    }
    if let Some(threads) = threads {
        out.push_str(&format!(",\"threads\":{}", threads));
    }
    if let Some(elapsed_ms) = elapsed_ms {
        out.push_str(&format!(",\"elapsed_ms\":{}", elapsed_ms));
    }
    if let Some((key, value)) = extra_field {
        out.push_str(&format!(",{}:{}", json_string(key), json_string(value)));
    }
    out.push_str(&format!(",\"count\":{}", hits.len()));
    out.push_str(",\"results\":[");
    for (index, hit) in hits.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&hit_to_json(hit));
    }
    out.push_str("]}");
    out
}

pub fn search_json(
    command: &str,
    query: &str,
    limit: usize,
    threads: usize,
    elapsed_ms: u64,
    hits: &[QueryHit],
) -> String {
    search_json_inner(
        true,
        command,
        Some(query),
        Some(limit),
        Some(threads),
        Some(elapsed_ms),
        hits,
        None,
    )
}

pub fn saved_run_json(
    query: &str,
    saved_name: &str,
    limit: usize,
    threads: usize,
    elapsed_ms: u64,
    hits: &[QueryHit],
) -> String {
    search_json_inner(
        true,
        "saved-run",
        Some(query),
        Some(limit),
        Some(threads),
        Some(elapsed_ms),
        hits,
        Some(("saved", saved_name)),
    )
}

pub fn error_json(command: Option<&str>, message: &str) -> String {
    let mut out = String::new();
    out.push('{');
    out.push_str(&format!("\"schema_version\":{}", SCHEMA_VERSION));
    out.push_str(",\"ok\":false");
    if let Some(command) = command {
        if !command.is_empty() {
            out.push_str(&format!(",\"command\":{}", json_string(command)));
        }
    }
    out.push_str(&format!(",\"error\":{}", json_string(message)));
    out.push('}');
    out
}

pub fn simple_ok_json(command: &str, message: &str) -> String {
    format!(
        "{{\"schema_version\":{},\"ok\":true,\"command\":{},\"message\":{}}}",
        SCHEMA_VERSION,
        json_string(command),
        json_string(message)
    )
}

pub fn health_json() -> String {
    format!(
        "{{\"schema_version\":{},\"ok\":true,\"service\":\"ksearchd\",\"version\":{},\"protocol\":{}}}",
        SCHEMA_VERSION,
        json_string(DAEMON_VERSION),
        PROTOCOL_VERSION
    )
}

pub fn version_json(daemon_version: Option<&str>) -> String {
    let daemon = match daemon_version {
        Some(value) => json_string(value),
        None => "null".to_string(),
    };
    format!(
        "{{\"schema_version\":{},\"ok\":true,\"command\":\"version\",\"schema\":{},\"protocol\":{},\"client_version\":{},\"daemon_version\":{}}}",
        SCHEMA_VERSION,
        SCHEMA_VERSION,
        PROTOCOL_VERSION,
        json_string(DAEMON_VERSION),
        daemon
    )
}

/// 导出/列表类接口的统一形态：`{"schema_version":1,"ok":true,"command":..., ...列表...}`。
pub fn lists_json(lists: &[(String, usize, usize, usize)]) -> String {
    let mut out = String::new();
    out.push('{');
    out.push_str(&format!("\"schema_version\":{}", SCHEMA_VERSION));
    out.push_str(",\"ok\":true,\"command\":\"lists\"");
    out.push_str(&format!(",\"count\":{}", lists.len()));
    out.push_str(",\"lists\":[");
    for (index, (name, entries, files, dirs)) in lists.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"name\":{},\"entries\":{},\"files\":{},\"dirs\":{}}}",
            json_string(name),
            entries,
            files,
            dirs
        ));
    }
    out.push_str("]}");
    out
}

pub fn content_search_json(
    query: &str,
    limit: usize,
    elapsed_ms: u64,
    hits: &[ContentMatch],
) -> String {
    let mut out = String::new();
    out.push('{');
    out.push_str(&format!("\"schema_version\":{}", SCHEMA_VERSION));
    out.push_str(",\"ok\":true,\"command\":\"content\"");
    out.push_str(&format!(",\"query\":{}", json_string(query)));
    out.push_str(&format!(",\"limit\":{}", limit));
    out.push_str(&format!(",\"elapsed_ms\":{}", elapsed_ms));
    out.push_str(&format!(",\"count\":{}", hits.len()));
    out.push_str(",\"results\":[");
    for (index, hit) in hits.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let path = String::from_utf8_lossy(&hit.path);
        let name = String::from_utf8_lossy(display_name_component(&hit.path));
        out.push_str(&format!(
            "{{\"name\":{},\"path\":{},\"path_hex\":{},\"kind\":\"file\",\"size\":{},\"mtime_ns\":{},\"ext\":{},\"snippet\":{},\"truncated\":{},\"score\":{:.4}}}",
            json_string(&name),
            json_string(&path),
            json_string(&crate::protocol::hex_encode(&hit.path)),
            hit.size,
            hit.mtime_ns,
            json_string(&hit.ext),
            json_string(&hit.snippet),
            if hit.truncated { "true" } else { "false" },
            hit.score
        ));
    }
    out.push_str("]}");
    out
}

fn parse_root_index(key: &str, prefix: &str) -> Option<(usize, String)> {
    let rest = key.strip_prefix(prefix)?;
    let (index_part, field) = rest.split_once('.')?;
    let index: usize = index_part.strip_suffix(']')?.parse().ok()?;
    Some((index, field.to_string()))
}

fn typed_scalar(key: &str, value: &str) -> String {
    let bool_key = matches!(
        key,
        "rebuilding"
            | "paused"
            | "http_enabled"
            | "http_allow_remote"
            | "http_token_required"
            | "content_enabled"
            | "content_scanning"
    );
    if bool_key {
        let truthy = matches!(value, "true" | "1" | "yes" | "on");
        return if truthy { "true".to_string() } else { "false".to_string() };
    }
    if key == "http_bind" {
        if value == "-" || value.is_empty() {
            return "null".to_string();
        }
        return json_string(value);
    }
    if matches!(key, "root_hex" | "root" | "base_path" | "daemon_version") {
        if value == "-" && matches!(key, "base_path") {
            return "null".to_string();
        }
        return json_string(value);
    }
    if matches!(
        key,
        "content_types" | "content_unsupported_types" | "content_last_error"
    ) {
        return json_string(value);
    }
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.to_string();
    }
    if value == "-" && matches!(key, "base_path") {
        return "null".to_string();
    }
    json_string(value)
}

/// 把守护进程 `STATUS` 的 key=value 行转成稳定 JSON 结构。
pub fn status_lines_to_json(lines: &[String]) -> String {
    status_lines_to_json_as(lines, "status")
}

pub fn status_lines_to_json_as(lines: &[String], command: &str) -> String {
    let mut simple: Vec<(String, String)> = Vec::new();
    let mut roots: BTreeMap<usize, BTreeMap<String, String>> = BTreeMap::new();
    let mut lists: BTreeMap<usize, BTreeMap<String, String>> = BTreeMap::new();
    let mut content_dirs: BTreeMap<usize, String> = BTreeMap::new();
    let mut content_errors: BTreeMap<usize, BTreeMap<String, String>> = BTreeMap::new();
    let mut content_skips: BTreeMap<usize, BTreeMap<String, String>> = BTreeMap::new();
    for line in lines {
        let (key, value) = match line.split_once('=') {
            Some(pair) => pair,
            None => continue,
        };
        if let Some((index, field)) = parse_root_index(key, "root[") {
            roots.entry(index).or_default().insert(field, value.to_string());
        } else if let Some((index, field)) = parse_root_index(key, "list[") {
            lists.entry(index).or_default().insert(field, value.to_string());
        } else if let Some((index, field)) = parse_root_index(key, "content_dir[") {
            if field == "path" {
                content_dirs.insert(index, value.to_string());
            }
        } else if let Some((index, field)) = parse_root_index(key, "content_error[") {
            content_errors
                .entry(index)
                .or_default()
                .insert(field, value.to_string());
        } else if let Some((index, field)) = parse_root_index(key, "content_skip[") {
            content_skips
                .entry(index)
                .or_default()
                .insert(field, value.to_string());
        } else {
            simple.push((key.to_string(), value.to_string()));
        }
    }

    let mut out = String::new();
    out.push('{');
    out.push_str(&format!("\"schema_version\":{}", SCHEMA_VERSION));
    out.push_str(&format!(",\"ok\":true,\"command\":{}", json_string(command)));
    out.push_str(",\"result\":{");
    let mut first = true;
    for (key, value) in &simple {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&format!("{}:{}", json_string(key), typed_scalar(key, value)));
    }
    if !roots.is_empty() {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str("\"root_details\":[");
        for (position, (_, fields)) in roots.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            out.push('{');
            let mut inner_first = true;
            for key in &["path", "base_files", "base_segments", "base_path"] {
                let value = match fields.get(*key) {
                    Some(value) => value,
                    None => continue,
                };
                if !inner_first {
                    out.push(',');
                }
                inner_first = false;
                let typed = if *key == "base_path" && value == "-" {
                    "null".to_string()
                } else if *key == "path" || *key == "base_path" {
                    json_string(value)
                } else {
                    typed_scalar(key, value)
                };
                out.push_str(&format!("{}:{}", json_string(key), typed));
            }
            out.push('}');
        }
        out.push(']');
    }
    if !lists.is_empty() {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str("\"lists\":[");
        for (position, (_, fields)) in lists.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            out.push('{');
            let mut inner_first = true;
            for key in &["name", "entries", "files", "dirs"] {
                let value = match fields.get(*key) {
                    Some(value) => value,
                    None => continue,
                };
                if !inner_first {
                    out.push(',');
                }
                inner_first = false;
                let typed = if *key == "name" {
                    json_string(value)
                } else {
                    typed_scalar(key, value)
                };
                out.push_str(&format!("{}:{}", json_string(key), typed));
            }
            out.push('}');
        }
        out.push(']');
    }
    if !content_dirs.is_empty() {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str("\"content_dirs\":[");
        for (position, (_, path)) in content_dirs.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            out.push_str(&json_string(path));
        }
        out.push(']');
    }
    if !content_errors.is_empty() {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str("\"content_error_details\":[");
        for (position, (_, fields)) in content_errors.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            let path = fields.get("path").map(String::as_str).unwrap_or("");
            let reason = fields.get("reason").map(String::as_str).unwrap_or("");
            out.push_str(&format!(
                "{{\"path\":{},\"reason\":{}}}",
                json_string(path),
                json_string(reason)
            ));
        }
        out.push(']');
    }
    if !content_skips.is_empty() {
        if !first {
            out.push(',');
        }
        out.push_str("\"content_skip_details\":[");
        for (position, (_, fields)) in content_skips.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            let path = fields.get("path").map(String::as_str).unwrap_or("");
            let reason = fields.get("reason").map(String::as_str).unwrap_or("");
            out.push_str(&format!(
                "{{\"path\":{},\"reason\":{}}}",
                json_string(path),
                json_string(reason)
            ));
        }
        out.push(']');
    }
    out.push_str("}}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_string_escapes_control_and_unicode() {
        assert_eq!(json_string("a\"b\\c\n\t"), "\"a\\\"b\\\\c\\n\\t\"");
        assert_eq!(json_string("报告"), "\"报告\"");
        assert_eq!(json_string("\u{01}"), "\"\\u0001\"");
    }

    #[test]
    fn search_json_contains_stable_fields() {
        let hits = vec![
            QueryHit {
                path: b"/tmp/a.txt".to_vec(),
                size: 3,
                mtime_ns: 42,
                from_delta: false,
                from_list: false,
                is_dir: false,
            },
            QueryHit {
                path: "/tmp/导入.pdf".as_bytes().to_vec(),
                size: 10,
                mtime_ns: 0,
                from_delta: false,
                from_list: true,
                is_dir: false,
            },
        ];
        let json = search_json("search", "a \"b\"", 10, 2, 7, &hits);
        assert!(json.contains("\"schema_version\":1"));
        assert!(json.contains("\"command\":\"search\""));
        assert!(json.contains("\"count\":2"));
        assert!(json.contains("\"source\":\"base\""));
        assert!(json.contains("\"source\":\"efu\""));
        assert!(json.contains("\"path_hex\":\"2f746d702f612e747874\""));
        assert!(json.contains("\"name\":\"a.txt\""));
    }

    #[test]
    fn status_lines_convert_to_typed_json() {
        let lines = vec![
            "roots=1".to_string(),
            "root=/tmp/r".to_string(),
            "base_files=3".to_string(),
            "paused=true".to_string(),
            "http_bind=-".to_string(),
            "root[0].path=/tmp/r".to_string(),
            "root[0].base_files=3".to_string(),
            "root[0].base_path=-".to_string(),
            "list[0].name=导入".to_string(),
            "list[0].entries=2".to_string(),
            "content_enabled=true".to_string(),
            "content_indexed=3".to_string(),
            "content_dir[0].path=/tmp/docs".to_string(),
            "content_error[0].path=/tmp/docs/bad.pdf".to_string(),
            "content_error[0].reason=PDF 解析失败".to_string(),
        ];
        let json = status_lines_to_json(&lines);
        assert!(json.contains("\"roots\":1"));
        assert!(json.contains("\"paused\":true"));
        assert!(json.contains("\"http_bind\":null"));
        assert!(json.contains("\"root_details\":[{\"path\":\"/tmp/r\",\"base_files\":3,\"base_path\":null}]"));
        assert!(json.contains("\"lists\":[{\"name\":\"导入\",\"entries\":2}]"));
        assert!(json.contains("\"content_enabled\":true"));
        assert!(json.contains("\"content_dirs\":[\"/tmp/docs\"]"));
        assert!(json.contains("\"content_error_details\":[{\"path\":\"/tmp/docs/bad.pdf\",\"reason\":\"PDF 解析失败\"}]"));
    }

    #[test]
    fn content_search_json_has_snippets() {
        let hits = vec![ContentMatch {
            path: "/tmp/报告.docx".as_bytes().to_vec(),
            size: 100,
            mtime_ns: 7,
            ext: "docx".to_string(),
            snippet: "年度预算报告".to_string(),
            truncated: false,
            score: 1.0,
        }];
        let json = content_search_json("预算", 10, 2, &hits);
        assert!(json.starts_with("{\"schema_version\":1,\"ok\":true"));
        assert!(json.contains("\"command\":\"content\""));
        assert!(json.contains("\"name\":\"报告.docx\""));
        assert!(json.contains("\"snippet\":\"年度预算报告\""));
        assert!(json.contains("\"ext\":\"docx\""));
    }

    #[test]
    fn lists_and_errors_json_are_valid_shapes() {
        let lists = lists_json(&[("demo".to_string(), 2, 1, 1)]);
        assert!(lists.contains("\"lists\":[{\"name\":\"demo\",\"entries\":2,\"files\":1,\"dirs\":1}]"));
        let error = error_json(Some("search"), "坏\"查询\"");
        assert!(error.starts_with("{\"schema_version\":1,\"ok\":false"));
        assert!(error.contains("\"command\":\"search\""));
    }
}
