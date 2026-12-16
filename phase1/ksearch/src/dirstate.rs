use crate::engine::{join_child, normalize_root_bytes};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
#[cfg(not(unix))]
use std::time::{SystemTime, UNIX_EPOCH};

const MAGIC: &[u8; 8] = b"KSDIR001";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirTimes {
    pub mtime_ns: i64,
    pub ctime_ns: i64,
}

#[cfg(not(unix))]
fn system_time_to_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => {
            let nanos = duration.as_nanos();
            if nanos > i64::MAX as u128 {
                i64::MAX
            } else {
                nanos as i64
            }
        }
        Err(_) => 0,
    }
}

#[cfg(unix)]
pub fn times_from_metadata(metadata: &fs::Metadata) -> DirTimes {
    use std::os::unix::fs::MetadataExt;
    let mtime_ns = metadata
        .mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.mtime_nsec());
    let ctime_ns = metadata
        .ctime()
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.ctime_nsec());
    DirTimes {
        mtime_ns,
        ctime_ns,
    }
}

#[cfg(not(unix))]
pub fn times_from_metadata(metadata: &fs::Metadata) -> DirTimes {
    let mtime_ns = metadata.modified().map(system_time_to_ns).unwrap_or(0);
    DirTimes {
        mtime_ns,
        ctime_ns: mtime_ns,
    }
}

#[cfg(unix)]
fn os_name_bytes(name: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    name.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_name_bytes(name: &OsStr) -> Vec<u8> {
    name.to_string_lossy().as_bytes().to_vec()
}

fn times_of_path(path: &Path) -> Option<DirTimes> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_dir() {
        return None;
    }
    Some(times_from_metadata(&metadata))
}

/// 扫描目录树，只记录目录路径和 mtime/ctime（在读取目录项之前采集时间），
/// 写入 out 并返回内存表。不跟随符号链接，跳过 excludes 中的目录。
pub fn build_dir_state(
    root: &Path,
    out: &Path,
    excludes: &[PathBuf],
) -> Result<HashMap<Vec<u8>, DirTimes>, String> {
    let metadata = fs::symlink_metadata(root)
        .map_err(|error| format!("无法读取根目录 {}: {}", root.display(), error))?;
    if !metadata.file_type().is_dir() {
        return Err(format!("根路径不是目录: {}", root.display()));
    }
    let root_bytes = normalize_root_bytes(root);
    let mut records: Vec<(Vec<u8>, DirTimes)> = Vec::new();
    let mut stack: Vec<(PathBuf, Vec<u8>)> = vec![(root.to_path_buf(), root_bytes)];

    while let Some((path, bytes)) = stack.pop() {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if !metadata.file_type().is_dir() {
            continue;
        }
        // 时间必须在读目录项之前取：读完之后发生的任何变化都会让之后的
        // mtime/ctime 与这里不同，下次对账就会重新检查这个目录。
        let times = times_from_metadata(&metadata);
        records.push((bytes.clone(), times));
        let entries = match fs::read_dir(&path) {
            Ok(value) => value,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(value) => value,
                Err(_) => continue,
            };
            if !file_type.is_dir() {
                continue;
            }
            let child_path = entry.path();
            if excludes.iter().any(|excluded| excluded == &child_path) {
                continue;
            }
            let child_bytes = join_child(&bytes, &os_name_bytes(&entry.file_name()));
            stack.push((child_path, child_bytes));
        }
    }

    records.sort_by(|left, right| left.0.cmp(&right.0));
    let temp_path = PathBuf::from(format!("{}.tmp", out.display()));
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("无法创建目录 {}: {}", parent.display(), error))?;
        }
    }
    let result = (|| -> Result<(), String> {
        let file = File::create(&temp_path)
            .map_err(|error| format!("无法创建目录状态文件 {}: {}", temp_path.display(), error))?;
        let mut writer = BufWriter::new(file);
        writer
            .write_all(&[0u8; HEADER_LEN])
            .map_err(|error| format!("写目录状态文件失败: {}", error))?;
        for (path, times) in &records {
            if path.len() > u32::MAX as usize {
                return Err("目录路径过长".to_string());
            }
            writer
                .write_all(&(path.len() as u32).to_le_bytes())
                .map_err(|error| format!("写目录状态文件失败: {}", error))?;
            writer
                .write_all(path)
                .map_err(|error| format!("写目录状态文件失败: {}", error))?;
            writer
                .write_all(&times.mtime_ns.to_le_bytes())
                .map_err(|error| format!("写目录状态文件失败: {}", error))?;
            writer
                .write_all(&times.ctime_ns.to_le_bytes())
                .map_err(|error| format!("写目录状态文件失败: {}", error))?;
        }
        writer
            .flush()
            .map_err(|error| format!("刷写目录状态文件失败: {}", error))?;
        drop(writer);

        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&VERSION.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&(records.len() as u64).to_le_bytes());
        let mut file = fs::OpenOptions::new()
            .write(true)
            .open(&temp_path)
            .map_err(|error| format!("无法回写目录状态头: {}", error))?;
        use std::io::Seek;
        file.seek(std::io::SeekFrom::Start(0))
            .map_err(|error| format!("无法回写目录状态头: {}", error))?;
        file.write_all(&header)
            .map_err(|error| format!("无法回写目录状态头: {}", error))?;
        file.flush()
            .map_err(|error| format!("无法回写目录状态头: {}", error))?;
        fs::rename(&temp_path, out)
            .map_err(|error| format!("无法替换目录状态文件 {}: {}", out.display(), error))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result?;

    let mut map = HashMap::with_capacity(records.len());
    for (path, times) in records {
        map.insert(path, times);
    }
    Ok(map)
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, String> {
    data.get(offset..offset + 4)
        .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        .ok_or_else(|| "目录状态文件被截断".to_string())
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64, String> {
    data.get(offset..offset + 8)
        .map(|bytes| {
            u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ])
        })
        .ok_or_else(|| "目录状态文件被截断".to_string())
}

fn read_i64(data: &[u8], offset: usize) -> Result<i64, String> {
    read_u64(data, offset).map(|value| value as i64)
}

pub fn load_dir_state(path: &Path) -> Result<HashMap<Vec<u8>, DirTimes>, String> {
    let data = fs::read(path)
        .map_err(|error| format!("无法读取目录状态文件 {}: {}", path.display(), error))?;
    if data.len() < HEADER_LEN {
        return Err("目录状态文件过短".to_string());
    }
    if &data[0..8] != MAGIC {
        return Err("目录状态文件魔数不匹配".to_string());
    }
    let version = read_u32(&data, 8)?;
    if version != VERSION {
        return Err(format!("不支持的目录状态文件版本: {}", version));
    }
    let count = read_u64(&data, 16)? as usize;
    let mut offset = HEADER_LEN;
    let mut map: HashMap<Vec<u8>, DirTimes> = HashMap::with_capacity(count.min(1_000_000));
    for _ in 0..count {
        let path_len = read_u32(&data, offset)? as usize;
        offset += 4;
        let end = offset
            .checked_add(path_len)
            .ok_or_else(|| "目录状态文件路径长度溢出".to_string())?;
        if end + 16 > data.len() {
            return Err("目录状态文件被截断".to_string());
        }
        let dir_path = data[offset..end].to_vec();
        offset = end;
        let mtime_ns = read_i64(&data, offset)?;
        let ctime_ns = read_i64(&data, offset + 8)?;
        offset += 16;
        map.insert(
            dir_path,
            DirTimes {
                mtime_ns,
                ctime_ns,
            },
        );
    }
    if map.is_empty() {
        return Err("目录状态文件不包含任何目录".to_string());
    }
    Ok(map)
}

pub fn dir_times_now(path: &[u8]) -> Option<DirTimes> {
    let path = path_to_pathbuf(path);
    times_of_path(&path)
}

fn path_to_pathbuf(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(bytes.to_vec()))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_state_round_trip_and_exclusion() {
        let base = std::env::temp_dir().join(format!("ksearch_dirstate_{}", std::process::id()));
        let root = base.join("root");
        let excluded = root.join(".data");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(&excluded).unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        fs::write(root.join("sub").join("b.txt"), b"b").unwrap();
        fs::write(excluded.join("hidden.txt"), b"x").unwrap();

        let state_path = base.join("dirs.state");
        let map = build_dir_state(&root, &state_path, &[excluded.clone()]).unwrap();
        assert!(map.contains_key(&normalize_root_bytes(&root)));
        assert!(map.contains_key(&join_child(&normalize_root_bytes(&root), b"sub")));
        assert!(!map.contains_key(&normalize_root_bytes(&excluded)));

        let loaded = load_dir_state(&state_path).unwrap();
        assert_eq!(loaded.len(), map.len());
        for (path, times) in &map {
            assert_eq!(loaded.get(path), Some(times));
        }
        fs::remove_dir_all(&base).unwrap();
    }
}
