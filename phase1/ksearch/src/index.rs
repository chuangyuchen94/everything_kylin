use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::Mutex;
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAGIC: &[u8; 8] = b"KYLNP2IX";
const VERSION: u32 = 4;
const HEADER_LEN: usize = 104;

// 索引文件头里的四个全局信息段
const HDR_DIR_PARENTS: usize = 40;
const HDR_DIR_NAMES: usize = 56;
const HDR_DIR_NAME_OFFSETS: usize = 72;
const HDR_SEGMENT_TABLE: usize = 88;

// 每个索引段内部的 9 个段
const SEG_SECTION_COUNT: usize = 9;
const SEG_NAMES: usize = 0;
const SEG_FILE_NAME_OFF: usize = 1;
const SEG_FILE_DIRS: usize = 2;
const SEG_FILE_META: usize = 3;
const SEG_SORTED_IDS: usize = 4;
const SEG_SORTED_FOLDED: usize = 5;
const SEG_SORTED_FOLDED_OFF: usize = 6;
const SEG_GRAM_ENTRIES: usize = 7;
const SEG_GRAM_POSTINGS: usize = 8;
const SEG_DESC_LEN: usize = 8 + SEG_SECTION_COUNT * 16;
pub const SEG_SECTION_NAMES: [&str; SEG_SECTION_COUNT] = [
    "names",
    "file_name_offsets",
    "file_dirs",
    "file_meta",
    "sorted_ids",
    "sorted_folded",
    "sorted_folded_offsets",
    "gram_entries",
    "gram_postings",
];

const DIR_PARENTS: usize = 0;
const DIR_NAMES: usize = 1;
const DIR_NAME_OFF: usize = 2;
pub const DIR_SECTION_NAMES: [&str; 3] = ["dir_parents", "dir_names", "dir_name_offsets"];

const ZEROES: [u8; 8] = [0; 8];
const SCAN_BLOCK_SIZE: usize = 1024;
const SCAN_INITIAL_BLOCKS: usize = 4;

#[derive(Debug)]
struct FileRec {
    dir: u32,
    name: Vec<u8>,
    size: u64,
    mtime_ns: i64,
}

#[derive(Debug)]
struct DirRec {
    parent: u32,
    name: Vec<u8>,
}

#[derive(Clone)]
struct SegmentMeta {
    file_count: usize,
    infos: [(u64, u64); SEG_SECTION_COUNT],
}

struct SegmentDesc {
    file_count: usize,
    infos: [(usize, usize); SEG_SECTION_COUNT],
}

pub struct BuildSummary {
    pub file_count: usize,
    pub dir_count: usize,
    pub segment_count: usize,
    pub segment_size: usize,
    pub unique_trigrams: usize,
    pub posting_count: usize,
    pub trigram_ms: f64,
    pub write_ms: f64,
    pub scan_sort_ms: f64,
    pub total_ms: f64,
    pub index_bytes: u64,
    pub io_errors: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hit {
    pub segment: u32,
    pub id: u32,
}

pub struct QueryResult {
    pub hits: Vec<Hit>,
    pub method: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub enum QueryMode {
    Auto,
    Prefix,
    Substring,
    Scan,
}

impl QueryMode {
    pub fn parse(text: &str) -> Result<QueryMode, String> {
        match text {
            "auto" => Ok(QueryMode::Auto),
            "prefix" => Ok(QueryMode::Prefix),
            "substring" => Ok(QueryMode::Substring),
            "scan" => Ok(QueryMode::Scan),
            other => Err(format!(
                "未知查询模式 \"{}\"，可选 auto / prefix / substring / scan",
                other
            )),
        }
    }
}

#[cfg(unix)]
mod mmap_file {
    use std::fs::File;
    use std::io;
    use std::os::raw::{c_int, c_void};
    use std::os::unix::io::AsRawFd;
    use std::path::Path;

    extern "C" {
        fn mmap(
            addr: *mut c_void,
            length: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: i64,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, length: usize) -> c_int;
    }

    const PROT_READ: c_int = 1;
    const MAP_PRIVATE: c_int = 2;

    pub struct MmapRegion {
        ptr: *mut u8,
        len: usize,
    }

    // 映射是只读的，且整个 Index 生命周期内不会被修改。
    unsafe impl Send for MmapRegion {}
    unsafe impl Sync for MmapRegion {}

    impl MmapRegion {
        pub fn open(path: &Path) -> Result<MmapRegion, String> {
            let file = File::open(path)
                .map_err(|error| format!("无法打开索引文件 {}: {}", path.display(), error))?;
            let length = file
                .metadata()
                .map_err(|error| format!("无法读取索引文件大小: {}", error))?
                .len();
            if length == 0 || length > usize::MAX as u64 {
                return Err("索引文件为空或过大，无法映射".to_string());
            }
            let len = length as usize;
            let pointer = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    len,
                    PROT_READ,
                    MAP_PRIVATE,
                    file.as_raw_fd(),
                    0,
                )
            };
            if pointer == usize::MAX as *mut c_void {
                return Err(format!(
                    "mmap 索引文件失败: {}",
                    io::Error::last_os_error()
                ));
            }
            Ok(MmapRegion {
                ptr: pointer as *mut u8,
                len,
            })
        }

        pub fn bytes(&self) -> &[u8] {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    impl Drop for MmapRegion {
        fn drop(&mut self) {
            unsafe {
                munmap(self.ptr as *mut c_void, self.len);
            }
        }
    }
}

enum Backing {
    #[cfg(unix)]
    Mmap(mmap_file::MmapRegion),
    Owned(Vec<u8>),
}

impl Backing {
    fn bytes(&self) -> &[u8] {
        match self {
            #[cfg(unix)]
            Backing::Mmap(region) => region.bytes(),
            Backing::Owned(data) => data,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            #[cfg(unix)]
            Backing::Mmap(_) => "mmap",
            Backing::Owned(_) => "read",
        }
    }
}

fn load_backing(path: &Path, use_mmap: bool) -> Result<Backing, String> {
    #[cfg(unix)]
    {
        if use_mmap {
            return Ok(Backing::Mmap(mmap_file::MmapRegion::open(path)?));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = use_mmap;
    }
    let data = fs::read(path)
        .map_err(|error| format!("无法读取索引文件 {}: {}", path.display(), error))?;
    Ok(Backing::Owned(data))
}

#[cfg(unix)]
fn os_bytes(value: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    value.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_bytes(value: &OsStr) -> Vec<u8> {
    value.to_string_lossy().as_bytes().to_vec()
}

/// 对有效 UTF-8 做 NFKC 规范化后小写折叠；非法 UTF-8 的文件名退回 ASCII 小写。
/// NFKC 能统一全角/半角、组合字符分解形式（如 café 的 NFC/NFD）。
/// 注意：仍不处理 ß→ss 这类完整 casefold 特例。
pub(crate) fn fold_bytes(input: &[u8]) -> Vec<u8> {
    use unicode_normalization::UnicodeNormalization;
    if input.is_ascii() {
        return input.iter().map(|b| b.to_ascii_lowercase()).collect();
    }
    match std::str::from_utf8(input) {
        Ok(text) => {
            let normalized: String = text.nfkc().collect();
            let mut out = String::with_capacity(normalized.len());
            for ch in normalized.chars() {
                for lower in ch.to_lowercase() {
                    out.push(lower);
                }
            }
            out.into_bytes()
        }
        Err(_) => input.iter().map(|b| b.to_ascii_lowercase()).collect(),
    }
}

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

fn encode_varint(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn decode_postings(mut bytes: &[u8], out: &mut Vec<u32>) -> Result<(), String> {
    let mut previous: u32 = 0;
    while !bytes.is_empty() {
        let mut shift: u32 = 0;
        let mut delta: u32 = 0;
        loop {
            if bytes.is_empty() {
                return Err("倒排表 varint 被截断".to_string());
            }
            let byte = bytes[0];
            bytes = &bytes[1..];
            if shift >= 32 {
                return Err("倒排表 varint 溢出".to_string());
            }
            delta |= ((byte & 0x7f) as u32) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        previous = previous
            .checked_add(delta)
            .ok_or_else(|| "倒排表条目编号溢出".to_string())?;
        out.push(previous);
    }
    Ok(())
}

fn build_trigrams(folded: &[Vec<u8>]) -> (Vec<(u32, u64)>, Vec<u8>, usize) {
    let mut map: HashMap<u32, Vec<u32>> = HashMap::new();

    for (id, name) in folded.iter().enumerate() {
        if name.len() < 3 {
            continue;
        }
        let mut grams: Vec<u32> = Vec::with_capacity(name.len() - 2);
        for window in name.windows(3) {
            grams.push(
                ((window[0] as u32) << 16) | ((window[1] as u32) << 8) | window[2] as u32,
            );
        }
        grams.sort_unstable();
        grams.dedup();
        for gram in grams {
            map.entry(gram).or_default().push(id as u32);
        }
    }

    let mut items: Vec<(u32, Vec<u32>)> = map.into_iter().collect();
    items.sort_unstable_by_key(|item| item.0);

    let mut entries: Vec<(u32, u64)> = Vec::with_capacity(items.len());
    let mut postings: Vec<u8> = Vec::new();
    let mut posting_count: usize = 0;

    for (gram, ids) in items {
        entries.push((gram, postings.len() as u64));
        let mut previous: u32 = 0;
        for id in ids {
            posting_count += 1;
            encode_varint(id - previous, &mut postings);
            previous = id;
        }
    }

    (entries, postings, posting_count)
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn u32_section(values: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 4);
    for value in values {
        put_u32(&mut out, *value);
    }
    out
}

fn checked_u32_offset(length: usize) -> Result<u32, String> {
    if length > u32::MAX as usize {
        return Err("字符串区超过 4 GiB，当前原型不支持".to_string());
    }
    Ok(length as u32)
}

fn write_section<W: Write>(
    out: &mut W,
    position: &mut u64,
    data: &[u8],
    info: &mut (u64, u64),
) -> io::Result<()> {
    let padding = ((8 - (*position as usize % 8)) % 8) as usize;
    if padding > 0 {
        out.write_all(&ZEROES[..padding])?;
        *position += padding as u64;
    }
    *info = (*position, data.len() as u64);
    out.write_all(data)?;
    *position += data.len() as u64;
    Ok(())
}

fn header_bytes(
    file_count: usize,
    dir_count: usize,
    segment_count: usize,
    dir_infos: &[(u64, u64); 3],
    segment_table: (u64, u64),
) -> Vec<u8> {
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(MAGIC);
    put_u32(&mut header, VERSION);
    put_u32(&mut header, 0);
    put_u64(&mut header, file_count as u64);
    put_u64(&mut header, dir_count as u64);
    put_u32(&mut header, segment_count as u32);
    put_u32(&mut header, 0);
    for info in dir_infos {
        put_u64(&mut header, info.0);
        put_u64(&mut header, info.1);
    }
    put_u64(&mut header, segment_table.0);
    put_u64(&mut header, segment_table.1);
    header
}

fn flush_segment<W: Write>(
    writer: &mut W,
    position: &mut u64,
    files: &[FileRec],
) -> Result<(SegmentMeta, f64, f64, usize, usize), String> {
    let file_count = files.len();
    let trigger_started = Instant::now();
    let folded: Vec<Vec<u8>> = files.iter().map(|file| fold_bytes(&file.name)).collect();
    let (gram_entries, gram_postings, posting_count) = build_trigrams(&folded);
    let trigram_ms = trigger_started.elapsed().as_secs_f64() * 1000.0;

    let write_started = Instant::now();
    let mut infos = [(0u64, 0u64); SEG_SECTION_COUNT];

    let mut names_blob: Vec<u8> = Vec::new();
    let mut name_offsets: Vec<u32> = Vec::with_capacity(file_count + 1);
    name_offsets.push(0);
    for file in files {
        names_blob.extend_from_slice(&file.name);
        name_offsets.push(checked_u32_offset(names_blob.len())?);
    }
    write_section(writer, position, &names_blob, &mut infos[SEG_NAMES])
        .map_err(|error| format!("写索引失败: {}", error))?;
    let bytes = u32_section(&name_offsets);
    write_section(writer, position, &bytes, &mut infos[SEG_FILE_NAME_OFF])
        .map_err(|error| format!("写索引失败: {}", error))?;
    drop(names_blob);
    drop(name_offsets);

    let mut bytes: Vec<u8> = Vec::with_capacity(file_count * 4);
    for file in files {
        put_u32(&mut bytes, file.dir);
    }
    write_section(writer, position, &bytes, &mut infos[SEG_FILE_DIRS])
        .map_err(|error| format!("写索引失败: {}", error))?;
    drop(bytes);

    let mut bytes: Vec<u8> = Vec::with_capacity(file_count * 16);
    for file in files {
        put_u64(&mut bytes, file.size);
        put_u64(&mut bytes, file.mtime_ns as u64);
    }
    write_section(writer, position, &bytes, &mut infos[SEG_FILE_META])
        .map_err(|error| format!("写索引失败: {}", error))?;
    drop(bytes);

    let mut order: Vec<u32> = (0..file_count as u32).collect();
    order.sort_unstable_by(|&left, &right| {
        folded[left as usize]
            .cmp(&folded[right as usize])
            .then_with(|| left.cmp(&right))
    });
    let bytes = u32_section(&order);
    write_section(writer, position, &bytes, &mut infos[SEG_SORTED_IDS])
        .map_err(|error| format!("写索引失败: {}", error))?;
    drop(bytes);

    let mut sorted_folded_blob: Vec<u8> = Vec::new();
    let mut sorted_folded_offsets: Vec<u32> = Vec::with_capacity(file_count + 1);
    sorted_folded_offsets.push(0);
    for id in &order {
        sorted_folded_blob.extend_from_slice(&folded[*id as usize]);
        sorted_folded_offsets.push(checked_u32_offset(sorted_folded_blob.len())?);
    }
    write_section(writer, position, &sorted_folded_blob, &mut infos[SEG_SORTED_FOLDED])
        .map_err(|error| format!("写索引失败: {}", error))?;
    let bytes = u32_section(&sorted_folded_offsets);
    write_section(
        writer,
        position,
        &bytes,
        &mut infos[SEG_SORTED_FOLDED_OFF],
    )
    .map_err(|error| format!("写索引失败: {}", error))?;
    drop(sorted_folded_blob);
    drop(sorted_folded_offsets);
    drop(order);
    drop(folded);

    let mut bytes: Vec<u8> = Vec::with_capacity(gram_entries.len() * 12);
    for (gram, offset) in &gram_entries {
        put_u32(&mut bytes, *gram);
        put_u64(&mut bytes, *offset);
    }
    write_section(writer, position, &bytes, &mut infos[SEG_GRAM_ENTRIES])
        .map_err(|error| format!("写索引失败: {}", error))?;
    drop(bytes);
    write_section(writer, position, &gram_postings, &mut infos[SEG_GRAM_POSTINGS])
        .map_err(|error| format!("写索引失败: {}", error))?;

    let write_ms = write_started.elapsed().as_secs_f64() * 1000.0;
    let meta = SegmentMeta {
        file_count,
        infos,
    };
    Ok((meta, trigram_ms, write_ms, gram_entries.len(), posting_count))
}

fn print_progress(phase: &str, elapsed_ms: f64) {
    println!("[phase] {}: {:.1} ms", phase, elapsed_ms);
}

struct ScanState {
    dirs: Vec<DirRec>,
    file_count: usize,
    posting_count: usize,
    trigram_ms: f64,
    write_ms: f64,
    io_errors: u64,
}

fn scan_and_flush<W: Write>(
    root: &Path,
    writer: &mut W,
    position: &mut u64,
    segment_size: usize,
    segments: &mut Vec<SegmentMeta>,
    excludes: &[PathBuf],
) -> Result<ScanState, String> {
    if !root.is_dir() {
        return Err(format!("语料根目录不存在或不是目录: {}", root.display()));
    }
    let mut dirs: Vec<DirRec> = vec![DirRec {
        parent: 0,
        name: Vec::new(),
    }];
    let mut stack: Vec<(PathBuf, u32)> = vec![(root.to_path_buf(), 0)];
    let mut chunk: Vec<FileRec> = Vec::with_capacity(segment_size.min(65_536));
    let mut io_errors: u64 = 0;
    let mut file_count: usize = 0;
    let mut trigram_ms = 0.0f64;
    let mut write_ms = 0.0f64;
    let mut posting_count = 0usize;

    while let Some((directory, dir_id)) = stack.pop() {
        let iterator = match fs::read_dir(&directory) {
            Ok(value) => value,
            Err(_) => {
                io_errors += 1;
                continue;
            }
        };
        for item in iterator {
            let entry = match item {
                Ok(value) => value,
                Err(_) => {
                    io_errors += 1;
                    continue;
                }
            };
            let file_type = match entry.file_type() {
                Ok(value) => value,
                Err(_) => {
                    io_errors += 1;
                    continue;
                }
            };
            if file_type.is_dir() {
                let entry_path = entry.path();
                if !excludes.is_empty() && excludes.iter().any(|excluded| excluded == &entry_path) {
                    continue;
                }
                if dirs.len() > u32::MAX as usize {
                    return Err("目录数量超过当前原型支持的 2^32".to_string());
                }
                let name = os_bytes(&entry.file_name());
                let next_id = dirs.len() as u32;
                dirs.push(DirRec {
                    parent: dir_id,
                    name,
                });
                stack.push((entry_path, next_id));
            } else if file_type.is_file() {
                if file_count >= u32::MAX as usize {
                    return Err("文件数量超过当前原型支持的 2^32".to_string());
                }
                let metadata = match entry.metadata() {
                    Ok(value) => value,
                    Err(_) => {
                        io_errors += 1;
                        continue;
                    }
                };
                chunk.push(FileRec {
                    dir: dir_id,
                    name: os_bytes(&entry.file_name()),
                    size: metadata.len(),
                    mtime_ns: metadata.modified().map(system_time_to_ns).unwrap_or(0),
                });
                file_count += 1;
                if chunk.len() >= segment_size {
                    let (meta, tri, wr, _grams, posts) =
                        flush_segment(writer, position, &chunk)?;
                    trigram_ms += tri;
                    write_ms += wr;
                    posting_count += posts;
                    segments.push(meta);
                    chunk.clear();
                }
            }
        }
    }

    if !chunk.is_empty() {
        let (meta, tri, wr, _grams, posts) = flush_segment(writer, position, &chunk)?;
        trigram_ms += tri;
        write_ms += wr;
        posting_count += posts;
        segments.push(meta);
    }
    Ok(ScanState {
        dirs,
        file_count,
        posting_count,
        trigram_ms,
        write_ms,
        io_errors,
    })
}

pub fn build_index(
    root: &Path,
    output: &Path,
    segment_size: usize,
) -> Result<BuildSummary, String> {
    build_index_excluding(root, output, segment_size, &[])
}

pub fn build_index_excluding(
    root: &Path,
    output: &Path,
    segment_size: usize,
    excludes: &[PathBuf],
) -> Result<BuildSummary, String> {
    if segment_size == 0 {
        return Err("--segment-size 必须大于 0".to_string());
    }
    let total_started = Instant::now();

    let output_file = File::create(output)
        .map_err(|error| format!("无法创建索引文件 {}: {}", output.display(), error))?;
    let mut writer = BufWriter::new(output_file);
    writer
        .write_all(&vec![0u8; HEADER_LEN])
        .map_err(|error| format!("写索引头失败: {}", error))?;
    let mut position: u64 = HEADER_LEN as u64;

    let mut segment_metas: Vec<SegmentMeta> = Vec::new();
    let state = scan_and_flush(
        root,
        &mut writer,
        &mut position,
        segment_size,
        &mut segment_metas,
        excludes,
    )?;
    let dirs = state.dirs;
    let file_count = state.file_count;
    let posting_count = state.posting_count;
    let trigram_ms = state.trigram_ms;
    let mut write_ms = state.write_ms;
    let io_errors = state.io_errors;
    let segment_count = segment_metas.len();
    if file_count == 0 || segment_count == 0 {
        return Err("目录树中没有找到普通文件".to_string());
    }
    let dir_count = dirs.len();

    let final_write_started = Instant::now();

    // 目录树全局共享，只存一份
    let mut dir_infos = [(0u64, 0u64); 3];
    let mut bytes: Vec<u8> = Vec::with_capacity(dir_count * 4);
    for directory in &dirs {
        put_u32(&mut bytes, directory.parent);
    }
    write_section(&mut writer, &mut position, &bytes, &mut dir_infos[DIR_PARENTS])
        .map_err(|error| format!("写索引失败: {}", error))?;
    drop(bytes);

    let mut dir_names_blob: Vec<u8> = Vec::new();
    let mut dir_name_offsets: Vec<u32> = Vec::with_capacity(dir_count + 1);
    dir_name_offsets.push(0);
    for directory in &dirs {
        dir_names_blob.extend_from_slice(&directory.name);
        dir_name_offsets.push(checked_u32_offset(dir_names_blob.len())?);
    }
    write_section(
        &mut writer,
        &mut position,
        &dir_names_blob,
        &mut dir_infos[DIR_NAMES],
    )
    .map_err(|error| format!("写索引失败: {}", error))?;
    let bytes = u32_section(&dir_name_offsets);
    write_section(
        &mut writer,
        &mut position,
        &bytes,
        &mut dir_infos[DIR_NAME_OFF],
    )
    .map_err(|error| format!("写索引失败: {}", error))?;
    drop(dir_names_blob);
    drop(dir_name_offsets);

    let mut table: Vec<u8> = Vec::with_capacity(segment_count * SEG_DESC_LEN);
    for meta in &segment_metas {
        put_u64(&mut table, meta.file_count as u64);
        for info in &meta.infos {
            put_u64(&mut table, info.0);
            put_u64(&mut table, info.1);
        }
    }
    let mut table_info = (0u64, 0u64);
    write_section(&mut writer, &mut position, &table, &mut table_info)
        .map_err(|error| format!("写索引失败: {}", error))?;

    writer.flush().map_err(|error| format!("刷写索引失败: {}", error))?;
    writer
        .seek(SeekFrom::Start(0))
        .map_err(|error| format!("回写索引头失败: {}", error))?;
    let header = header_bytes(file_count, dir_count, segment_count, &dir_infos, table_info);
    writer
        .write_all(&header)
        .map_err(|error| format!("写索引头失败: {}", error))?;
    writer.flush().map_err(|error| format!("刷写索引头失败: {}", error))?;
    drop(writer);

    write_ms += final_write_started.elapsed().as_secs_f64() * 1000.0;

    let index_bytes = fs::metadata(output)
        .map_err(|error| format!("无法读取索引文件元数据: {}", error))?
        .len();
    let total_ms = total_started.elapsed().as_secs_f64() * 1000.0;
    let scan_sort_ms = (total_ms - trigram_ms - write_ms).max(0.0);

    let unique_trigrams = segment_metas.iter().map(|meta| meta.infos[SEG_GRAM_ENTRIES].1 / 12).sum::<u64>() as usize;
    print_progress("build", total_ms);

    Ok(BuildSummary {
        file_count,
        dir_count,
        segment_count,
        segment_size,
        unique_trigrams,
        posting_count,
        trigram_ms,
        write_ms,
        scan_sort_ms,
        total_ms,
        index_bytes,
        io_errors,
    })
}

fn read_u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn checked_section(data_len: usize, offset: u64, length: u64, name: &str) -> Result<(usize, usize), String> {
    if offset > data_len as u64 || length > data_len as u64 - offset {
        return Err(format!("索引段 {} 越界", name));
    }
    Ok((offset as usize, length as usize))
}

fn expected_len(count: usize, item: usize) -> Result<usize, String> {
    count
        .checked_mul(item)
        .ok_or_else(|| "索引段长度溢出".to_string())
}

pub struct EntryRef<'a> {
    pub name: &'a [u8],
    pub parent_path: &'a [u8],
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ns: i64,
}

pub struct Index {
    backing: Backing,
    file_count: usize,
    dir_count: usize,
    dir_infos: [(usize, usize); 3],
    segments: Vec<SegmentDesc>,
}

impl Index {
    pub fn open_with(path: &Path, use_mmap: bool) -> Result<Index, String> {
        let backing = load_backing(path, use_mmap)?;
        let (file_count, dir_count, dir_infos, segments) = {
            let data = backing.bytes();
            if data.len() < HEADER_LEN {
                return Err("索引文件过短，头部不完整".to_string());
            }
            if &data[0..8] != MAGIC {
                return Err("索引文件魔数不匹配".to_string());
            }
            let version = read_u32_at(data, 8);
            if version != VERSION {
                return Err(format!("不支持的索引版本: {}", version));
            }
            let file_count = read_u64_at(data, 16) as usize;
            let dir_count = read_u64_at(data, 24) as usize;
            let segment_count = read_u32_at(data, 32) as usize;
            if file_count == 0 || dir_count == 0 || segment_count == 0 {
                return Err("索引文件记录的文件、目录或段数为 0".to_string());
            }

            let info_at = |offset: usize, name: &str| -> Result<(usize, usize), String> {
                let off = read_u64_at(data, offset);
                let len = read_u64_at(data, offset + 8);
                checked_section(data.len(), off, len, name)
            };
            let dir_infos = [
                info_at(HDR_DIR_PARENTS, "dir_parents")?,
                info_at(HDR_DIR_NAMES, "dir_names")?,
                info_at(HDR_DIR_NAME_OFFSETS, "dir_name_offsets")?,
            ];
            let segment_table = info_at(HDR_SEGMENT_TABLE, "segment_table")?;
            if dir_infos[DIR_PARENTS].1 != expected_len(dir_count, 4)? {
                return Err("dir_parents 长度与目录数量不符".to_string());
            }
            if dir_infos[DIR_NAME_OFF].1 != expected_len(dir_count + 1, 4)? {
                return Err("dir_name_offsets 长度与目录数量不符".to_string());
            }
            if segment_table.1 != expected_len(segment_count, SEG_DESC_LEN)? {
                return Err("segment_table 长度与段数不符".to_string());
            }

            let mut segments = Vec::with_capacity(segment_count);
            let mut total_files = 0usize;
            for segment_index in 0..segment_count {
                let base = segment_table.0 + segment_index * SEG_DESC_LEN;
                let files_in_segment = read_u64_at(data, base) as usize;
                total_files = total_files
                    .checked_add(files_in_segment)
                    .ok_or_else(|| "段内文件总数溢出".to_string())?;
                let mut infos = [(0usize, 0usize); SEG_SECTION_COUNT];
                for (section, info) in infos.iter_mut().enumerate() {
                    let field = base + 8 + section * 16;
                    *info = checked_section(
                        data.len(),
                        read_u64_at(data, field),
                        read_u64_at(data, field + 8),
                        SEG_SECTION_NAMES[section],
                    )?;
                }
                let checks = [
                    (SEG_FILE_NAME_OFF, expected_len(files_in_segment + 1, 4)?),
                    (SEG_FILE_DIRS, expected_len(files_in_segment, 4)?),
                    (SEG_FILE_META, expected_len(files_in_segment, 16)?),
                    (SEG_SORTED_IDS, expected_len(files_in_segment, 4)?),
                    (SEG_SORTED_FOLDED_OFF, expected_len(files_in_segment + 1, 4)?),
                ];
                for (section, expected) in checks {
                    if infos[section].1 != expected {
                        return Err(format!(
                            "第 {} 段的 {} 段长度与文件数量不符",
                            segment_index, SEG_SECTION_NAMES[section]
                        ));
                    }
                }
                if infos[SEG_GRAM_ENTRIES].1 % 12 != 0 {
                    return Err("gram_entries 长度不是 12 的倍数".to_string());
                }
                segments.push(SegmentDesc {
                    file_count: files_in_segment,
                    infos,
                });
            }
            if total_files != file_count {
                return Err("各段文件数之和与索引头部不一致".to_string());
            }
            (file_count, dir_count, dir_infos, segments)
        };

        Ok(Index {
            backing,
            file_count,
            dir_count,
            dir_infos,
            segments,
        })
    }

    pub fn file_count(&self) -> usize {
        self.file_count
    }

    pub fn dir_count(&self) -> usize {
        self.dir_count
    }

    pub fn index_bytes(&self) -> u64 {
        self.backing.bytes().len() as u64
    }

    pub fn backing_kind(&self) -> &'static str {
        self.backing.kind()
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    pub fn segment_files(&self, segment: usize) -> usize {
        self.segments[segment].file_count
    }

    pub fn segment_section_length(&self, segment: usize, section: usize) -> usize {
        self.segments[segment].infos[section].1
    }

    pub fn dir_section_length(&self, section: usize) -> usize {
        self.dir_infos[section].1
    }

    pub fn total_grams(&self) -> usize {
        self.segments
            .iter()
            .map(|segment| self.seg_section_by_desc(segment, SEG_GRAM_ENTRIES).len() / 12)
            .sum()
    }

    fn seg_section_by_desc(&self, segment: &SegmentDesc, section: usize) -> &[u8] {
        let (offset, length) = segment.infos[section];
        &self.backing.bytes()[offset..offset + length]
    }

    fn seg_section(&self, segment: usize, section: usize) -> &[u8] {
        self.seg_section_by_desc(&self.segments[segment], section)
    }

    fn dir_section(&self, section: usize) -> &[u8] {
        let (offset, length) = self.dir_infos[section];
        &self.backing.bytes()[offset..offset + length]
    }

    fn seg_string(&self, segment: usize, blob_section: usize, offsets_section: usize, id: usize) -> &[u8] {
        let offsets = self.seg_section(segment, offsets_section);
        let start = read_u32_at(offsets, id * 4) as usize;
        let end = read_u32_at(offsets, (id + 1) * 4) as usize;
        &self.seg_section(segment, blob_section)[start..end]
    }

    pub fn file_name(&self, segment: usize, id: usize) -> &[u8] {
        self.seg_string(segment, SEG_NAMES, SEG_FILE_NAME_OFF, id)
    }

    fn dir_name(&self, id: usize) -> &[u8] {
        let offsets = self.dir_section(DIR_NAME_OFF);
        let start = read_u32_at(offsets, id * 4) as usize;
        let end = read_u32_at(offsets, (id + 1) * 4) as usize;
        &self.dir_section(DIR_NAMES)[start..end]
    }

    pub fn file_dir(&self, segment: usize, id: usize) -> u32 {
        read_u32_at(self.seg_section(segment, SEG_FILE_DIRS), id * 4)
    }

    fn dir_parent(&self, id: usize) -> u32 {
        read_u32_at(self.dir_section(DIR_PARENTS), id * 4)
    }

    pub fn file_size(&self, segment: usize, id: usize) -> u64 {
        read_u64_at(self.seg_section(segment, SEG_FILE_META), id * 16)
    }

    pub fn file_mtime_ns(&self, segment: usize, id: usize) -> i64 {
        read_u64_at(self.seg_section(segment, SEG_FILE_META), id * 16 + 8) as i64
    }

    fn sorted_id(&self, segment: usize, position: usize) -> u32 {
        read_u32_at(self.seg_section(segment, SEG_SORTED_IDS), position * 4)
    }

    fn sorted_key(&self, segment: usize, position: usize) -> &[u8] {
        self.seg_string(
            segment,
            SEG_SORTED_FOLDED,
            SEG_SORTED_FOLDED_OFF,
            position,
        )
    }

    fn find_gram(&self, segment: usize, gram: u32) -> Option<usize> {
        let entries = self.seg_section(segment, SEG_GRAM_ENTRIES);
        let count = entries.len() / 12;
        let mut low = 0usize;
        let mut high = count;
        while low < high {
            let middle = low + (high - low) / 2;
            let current = read_u32_at(entries, middle * 12);
            if current < gram {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low < count && read_u32_at(entries, low * 12) == gram {
            Some(low)
        } else {
            None
        }
    }

    fn posting_range(&self, segment: usize, entry_index: usize) -> (usize, usize) {
        let entries = self.seg_section(segment, SEG_GRAM_ENTRIES);
        let count = entries.len() / 12;
        let start = read_u64_at(entries, entry_index * 12 + 4) as usize;
        let end = if entry_index + 1 < count {
            read_u64_at(entries, (entry_index + 1) * 12 + 4) as usize
        } else {
            self.seg_section(segment, SEG_GRAM_POSTINGS).len()
        };
        (start, end)
    }

    fn decode_gram(&self, segment: usize, entry_index: usize) -> Result<Vec<u32>, String> {
        let (start, end) = self.posting_range(segment, entry_index);
        let postings = self.seg_section(segment, SEG_GRAM_POSTINGS);
        if start > end || end > postings.len() {
            return Err("倒排表偏移越界".to_string());
        }
        let mut ids = Vec::new();
        decode_postings(&postings[start..end], &mut ids)?;
        Ok(ids)
    }

    fn file_contains_folded(&self, segment: usize, id: usize, needle: &[u8]) -> bool {
        contains_folded(self.file_name(segment, id), needle)
    }

    pub fn query(
        &self,
        pattern: &str,
        mode: QueryMode,
        limit: usize,
        threads: usize,
    ) -> Result<QueryResult, String> {
        if pattern.is_empty() || limit == 0 {
            return Ok(QueryResult {
                hits: Vec::new(),
                method: "empty",
            });
        }
        let folded = fold_bytes(pattern.as_bytes());
        match mode {
            QueryMode::Prefix => Ok(self.query_prefix(&folded, limit)),
            QueryMode::Scan => self.query_scan(&folded, limit, threads),
            QueryMode::Auto | QueryMode::Substring => {
                if folded.len() >= 3 {
                    self.query_trigram(&folded, limit)
                } else {
                    self.query_scan(&folded, limit, threads)
                }
            }
        }
    }

    fn query_prefix(&self, folded: &[u8], limit: usize) -> QueryResult {
        let mut hits: Vec<Hit> = Vec::new();
        for segment in 0..self.segments.len() {
            let count = self.segments[segment].file_count;
            let mut low = 0usize;
            let mut high = count;
            while low < high {
                let middle = low + (high - low) / 2;
                if self.sorted_key(segment, middle) < folded {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            let mut position = low;
            let mut taken = 0usize;
            while position < count && taken < limit {
                let key = self.sorted_key(segment, position);
                if !key.starts_with(folded) {
                    break;
                }
                hits.push(Hit {
                    segment: segment as u32,
                    id: self.sorted_id(segment, position),
                });
                taken += 1;
                position += 1;
            }
        }
        hits.sort_unstable();
        hits.truncate(limit);
        QueryResult {
            hits,
            method: "prefix",
        }
    }

    fn query_trigram(&self, folded: &[u8], limit: usize) -> Result<QueryResult, String> {
        let mut grams: Vec<u32> = Vec::with_capacity(folded.len() - 2);
        for window in folded.windows(3) {
            grams.push(
                ((window[0] as u32) << 16) | ((window[1] as u32) << 8) | window[2] as u32,
            );
        }
        grams.sort_unstable();
        grams.dedup();

        let mut hits: Vec<Hit> = Vec::new();
        for segment in 0..self.segments.len() {
            let mut lists: Vec<Vec<u32>> = Vec::with_capacity(grams.len());
            let mut missing = false;
            for &gram in &grams {
                let entry = match self.find_gram(segment, gram) {
                    Some(value) => value,
                    None => {
                        missing = true;
                        break;
                    }
                };
                let list = self.decode_gram(segment, entry)?;
                if list.is_empty() {
                    missing = true;
                    break;
                }
                lists.push(list);
            }
            if missing {
                continue;
            }
            let shortest = (0..lists.len())
                .min_by_key(|&index| lists[index].len())
                .unwrap_or(0);
            let mut taken = 0usize;
            'candidates: for &id in &lists[shortest] {
                for (index, list) in lists.iter().enumerate() {
                    if index == shortest {
                        continue;
                    }
                    if list.binary_search(&id).is_err() {
                        continue 'candidates;
                    }
                }
                if self.file_contains_folded(segment, id as usize, folded) {
                    hits.push(Hit {
                        segment: segment as u32,
                        id,
                    });
                    taken += 1;
                    if taken >= limit {
                        break;
                    }
                }
            }
        }
        hits.sort_unstable();
        hits.truncate(limit);
        Ok(QueryResult {
            hits,
            method: "trigram",
        })
    }

    fn query_scan(&self, folded: &[u8], limit: usize, threads: usize) -> Result<QueryResult, String> {
        if threads <= 1 {
            let mut hits: Vec<Hit> = Vec::new();
            'segments: for segment in 0..self.segments.len() {
                for id in 0..self.segments[segment].file_count {
                    if self.file_contains_folded(segment, id, folded) {
                        hits.push(Hit {
                            segment: segment as u32,
                            id: id as u32,
                        });
                        if hits.len() >= limit {
                            break 'segments;
                        }
                    }
                }
            }
            return Ok(QueryResult {
                hits,
                method: "scan",
            });
        }

        let threads = threads.min(64);
        let mut blocks: Vec<(u32, u32, u32)> = Vec::new();
        for (segment, desc) in self.segments.iter().enumerate() {
            let mut start = 0usize;
            while start < desc.file_count {
                let end = (start + SCAN_BLOCK_SIZE).min(desc.file_count);
                blocks.push((segment as u32, start as u32, end as u32));
                start = end;
            }
        }

        // 常见短查询往往在前面几千个文件里就能凑够一页；先串行扫少量块，
        // 命中够数就直接返回，避免为"a"这类查询付出线程启动成本。
        let mut initial_keys: Vec<u64> = Vec::new();
        let mut start_block = 0usize;
        if blocks.len() > SCAN_INITIAL_BLOCKS {
            'initial: for block in blocks.iter().take(SCAN_INITIAL_BLOCKS) {
                let (segment, start, end) = *block;
                for id in start..end {
                    if self.file_contains_folded(segment as usize, id as usize, folded) {
                        initial_keys.push(((segment as u64) << 32) | id as u64);
                        if initial_keys.len() >= limit {
                            break 'initial;
                        }
                    }
                }
            }
            if initial_keys.len() >= limit {
                let hits = initial_keys
                    .into_iter()
                    .map(|value| Hit {
                        segment: (value >> 32) as u32,
                        id: (value & 0xffff_ffff) as u32,
                    })
                    .collect();
                return Ok(QueryResult {
                    hits,
                    method: "scan",
                });
            }
            start_block = SCAN_INITIAL_BLOCKS;
        }

        let next = AtomicUsize::new(start_block);
        let found = AtomicUsize::new(initial_keys.len());
        let collected: Mutex<Vec<u64>> = Mutex::new(initial_keys);
        thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    let mut local: Vec<u64> = Vec::new();
                    loop {
                        if found.load(AtomicOrdering::Relaxed) >= limit {
                            break;
                        }
                        let index = next.fetch_add(1, AtomicOrdering::Relaxed);
                        if index >= blocks.len() {
                            break;
                        }
                        let (segment, start, end) = blocks[index];
                        for id in start..end {
                            if self.file_contains_folded(segment as usize, id as usize, folded) {
                                local.push(((segment as u64) << 32) | id as u64);
                                if local.len() >= limit {
                                    break;
                                }
                            }
                        }
                        if !local.is_empty() {
                            found.fetch_add(local.len(), AtomicOrdering::Relaxed);
                            collected.lock().unwrap().extend(local.drain(..));
                        }
                    }
                });
            }
        });
        let mut raw = collected.into_inner().unwrap();
        raw.sort_unstable();
        raw.truncate(limit);
        let hits = raw
            .into_iter()
            .map(|value| Hit {
                segment: (value >> 32) as u32,
                id: (value & 0xffff_ffff) as u32,
            })
            .collect();
        Ok(QueryResult {
            hits,
            method: "scan-par",
        })
    }

    fn build_dir_paths(&self) -> Vec<Vec<u8>> {
        let mut dir_paths: Vec<Vec<u8>> = Vec::with_capacity(self.dir_count);
        dir_paths.push(Vec::new());
        for dir_id in 1..self.dir_count {
            let parent = self.dir_parent(dir_id) as usize;
            let mut path = if parent < dir_paths.len() {
                dir_paths[parent].clone()
            } else {
                Vec::new()
            };
            path.push(b'/');
            path.extend_from_slice(self.dir_name(dir_id));
            dir_paths.push(path);
        }
        dir_paths
    }

    /// 遍历基础快照里的所有条目（目录在前、文件在后）；visitor 返回 false 时提前停止。
    /// parent_path 是相对 root 的父目录路径（根目录为空字节串，子目录以 `/` 开头）。
    pub fn for_each_entry<F: FnMut(EntryRef<'_>) -> bool>(&self, mut visit: F) {
        let dir_paths = self.build_dir_paths();
        for dir_id in 1..self.dir_count {
            let parent = self.dir_parent(dir_id) as usize;
            let parent_path = dir_paths.get(parent).map(Vec::as_slice).unwrap_or(b"");
            if !visit(EntryRef {
                name: self.dir_name(dir_id),
                parent_path,
                is_dir: true,
                size: 0,
                mtime_ns: 0,
            }) {
                return;
            }
        }
        for segment in 0..self.segments.len() {
            let count = self.segments[segment].file_count;
            for local in 0..count {
                let dir_id = self.file_dir(segment, local) as usize;
                let parent_path = dir_paths.get(dir_id).map(Vec::as_slice).unwrap_or(b"");
                if !visit(EntryRef {
                    name: self.file_name(segment, local),
                    parent_path,
                    is_dir: false,
                    size: self.file_size(segment, local),
                    mtime_ns: self.file_mtime_ns(segment, local),
                }) {
                    return;
                }
            }
        }
    }

    /// 只遍历基础快照里的文件条目。
    pub fn for_each_file<F: FnMut(EntryRef<'_>) -> bool>(&self, mut visit: F) {
        let dir_paths = self.build_dir_paths();
        for segment in 0..self.segments.len() {
            let count = self.segments[segment].file_count;
            for local in 0..count {
                let dir_id = self.file_dir(segment, local) as usize;
                let parent_path = dir_paths.get(dir_id).map(Vec::as_slice).unwrap_or(b"");
                if !visit(EntryRef {
                    name: self.file_name(segment, local),
                    parent_path,
                    is_dir: false,
                    size: self.file_size(segment, local),
                    mtime_ns: self.file_mtime_ns(segment, local),
                }) {
                    return;
                }
            }
        }
    }

    /// 只遍历基础快照里的目录条目（不含 root 自身），带 EntryRef 字段。
    pub fn for_each_dir_entry<F: FnMut(EntryRef<'_>) -> bool>(&self, mut visit: F) {
        let dir_paths = self.build_dir_paths();
        for dir_id in 1..self.dir_count {
            let parent = self.dir_parent(dir_id) as usize;
            let parent_path = dir_paths.get(parent).map(Vec::as_slice).unwrap_or(b"");
            if !visit(EntryRef {
                name: self.dir_name(dir_id),
                parent_path,
                is_dir: true,
                size: 0,
                mtime_ns: 0,
            }) {
                return;
            }
        }
    }

    /// 只遍历基础快照里的目录（不含 root 自身）。
    pub fn for_each_directory<F: FnMut(&[u8], &[u8]) -> bool>(&self, mut visit: F) {
        let dir_paths = self.build_dir_paths();
        for dir_id in 1..self.dir_count {
            let parent = self.dir_parent(dir_id) as usize;
            let parent_path = dir_paths.get(parent).map(Vec::as_slice).unwrap_or(b"");
            if !visit(parent_path, self.dir_name(dir_id)) {
                return;
            }
        }
    }

    /// 对给定的一组“相对 root 的目录路径”（根目录为空字节串，子目录以 `/` 开头），
    /// 返回这些目录在基础快照里直接包含的文件名。用于目录对账时计算差集。
    pub fn children_for_directories(
        &self,
        wanted_relative_dirs: &HashSet<Vec<u8>>,
    ) -> HashMap<Vec<u8>, Vec<Vec<u8>>> {
        let mut result: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
        if wanted_relative_dirs.is_empty() {
            return result;
        }
        let dir_paths = self.build_dir_paths();
        let mut wanted_ids: HashSet<usize> = HashSet::new();
        for (dir_id, path) in dir_paths.iter().enumerate() {
            if wanted_relative_dirs.contains(path.as_slice()) {
                result.insert(path.clone(), Vec::new());
                wanted_ids.insert(dir_id);
            }
        }
        if result.is_empty() {
            return result;
        }
        for segment in 0..self.segments.len() {
            let count = self.segments[segment].file_count;
            for local in 0..count {
                let dir_id = self.file_dir(segment, local) as usize;
                if wanted_ids.contains(&dir_id) {
                    if let Some(names) = result.get_mut(&dir_paths[dir_id]) {
                        names.push(self.file_name(segment, local).to_vec());
                    }
                }
            }
        }
        result
    }

    pub fn hit_path_bytes(&self, hit: Hit) -> Vec<u8> {
        let segment = hit.segment as usize;
        let id = hit.id as usize;
        let mut parts: Vec<&[u8]> = vec![self.file_name(segment, id)];
        let mut dir = self.file_dir(segment, id) as usize;
        let mut guard = 0usize;
        while dir != 0 && dir < self.dir_count && guard <= self.dir_count {
            parts.push(self.dir_name(dir));
            dir = self.dir_parent(dir) as usize;
            guard += 1;
        }
        parts.reverse();
        let mut out = Vec::new();
        for part in parts {
            out.push(b'/');
            out.extend_from_slice(part);
        }
        out
    }

    pub fn hit_path_lossy(&self, hit: Hit) -> String {
        let bytes = self.hit_path_bytes(hit);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

pub(crate) fn contains_folded(haystack: &[u8], folded_needle: &[u8]) -> bool {
    if folded_needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() {
        // 纯 ASCII 文件名走无分配快路径，短查询扫描时差别明显。
        if folded_needle.len() > haystack.len() {
            return false;
        }
        let first = folded_needle[0];
        let last_start = haystack.len() - folded_needle.len();
        for start in 0..=last_start {
            if haystack[start].to_ascii_lowercase() != first {
                continue;
            }
            let mut matched = true;
            for offset in 1..folded_needle.len() {
                if haystack[start + offset].to_ascii_lowercase() != folded_needle[offset] {
                    matched = false;
                    break;
                }
            }
            if matched {
                return true;
            }
        }
        return false;
    }
    let folded = fold_bytes(haystack);
    if folded_needle.len() > folded.len() {
        return false;
    }
    folded
        .windows(folded_needle.len())
        .any(|window| window == folded_needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_round_trip() {
        let values = [0u32, 1, 127, 128, 300, 16384, 1_000_000, u32::MAX];
        let mut bytes = Vec::new();
        let mut previous = 0u32;
        for value in values.iter() {
            encode_varint(*value - previous, &mut bytes);
            previous = *value;
        }
        let mut decoded = Vec::new();
        decode_postings(&bytes, &mut decoded).unwrap();
        assert_eq!(decoded, values.to_vec());
    }

    #[test]
    fn folded_contains() {
        assert!(contains_folded(b"Alpha_Report.txt", b"report"));
        assert!(contains_folded(b"Alpha_Report.txt", b"alpha"));
        assert!(!contains_folded(b"Alpha_Report.txt", b"beta"));
        assert!(!contains_folded(b"abc", b"abcd"));
        assert!(contains_folded("项目报告.docx".as_bytes(), "报告".as_bytes()));
        assert_eq!(fold_bytes("ÄPFEL_Report.TXT".as_bytes()), "äpfel_report.txt".as_bytes());
        assert!(contains_folded("ÄPFEL_Report.TXT".as_bytes(), "äpfel".as_bytes()));
        assert!(contains_folded("Straße.txt".as_bytes(), "straße".as_bytes()));
        // NFKC：全角字母与半角等价、NFC/NFD 等价
        assert_eq!(fold_bytes("ＡＢＣ１２３.txt".as_bytes()), "abc123.txt".as_bytes());
        assert_eq!(fold_bytes("cafe\u{0301}.txt".as_bytes()), "café.txt".as_bytes());
        assert!(contains_folded("cafe\u{0301}.txt".as_bytes(), "café".as_bytes()));
    }

    #[test]
    fn build_and_query_multi_segment() {
        let base = std::env::temp_dir().join(format!("kylin_phase0_v2_test_{}", std::process::id()));
        let root = base.join("corpus");
        let nested = root.join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("Alpha_Report.txt"), b"x").unwrap();
        fs::write(nested.join("beta_report.PDF"), b"xx").unwrap();
        fs::write(nested.join("项目报告.docx"), b"").unwrap();
        fs::write(root.join("a.txt"), b"").unwrap();
        let output = base.join("test.kidx");
        let summary = build_index(&root, &output, 2).unwrap();
        assert_eq!(summary.file_count, 4);
        assert_eq!(summary.segment_count, 2);
        assert_eq!(summary.dir_count, 2);

        let index = Index::open_with(&output, false).unwrap();
        assert_eq!(index.segment_count(), 2);

        let prefix = index.query("alpha", QueryMode::Prefix, 10, 1).unwrap();
        assert_eq!(prefix.hits.len(), 1);
        assert_eq!(prefix.method, "prefix");

        let chinese = index.query("报告", QueryMode::Auto, 10, 1).unwrap();
        assert_eq!(chinese.hits.len(), 1);
        assert_eq!(chinese.method, "trigram");

        let ascii = index.query("report", QueryMode::Auto, 10, 1).unwrap();
        assert_eq!(ascii.hits.len(), 2);
        assert_eq!(ascii.method, "trigram");

        let short = index.query("a", QueryMode::Auto, 10, 1).unwrap();
        assert_eq!(short.method, "scan");
        assert_eq!(short.hits.len(), 3);

        let parallel = index.query("a", QueryMode::Auto, 10, 4).unwrap();
        assert_eq!(parallel.method, "scan-par");
        assert_eq!(parallel.hits.len(), 3);

        let parallel_limited = index.query("a", QueryMode::Auto, 2, 4).unwrap();
        assert_eq!(parallel_limited.hits.len(), 2);
        assert_eq!(parallel_limited.hits, short.hits[..2].to_vec());

        let scanned = index.query("report", QueryMode::Scan, 10, 1).unwrap();
        assert_eq!(scanned.hits.len(), 2);
        assert_eq!(scanned.method, "scan");

        let path = index.hit_path_lossy(chinese.hits[0]);
        assert!(path.ends_with("/sub/项目报告.docx"));

        fs::remove_dir_all(&base).unwrap();
    }
}
