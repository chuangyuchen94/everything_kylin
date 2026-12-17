use crate::protocol::{hex_decode, hex_encode};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// 保存的搜索（书签/筛选器）。文件格式故意用十六进制保存名称和查询，
/// 避免名称/查询里的制表符、换行和特殊字符破坏格式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedSearch {
    pub name: String,
    pub query: String,
}

pub fn default_saved_path() -> Result<PathBuf, String> {
    if let Some(base) = env::var_os("XDG_CONFIG_HOME") {
        if !base.is_empty() {
            return Ok(PathBuf::from(base).join("kylin-search/saved.tsv"));
        }
    }
    match env::var_os("HOME") {
        Some(home) if !home.is_empty() => {
            Ok(PathBuf::from(home).join(".config/kylin-search/saved.tsv"))
        }
        _ => Err("无法确定保存的搜索文件路径，请用 --saved-file 指定".to_string()),
    }
}

pub fn load_saved(path: &Path) -> Result<Vec<SavedSearch>, String> {
    let text = match fs::read_to_string(path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("无法读取保存的搜索 {}: {}", path.display(), error)),
    };
    let mut lines = text.lines();
    let header = lines.next().unwrap_or("");
    if header != "KSSAVED 1" {
        return Err(format!("保存的搜索文件格式不支持: {}", path.display()));
    }
    let mut items = Vec::new();
    for (index, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (name_hex, query_hex) = line
            .split_once('\t')
            .ok_or_else(|| format!("第 {} 行格式错误", index + 2))?;
        let name_bytes = hex_decode(name_hex.trim())?;
        let query_bytes = hex_decode(query_hex.trim())?;
        let name = String::from_utf8(name_bytes).map_err(|_| "保存的名称不是 UTF-8".to_string())?;
        let query = String::from_utf8(query_bytes).map_err(|_| "保存的查询不是 UTF-8".to_string())?;
        items.push(SavedSearch { name, query });
    }
    Ok(items)
}

pub fn save_saved(path: &Path, items: &[SavedSearch]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("无法创建目录 {}: {}", parent.display(), error))?;
        }
    }
    let mut text = String::from("KSSAVED 1\n");
    for item in items {
        text.push_str(&hex_encode(item.name.as_bytes()));
        text.push('\t');
        text.push_str(&hex_encode(item.query.as_bytes()));
        text.push('\n');
    }
    let temp = PathBuf::from(format!("{}.tmp.{}", path.display(), std::process::id()));
    fs::write(&temp, text).map_err(|error| format!("无法写入 {}: {}", temp.display(), error))?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("无法替换 {}: {}", path.display(), error));
    }
    Ok(())
}

pub fn validate_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("名称不能为空".to_string());
    }
    if trimmed.chars().count() > 128 {
        return Err("名称不能超过 128 个字符".to_string());
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        return Err("名称不能包含控制字符".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn add_saved(items: &mut Vec<SavedSearch>, name: &str, query: &str) -> Result<(), String> {
    let name = validate_name(name)?;
    let query = query.trim();
    if query.is_empty() {
        return Err("查询不能为空".to_string());
    }
    if let Some(existing) = items.iter_mut().find(|item| item.name == name) {
        existing.query = query.to_string();
    } else {
        items.push(SavedSearch {
            name,
            query: query.to_string(),
        });
    }
    Ok(())
}

pub fn remove_saved(items: &mut Vec<SavedSearch>, name: &str) -> bool {
    let before = items.len();
    items.retain(|item| item.name != name);
    items.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        env::temp_dir().join(format!(
            "ksearch_saved_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn saved_round_trip_and_update() {
        let path = temp_path("roundtrip");
        let mut items = load_saved(&path).unwrap();
        add_saved(&mut items, "报告", "ext:pdf 报告").unwrap();
        add_saved(&mut items, "带空格 的名字", "a\tb\nc").unwrap();
        add_saved(&mut items, "报告", "ext:docx 报告").unwrap();
        assert_eq!(items.len(), 2);
        save_saved(&path, &items).unwrap();
        let loaded = load_saved(&path).unwrap();
        assert_eq!(loaded, items);
        assert_eq!(loaded[0].query, "ext:docx 报告");
        assert!(remove_saved(&mut items, "报告"));
        assert!(!remove_saved(&mut items, "不存在"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn rejects_invalid_names_and_files() {
        let mut items = Vec::new();
        assert!(add_saved(&mut items, "", "x").is_err());
        assert!(add_saved(&mut items, "ok", "   ").is_err());
        let path = temp_path("bad");
        fs::write(&path, "not a saved file\n").unwrap();
        assert!(load_saved(&path).is_err());
        let _ = fs::remove_file(&path);
    }
}
