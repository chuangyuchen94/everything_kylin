use crate::content::{ContentIndex, ContentService};
use crate::dirstate::{build_dir_state, load_dir_state, times_from_metadata, DirTimes};
use crate::efu::{EfuEntry, ATTR_ARCHIVE, ATTR_DIRECTORY};
use crate::index::{
    build_index_excluding, contains_folded, fold_bytes, Index, QueryMode,
};
use crate::query;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileMeta {
    pub size: u64,
    pub mtime_ns: i64,
}

#[derive(Clone, Debug)]
pub struct QueryHit {
    pub path: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
    pub from_delta: bool,
    pub from_list: bool,
    pub is_dir: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
}

#[derive(Clone)]
struct DeltaEntry {
    meta: Option<FileMeta>,
    seq: u64,
    kind: EntryKind,
}

#[derive(Clone)]
struct PrefixDelete {
    prefix: Vec<u8>,
    seq: u64,
}

/// 覆盖在基础快照之上的增量层。
///
/// 键是绝对路径的原始字节。这样做的好处是 base 索引不需要支持原地修改：
/// 新文件/改名/删除只写入覆盖层，查询时覆盖层优先于 base。
pub struct Overlay {
    entries: HashMap<Vec<u8>, DeltaEntry>,
    prefix_deletes: Vec<PrefixDelete>,
    seq: u64,
}

impl Overlay {
    pub fn new() -> Overlay {
        Overlay {
            entries: HashMap::new(),
            prefix_deletes: Vec::new(),
            seq: 0,
        }
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn len(&self) -> usize {
        self.entries.len() + self.prefix_deletes.len()
    }

    pub fn live_entries(&self) -> usize {
        self.entries.values().filter(|entry| entry.meta.is_some()).count()
    }

    pub fn prefix_deletes(&self) -> usize {
        self.prefix_deletes.len()
    }

    pub fn upsert(&mut self, path: Vec<u8>, meta: FileMeta) {
        self.seq = self.seq.saturating_add(1);
        self.entries.insert(
            path,
            DeltaEntry {
                meta: Some(meta),
                seq: self.seq,
                kind: EntryKind::File,
            },
        );
    }

    pub fn upsert_dir(&mut self, path: Vec<u8>) {
        self.seq = self.seq.saturating_add(1);
        self.entries.insert(
            path,
            DeltaEntry {
                meta: Some(FileMeta {
                    size: 0,
                    mtime_ns: 0,
                }),
                seq: self.seq,
                kind: EntryKind::Dir,
            },
        );
    }

    pub fn delete(&mut self, path: Vec<u8>) {
        self.seq = self.seq.saturating_add(1);
        self.entries.insert(
            path,
            DeltaEntry {
                meta: None,
                seq: self.seq,
                kind: EntryKind::File,
            },
        );
    }

    /// 删除一个目录前缀下的所有覆盖层文件；base 里该前缀下的结果由 prefix_deletes 屏蔽。
    pub fn delete_prefix(&mut self, directory: &[u8]) {
        self.seq = self.seq.saturating_add(1);
        let mut prefix = directory.to_vec();
        if !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        self.entries
            .retain(|path, _| path.as_slice() != directory && !path.starts_with(&prefix));
        // 目录本身也要有一条精确墓碑，否则 base 里的同名目录会继续出现在结果里。
        self.entries.insert(
            directory.to_vec(),
            DeltaEntry {
                meta: None,
                seq: self.seq,
                kind: EntryKind::Dir,
            },
        );
        self.prefix_deletes.push(PrefixDelete {
            prefix,
            seq: self.seq,
        });
    }

    fn shadows(&self, path: &[u8]) -> bool {
        if self.entries.contains_key(path) {
            return true;
        }
        self.prefix_deletes
            .iter()
            .any(|delete| path.starts_with(&delete.prefix))
    }

    /// 新快照已经包含 cutoff 之前的所有变化，把旧记录丢掉，只保留扫描期间的新事件。
    pub fn prune(&mut self, cutoff: u64) {
        self.entries.retain(|_, entry| entry.seq > cutoff);
        self.prefix_deletes.retain(|entry| entry.seq > cutoff);
    }

    /// 目录下直接子文件的 base 结果是否被某个目录前缀删除屏蔽。
    pub fn dir_children_shadowed(&self, dir: &[u8]) -> bool {
        let mut prefix = dir.to_vec();
        if prefix != b"/" && !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        self.prefix_deletes
            .iter()
            .any(|delete| prefix.starts_with(&delete.prefix))
    }

    /// 覆盖层里以 dir 为直接父目录的所有名字（包含已删除记录），用于对账时
    /// 计算“覆盖层知道的旧文件”和当前目录项的差集。
    pub fn child_names_of(&self, dir: &[u8]) -> Vec<Vec<u8>> {
        let mut names = Vec::new();
        for path in self.entries.keys() {
            if let Some((parent, name)) = split_parent_name(path) {
                if parent == dir {
                    names.push(name.to_vec());
                }
            }
        }
        names
    }

    fn matches(&self, path: &[u8], folded_query: &[u8], mode: QueryMode) -> bool {
        let entry = match self.entries.get(path) {
            Some(value) => value,
            None => return false,
        };
        if entry.meta.is_none() {
            return false;
        }
        let name = file_name_component(path);
        match mode {
            QueryMode::Prefix => fold_bytes(name).starts_with(folded_query),
            QueryMode::Auto | QueryMode::Substring | QueryMode::Scan => {
                contains_folded(name, folded_query)
            }
        }
    }
}

#[cfg(unix)]
pub fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
pub fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

pub fn bytes_to_path(bytes: &[u8]) -> PathBuf {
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

/// 拆出绝对路径的父目录和最后一段名字；根目录 "/" 的子项父目录是 "/"。
pub fn split_parent_name(path: &[u8]) -> Option<(&[u8], &[u8])> {
    if path.len() <= 1 {
        return None;
    }
    let position = path.iter().rposition(|byte| *byte == b'/')?;
    let name_start = position + 1;
    if name_start >= path.len() {
        return None;
    }
    let parent = if position == 0 { b"/".as_ref() } else { &path[..position] };
    Some((parent, &path[name_start..]))
}

fn is_excluded_path(excludes: &[Vec<u8>], path: &[u8]) -> bool {
    for excluded in excludes {
        if path == excluded.as_slice() {
            return true;
        }
        if path.starts_with(excluded) && path.get(excluded.len()) == Some(&b'/') {
            return true;
        }
    }
    false
}

fn relative_to_root(root: &[u8], absolute: &[u8]) -> Option<Vec<u8>> {
    if absolute == root {
        return Some(Vec::new());
    }
    if root == b"/" {
        if absolute.starts_with(b"/") {
            return Some(absolute.to_vec());
        }
        return None;
    }
    if absolute.len() > root.len()
        && absolute.starts_with(root)
        && absolute.get(root.len()) == Some(&b'/')
    {
        Some(absolute[root.len()..].to_vec())
    } else {
        None
    }
}

pub fn file_name_component(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|byte| *byte == b'/') {
        Some(position) if position + 1 < path.len() => &path[position + 1..],
        _ => path,
    }
}

/// 同时兼容 Linux 路径（`/`）和从 EFU 导入的 Windows 路径（`\`）的文件名部分。
pub fn display_name_component(path: &[u8]) -> &[u8] {
    let mut end = path.len();
    while end > 1 && (path[end - 1] == b'/' || path[end - 1] == b'\\') {
        end -= 1;
    }
    let trimmed = &path[..end];
    match trimmed
        .iter()
        .rposition(|byte| *byte == b'/' || *byte == b'\\')
    {
        Some(position) if position + 1 < trimmed.len() => &trimmed[position + 1..],
        _ => trimmed,
    }
}

pub fn display_parent_component(path: &[u8]) -> &[u8] {
    let mut end = path.len();
    while end > 1 && (path[end - 1] == b'/' || path[end - 1] == b'\\') {
        end -= 1;
    }
    let trimmed = &path[..end];
    match trimmed
        .iter()
        .rposition(|byte| *byte == b'/' || *byte == b'\\')
    {
        Some(position) if position + 1 < trimmed.len() => {
            if position == 0 {
                &trimmed[..1]
            } else {
                &trimmed[..position]
            }
        }
        _ => b"",
    }
}

/// 从 EFU 导入的文件列表；不依赖磁盘扫描，独立保存在内存索引中。
#[derive(Clone, Debug)]
pub struct ImportedList {
    pub name: String,
    pub entries: Vec<EfuEntry>,
    pub file_count: usize,
    pub dir_count: usize,
}

impl ImportedList {
    pub fn new(name: String, entries: Vec<EfuEntry>) -> ImportedList {
        let dir_count = entries.iter().filter(|entry| entry.is_dir).count();
        let file_count = entries.len() - dir_count;
        ImportedList {
            name,
            entries,
            file_count,
            dir_count,
        }
    }
}

pub fn join_child(parent: &[u8], name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(parent.len() + 1 + name.len());
    out.extend_from_slice(parent);
    if !out.ends_with(b"/") {
        out.push(b'/');
    }
    out.extend_from_slice(name);
    out
}

pub fn normalize_root_bytes(path: &Path) -> Vec<u8> {
    let mut bytes = path_bytes(path);
    while bytes.len() > 1 && bytes.ends_with(b"/") {
        bytes.pop();
    }
    bytes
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

/// 不跟随符号链接读取普通文件的元数据；不存在、不是普通文件或无权访问时返回 None。
pub fn stat_regular_file(path: &Path) -> Option<FileMeta> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    Some(FileMeta {
        size: metadata.len(),
        mtime_ns: metadata.modified().map(system_time_to_ns).unwrap_or(0),
    })
}

#[derive(Debug)]
pub enum Op {
    Upsert(Vec<u8>, FileMeta),
    UpsertDir(Vec<u8>),
    Delete(Vec<u8>),
    DeletePrefix(Vec<u8>),
}

#[derive(Clone)]
pub struct RootBase {
    pub root: PathBuf,
    pub root_bytes: Vec<u8>,
    pub base: Option<Arc<Index>>,
    pub base_path: Option<PathBuf>,
}

impl RootBase {
    pub fn new(root: PathBuf, base: Option<Arc<Index>>, base_path: Option<PathBuf>) -> RootBase {
        let root_bytes = normalize_root_bytes(&root);
        RootBase {
            root,
            root_bytes,
            base,
            base_path,
        }
    }
}

pub struct Engine {
    pub roots: Vec<RootBase>,
    pub overlay: Overlay,
    pub lists: Vec<ImportedList>,
}

impl Engine {
    pub fn new(roots: Vec<RootBase>) -> Engine {
        Engine {
            roots,
            overlay: Overlay::new(),
            lists: Vec::new(),
        }
    }

    pub fn add_list(&mut self, list: ImportedList) {
        self.lists.retain(|existing| existing.name != list.name);
        self.lists.push(list);
    }

    pub fn remove_list(&mut self, name: &str) -> bool {
        let before = self.lists.len();
        self.lists.retain(|existing| existing.name != name);
        self.lists.len() != before
    }

    pub fn new_single(root: PathBuf, base: Option<Arc<Index>>, base_path: Option<PathBuf>) -> Engine {
        Engine::new(vec![RootBase::new(root, base, base_path)])
    }

    pub fn apply_ops(&mut self, ops: Vec<Op>) {
        for op in ops {
            match op {
                Op::Upsert(path, meta) => {
                    // 目录删除前缀之后又新建了同名路径：覆盖层 upsert 优先于旧的 prefix_delete，
                    // 这里不需要移除 prefix_delete，因为 base 过滤和覆盖层扫描是分开进行的。
                    self.overlay.upsert(path, meta);
                }
                Op::UpsertDir(path) => self.overlay.upsert_dir(path),
                Op::Delete(path) => self.overlay.delete(path),
                Op::DeletePrefix(path) => self.overlay.delete_prefix(&path),
            }
        }
    }

    fn absolute_in_root(root: &RootBase, relative: &[u8]) -> Vec<u8> {
        if root.root_bytes == b"/" {
            return relative.to_vec();
        }
        let mut out = Vec::with_capacity(root.root_bytes.len() + relative.len());
        out.extend_from_slice(&root.root_bytes);
        out.extend_from_slice(relative);
        out
    }

    fn query_root_files(
        &self,
        root: &RootBase,
        pattern: &str,
        mode: QueryMode,
        limit: usize,
        threads: usize,
    ) -> Result<Vec<QueryHit>, String> {
        let base = match &root.base {
            Some(value) => value,
            None => return Ok(Vec::new()),
        };
        let mut hits: Vec<QueryHit> = Vec::new();
        // base 的结果可能被覆盖层的删除/更新挡住，取回来的候选不够 limit 就扩大 fetch 上限重试。
        let cap = base.file_count().max(limit);
        let mut fetch = limit
            .saturating_add(self.overlay.len())
            .saturating_add(1)
            .min(cap)
            .max(limit.min(cap));
        loop {
            let result = base.query(pattern, mode, fetch, threads)?;
            let returned = result.hits.len();
            hits.clear();
            for hit in result.hits {
                let relative = base.hit_path_bytes(hit);
                let absolute = Self::absolute_in_root(root, &relative);
                if self.overlay.shadows(&absolute) {
                    continue;
                }
                hits.push(QueryHit {
                    path: absolute,
                    size: base.file_size(hit.segment as usize, hit.id as usize),
                    mtime_ns: base.file_mtime_ns(hit.segment as usize, hit.id as usize),
                    from_delta: false,
                    from_list: false,
                    is_dir: false,
                });
            }
            if hits.len() >= limit || returned < fetch || fetch >= cap {
                break;
            }
            let next = fetch.saturating_mul(4).max(fetch.saturating_add(1)).min(cap);
            if next == fetch {
                break;
            }
            fetch = next;
        }
        Ok(hits)
    }

    /// 旧的文件名快速查询，返回所有根里的文件结果。
    pub fn query(
        &self,
        pattern: &str,
        mode: QueryMode,
        limit: usize,
        threads: usize,
    ) -> Result<Vec<QueryHit>, String> {
        if pattern.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let folded = fold_bytes(pattern.as_bytes());
        let mut hits: Vec<QueryHit> = Vec::new();
        for root in &self.roots {
            hits.extend(self.query_root_files(root, pattern, mode, limit, threads)?);
        }
        for (path, entry) in &self.overlay.entries {
            if let Some(meta) = entry.meta {
                if entry.kind != EntryKind::File {
                    continue;
                }
                if self.overlay.matches(path, &folded, mode) {
                    hits.push(QueryHit {
                        path: path.clone(),
                        size: meta.size,
                        mtime_ns: meta.mtime_ns,
                        from_delta: true,
                        from_list: false,
                        is_dir: false,
                    });
                }
            }
        }
        for list in &self.lists {
            for entry in &list.entries {
                if entry.is_dir {
                    continue;
                }
                let name = display_name_component(&entry.path);
                let matched = match mode {
                    QueryMode::Prefix => fold_bytes(name).starts_with(&folded),
                    QueryMode::Auto | QueryMode::Substring | QueryMode::Scan => {
                        contains_folded(name, &folded)
                    }
                };
                if matched {
                    hits.push(QueryHit {
                        path: entry.path.clone(),
                        size: entry.size,
                        mtime_ns: entry.mtime_ns,
                        from_delta: false,
                        from_list: true,
                        is_dir: false,
                    });
                }
            }
        }
        hits.sort_unstable_by(|left, right| left.path.cmp(&right.path));
        hits.truncate(limit);
        Ok(hits)
    }

    /// 导出当前索引视图（基础快照 + 覆盖层 + 导入的 EFU 列表），用于 EFU 导出。
    pub fn export_efu_entries(&self) -> Vec<EfuEntry> {
        let mut map: BTreeMap<Vec<u8>, EfuEntry> = BTreeMap::new();
        for root in &self.roots {
            let base = match &root.base {
                Some(value) => value,
                None => continue,
            };
            base.for_each_file(|entry| {
                let relative = join_child(entry.parent_path, entry.name);
                let absolute = Self::absolute_in_root(root, &relative);
                if !self.overlay.shadows(&absolute) {
                    map.insert(
                        absolute.clone(),
                        EfuEntry {
                            path: absolute,
                            size: entry.size,
                            mtime_ns: entry.mtime_ns,
                            created_ns: entry.mtime_ns,
                            attributes: ATTR_ARCHIVE,
                            is_dir: false,
                        },
                    );
                }
                true
            });
            base.for_each_dir_entry(|entry| {
                let relative = join_child(entry.parent_path, entry.name);
                let absolute = Self::absolute_in_root(root, &relative);
                if !self.overlay.shadows(&absolute) {
                    map.insert(
                        absolute.clone(),
                        EfuEntry {
                            path: absolute,
                            size: 0,
                            mtime_ns: 0,
                            created_ns: 0,
                            attributes: ATTR_DIRECTORY,
                            is_dir: true,
                        },
                    );
                }
                true
            });
        }
        for (path, entry) in &self.overlay.entries {
            if let Some(meta) = entry.meta {
                let is_dir = entry.kind == EntryKind::Dir;
                map.insert(
                    path.clone(),
                    EfuEntry {
                        path: path.clone(),
                        size: meta.size,
                        mtime_ns: meta.mtime_ns,
                        created_ns: meta.mtime_ns,
                        attributes: if is_dir { ATTR_DIRECTORY } else { ATTR_ARCHIVE },
                        is_dir,
                    },
                );
            }
        }
        for list in &self.lists {
            for entry in &list.entries {
                map.insert(entry.path.clone(), entry.clone());
            }
        }
        map.into_values().collect()
    }

    /// 新查询语法入口：解析布尔/通配符/过滤器表达式，结果同时包含文件和目录。
    pub fn search(
        &self,
        query_text: &str,
        limit: usize,
        threads: usize,
    ) -> Result<Vec<QueryHit>, String> {
        self.search_with_content(query_text, limit, threads, None)
    }

    /// 带内容索引的查询入口；`content:` 过滤器通过内容索引匹配候选文件。
    pub fn search_with_content(
        &self,
        query_text: &str,
        limit: usize,
        threads: usize,
        content: Option<&ContentIndex>,
    ) -> Result<Vec<QueryHit>, String> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let parsed = query::parse_query_full(query_text)?;
        let prepared = query::PreparedQuery::new(parsed)?;
        let sort = prepared.sort();
        let descending = prepared.descending();
        // 排序需要看到更多候选；不排序时只收集到 limit 就够。
        let cap = if sort.is_some() {
            limit.max(SORT_CANDIDATE_CAP)
        } else {
            limit
        };
        let content_sets: HashMap<String, HashSet<Vec<u8>>> = match content {
            Some(index) => prepared
                .content_queries()
                .iter()
                .map(|query| (query.clone(), index.search_paths(query)))
                .collect(),
            None => HashMap::new(),
        };
        let has_content = prepared.has_content();
        if content.is_some() {
            if let Some(required) = query::required_content_query(prepared.expr()) {
                if let Some(candidates) = content_sets.get(required) {
                    let file_hits = self.search_content_candidates(
                        &prepared,
                        candidates,
                        &content_sets,
                        cap,
                    );
                    return Ok(finalize_hits(file_hits, Vec::new(), limit, sort, descending));
                }
            }
        }
        let (file_hits, dir_hits) = match query::simple_literal(prepared.expr()) {
            Some(literal) if !has_content => self.search_simple_hits(literal, cap, threads),
            _ => self.search_scan_hits(&prepared, cap, &content_sets),
        };
        Ok(finalize_hits(file_hits, dir_hits, limit, sort, descending))
    }

    fn search_simple_hits(
        &self,
        literal: &str,
        limit: usize,
        threads: usize,
    ) -> (Vec<QueryHit>, Vec<QueryHit>) {
        let folded = fold_bytes(literal.as_bytes());
        let mut file_hits: Vec<QueryHit> = Vec::new();
        let mut dir_hits: Vec<QueryHit> = Vec::new();

        for root in &self.roots {
            file_hits.extend(
                self.query_root_files(root, literal, QueryMode::Auto, limit, threads)
                    .unwrap_or_default(),
            );
            if let Some(base) = &root.base {
                let start = dir_hits.len();
                base.for_each_directory(|parent, name| {
                    if dir_hits.len() - start >= limit {
                        return false;
                    }
                    if !contains_folded(name, &folded) {
                        return true;
                    }
                    let relative = join_child(parent, name);
                    let absolute = Self::absolute_in_root(root, &relative);
                    if self.overlay.shadows(&absolute) {
                        return true;
                    }
                    dir_hits.push(QueryHit {
                        path: absolute,
                        size: 0,
                        mtime_ns: 0,
                        from_delta: false,
                        from_list: false,
                        is_dir: true,
                    });
                    true
                });
            }
        }

        let mut overlay_files = 0usize;
        let mut overlay_dirs = 0usize;
        for (path, entry) in &self.overlay.entries {
            let meta = match entry.meta {
                Some(value) => value,
                None => continue,
            };
            if entry.kind == EntryKind::File {
                if overlay_files < limit && self.overlay.matches(path, &folded, QueryMode::Auto) {
                    file_hits.push(QueryHit {
                        path: path.clone(),
                        size: meta.size,
                        mtime_ns: meta.mtime_ns,
                        from_delta: true,
                        from_list: false,
                        is_dir: false,
                    });
                    overlay_files += 1;
                }
            } else if overlay_dirs < limit
                && self.overlay.matches(path, &folded, QueryMode::Auto)
            {
                dir_hits.push(QueryHit {
                    path: path.clone(),
                    size: 0,
                    mtime_ns: 0,
                    from_delta: true,
                    from_list: false,
                    is_dir: true,
                });
                overlay_dirs += 1;
            }
        }

        let mut list_files = 0usize;
        let mut list_dirs = 0usize;
        for list in &self.lists {
            for entry in &list.entries {
                let name = display_name_component(&entry.path);
                if !contains_folded(name, &folded) {
                    continue;
                }
                if entry.is_dir {
                    if list_dirs >= limit {
                        continue;
                    }
                    list_dirs += 1;
                    dir_hits.push(QueryHit {
                        path: entry.path.clone(),
                        size: entry.size,
                        mtime_ns: entry.mtime_ns,
                        from_delta: false,
                        from_list: true,
                        is_dir: true,
                    });
                } else {
                    if list_files >= limit {
                        continue;
                    }
                    list_files += 1;
                    file_hits.push(QueryHit {
                        path: entry.path.clone(),
                        size: entry.size,
                        mtime_ns: entry.mtime_ns,
                        from_delta: false,
                        from_list: true,
                        is_dir: false,
                    });
                }
            }
        }

        (file_hits, dir_hits)
    }

    fn search_content_candidates(
        &self,
        prepared: &query::PreparedQuery,
        candidates: &HashSet<Vec<u8>>,
        content_sets: &HashMap<String, HashSet<Vec<u8>>>,
        limit: usize,
    ) -> Vec<QueryHit> {
        let mut hits = Vec::new();
        if limit == 0 {
            return hits;
        }
        for path in candidates {
            if hits.len() >= limit {
                break;
            }
            if self.overlay.shadows(path) {
                continue;
            }
            let mut relative_opt: Option<Vec<u8>> = None;
            for root in &self.roots {
                if let Some(relative) = relative_to_root(&root.root_bytes, path) {
                    if !relative.is_empty() {
                        relative_opt = Some(relative);
                        break;
                    }
                }
            }
            let relative = match relative_opt {
                Some(value) => value,
                None => continue,
            };
            let meta = match stat_regular_file(&bytes_to_path(path)) {
                Some(value) => value,
                None => continue,
            };
            let name = file_name_component(path);
            let parent: &[u8] = match relative.iter().rposition(|byte| *byte == b'/') {
                Some(0) => b"",
                Some(position) => &relative[..position],
                None => b"",
            };
            let matcher = |query_text: &str| {
                content_sets
                    .get(query_text)
                    .map(|set| set.contains(path))
                    .unwrap_or(false)
            };
            if prepared.evaluate_with_content(
                name,
                parent,
                false,
                meta.size,
                meta.mtime_ns,
                &matcher,
            ) {
                hits.push(QueryHit {
                    path: path.clone(),
                    size: meta.size,
                    mtime_ns: meta.mtime_ns,
                    from_delta: self.overlay.entries.contains_key(path),
                    from_list: false,
                    is_dir: false,
                });
            }
        }
        hits
    }

    fn search_scan_hits(
        &self,
        prepared: &query::PreparedQuery,
        limit: usize,
        content_sets: &HashMap<String, HashSet<Vec<u8>>>,
    ) -> (Vec<QueryHit>, Vec<QueryHit>) {
        let expr = prepared.expr();
        let (want_files, want_dirs) = query::possible_kinds(expr);
        let has_content = !content_sets.is_empty();
        let mut file_hits: Vec<QueryHit> = Vec::new();
        let mut dir_hits: Vec<QueryHit> = Vec::new();

        for root in &self.roots {
            let base = match &root.base {
                Some(value) => value,
                None => continue,
            };
            if want_files {
                let start = file_hits.len();
                base.for_each_file(|entry| {
                    if file_hits.len() - start >= limit {
                        return false;
                    }
                    if has_content {
                        let relative = join_child(entry.parent_path, entry.name);
                        let absolute = Self::absolute_in_root(root, &relative);
                        let matcher = |query: &str| {
                            content_sets
                                .get(query)
                                .map(|set| set.contains(&absolute))
                                .unwrap_or(false)
                        };
                        if prepared.evaluate_with_content(
                            entry.name,
                            entry.parent_path,
                            false,
                            entry.size,
                            entry.mtime_ns,
                            &matcher,
                        ) && !self.overlay.shadows(&absolute)
                        {
                            file_hits.push(QueryHit {
                                path: absolute,
                                size: entry.size,
                                mtime_ns: entry.mtime_ns,
                                from_delta: false,
                                from_list: false,
                                is_dir: false,
                            });
                        }
                    } else if prepared.evaluate(
                        entry.name,
                        entry.parent_path,
                        false,
                        entry.size,
                        entry.mtime_ns,
                    ) {
                        let relative = join_child(entry.parent_path, entry.name);
                        let absolute = Self::absolute_in_root(root, &relative);
                        if !self.overlay.shadows(&absolute) {
                            file_hits.push(QueryHit {
                                path: absolute,
                                size: entry.size,
                                mtime_ns: entry.mtime_ns,
                                from_delta: false,
                                from_list: false,
                                is_dir: false,
                            });
                        }
                    }
                    true
                });
            }
            if want_dirs {
                let start = dir_hits.len();
                base.for_each_dir_entry(|entry| {
                    if dir_hits.len() - start >= limit {
                        return false;
                    }
                    if has_content {
                        let relative = join_child(entry.parent_path, entry.name);
                        let absolute = Self::absolute_in_root(root, &relative);
                        let matcher = |query: &str| {
                            content_sets
                                .get(query)
                                .map(|set| set.contains(&absolute))
                                .unwrap_or(false)
                        };
                        if prepared.evaluate_with_content(
                            entry.name,
                            entry.parent_path,
                            true,
                            0,
                            0,
                            &matcher,
                        ) && !self.overlay.shadows(&absolute)
                        {
                            dir_hits.push(QueryHit {
                                path: absolute,
                                size: 0,
                                mtime_ns: 0,
                                from_delta: false,
                                from_list: false,
                                is_dir: true,
                            });
                        }
                    } else if prepared.evaluate(entry.name, entry.parent_path, true, 0, 0) {
                        let relative = join_child(entry.parent_path, entry.name);
                        let absolute = Self::absolute_in_root(root, &relative);
                        if !self.overlay.shadows(&absolute) {
                            dir_hits.push(QueryHit {
                                path: absolute,
                                size: 0,
                                mtime_ns: 0,
                                from_delta: false,
                                from_list: false,
                                is_dir: true,
                            });
                        }
                    }
                    true
                });
            }
        }

        let mut overlay_files = 0usize;
        let mut overlay_dirs = 0usize;
        for (path, entry) in &self.overlay.entries {
            let meta = match entry.meta {
                Some(value) => value,
                None => continue,
            };
            let is_dir = entry.kind == EntryKind::Dir;
            if is_dir {
                if !want_dirs || overlay_dirs >= limit {
                    continue;
                }
            } else if !want_files || overlay_files >= limit {
                continue;
            }
            if let Some((parent, name)) = split_parent_name(path) {
                let matched = if has_content {
                    let matcher = |query: &str| {
                        content_sets
                            .get(query)
                            .map(|set| set.contains(path))
                            .unwrap_or(false)
                    };
                    prepared.evaluate_with_content(name, parent, is_dir, meta.size, meta.mtime_ns, &matcher)
                } else {
                    prepared.evaluate(name, parent, is_dir, meta.size, meta.mtime_ns)
                };
                if matched {
                    let hit = QueryHit {
                        path: path.clone(),
                        size: meta.size,
                        mtime_ns: meta.mtime_ns,
                        from_delta: true,
                        from_list: false,
                        is_dir,
                    };
                    if is_dir {
                        dir_hits.push(hit);
                        overlay_dirs += 1;
                    } else {
                        file_hits.push(hit);
                        overlay_files += 1;
                    }
                }
            }
        }

        let mut list_files = 0usize;
        let mut list_dirs = 0usize;
        for list in &self.lists {
            for entry in &list.entries {
                if entry.is_dir {
                    if !want_dirs || list_dirs >= limit {
                        continue;
                    }
                } else if !want_files || list_files >= limit {
                    continue;
                }
                let name = display_name_component(&entry.path);
                let parent = display_parent_component(&entry.path);
                let matched = if has_content {
                    let matcher = |query: &str| {
                        content_sets
                            .get(query)
                            .map(|set| set.contains(&entry.path))
                            .unwrap_or(false)
                    };
                    prepared.evaluate_with_content(
                        name,
                        parent,
                        entry.is_dir,
                        entry.size,
                        entry.mtime_ns,
                        &matcher,
                    )
                } else {
                    prepared.evaluate(name, parent, entry.is_dir, entry.size, entry.mtime_ns)
                };
                if matched {
                    let hit = QueryHit {
                        path: entry.path.clone(),
                        size: entry.size,
                        mtime_ns: entry.mtime_ns,
                        from_delta: false,
                        from_list: true,
                        is_dir: entry.is_dir,
                    };
                    if entry.is_dir {
                        dir_hits.push(hit);
                        list_dirs += 1;
                    } else {
                        file_hits.push(hit);
                        list_files += 1;
                    }
                }
            }
        }

        (file_hits, dir_hits)
    }

    /// 对目录时间表做一轮对账，返回需要应用的覆盖层操作。
    pub fn plan_reconcile(
        &self,
        dirs: &mut HashMap<Vec<u8>, DirTimes>,
        excludes: &[Vec<u8>],
    ) -> ReconcilePlan {
        reconcile_plan_for(&self.roots, &self.overlay, dirs, excludes)
    }
}

const SORT_CANDIDATE_CAP: usize = 50_000;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum SortValue {
    Bytes(Vec<u8>),
    Number(u64),
    Time(i64),
    Kind(u8),
}

fn hit_sort_value(hit: &QueryHit, key: query::SortKey) -> SortValue {
    match key {
        query::SortKey::Name => {
            SortValue::Bytes(fold_bytes(display_name_component(&hit.path)))
        }
        query::SortKey::Path => SortValue::Bytes(hit.path.clone()),
        query::SortKey::Size => SortValue::Number(hit.size),
        query::SortKey::Modified => SortValue::Time(hit.mtime_ns),
        query::SortKey::Type => SortValue::Kind(if hit.is_dir { 1 } else { 0 }),
    }
}

fn finalize_hits(
    file_hits: Vec<QueryHit>,
    dir_hits: Vec<QueryHit>,
    limit: usize,
    sort: Option<query::SortKey>,
    descending: bool,
) -> Vec<QueryHit> {
    let key = match sort {
        Some(value) => value,
        None => return merge_hits(file_hits, dir_hits, limit),
    };
    let mut all = file_hits;
    all.extend(dir_hits);
    let mut keyed: Vec<(SortValue, QueryHit)> = all
        .into_iter()
        .map(|hit| (hit_sort_value(&hit, key), hit))
        .collect();
    keyed.sort_by(|(left_key, left_hit), (right_key, right_hit)| {
        let order = left_key
            .cmp(right_key)
            .then_with(|| left_hit.path.cmp(&right_hit.path));
        if descending {
            order.reverse()
        } else {
            order
        }
    });
    keyed.into_iter().take(limit).map(|(_, hit)| hit).collect()
}

/// 文件和目录分别按路径排序，再交替合并，避免目录（枚举时排在前面）
/// 把结果上限占满，导致文件一个都看不到。
fn merge_hits(mut file_hits: Vec<QueryHit>, mut dir_hits: Vec<QueryHit>, limit: usize) -> Vec<QueryHit> {
    file_hits.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    dir_hits.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    file_hits.truncate(limit);
    dir_hits.truncate(limit);
    let mut out = Vec::with_capacity(limit.min(file_hits.len() + dir_hits.len()));
    let (mut fi, mut di) = (0usize, 0usize);
    while out.len() < limit && (fi < file_hits.len() || di < dir_hits.len()) {
        if fi < file_hits.len() {
            out.push(file_hits[fi].clone());
            fi += 1;
            if out.len() >= limit {
                break;
            }
        }
        if di < dir_hits.len() {
            out.push(dir_hits[di].clone());
            di += 1;
        }
    }
    out
}

pub struct ReconcilePlan {
    pub ops: Vec<Op>,
    pub new_dirs: Vec<Vec<u8>>,
    pub removed_dirs: Vec<Vec<u8>>,
    pub checked_dirs: usize,
    pub dirty_dirs: usize,
    pub missing_dirs: usize,
}

fn scan_new_tree(
    directory: &[u8],
    dirs: &mut HashMap<Vec<u8>, DirTimes>,
    ops: &mut Vec<Op>,
    new_dirs: &mut Vec<Vec<u8>>,
    excludes: &[Vec<u8>],
) {
    if is_excluded_path(excludes, directory) {
        return;
    }
    let path = bytes_to_path(directory);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(value) if value.file_type().is_dir() => value,
        _ => return,
    };
    if !dirs.contains_key(directory) {
        dirs.insert(directory.to_vec(), times_from_metadata(&metadata));
        new_dirs.push(directory.to_vec());
        ops.push(Op::UpsertDir(directory.to_vec()));
    } else {
        return;
    }
    let entries = match fs::read_dir(&path) {
        Ok(value) => value,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let file_type = match entry.file_type() {
            Ok(value) => value,
            Err(_) => continue,
        };
        let name = path_bytes(Path::new(entry.file_name().as_os_str()));
        let child = join_child(directory, &name);
        if is_excluded_path(excludes, &child) {
            continue;
        }
        if file_type.is_dir() {
            if !dirs.contains_key(&child) {
                scan_new_tree(&child, dirs, ops, new_dirs, excludes);
            }
        } else if file_type.is_file() {
            if let Some(meta) = stat_regular_file(&entry.path()) {
                ops.push(Op::Upsert(child, meta));
            }
        }
    }
}

fn root_relative_for(roots: &[RootBase], absolute: &[u8]) -> Option<(usize, Vec<u8>)> {
    for (index, root) in roots.iter().enumerate() {
        if let Some(relative) = relative_to_root(&root.root_bytes, absolute) {
            return Some((index, relative));
        }
    }
    None
}

/// 多根目录版本的目录 mtime 对账核心。
fn reconcile_plan_for(
    roots: &[RootBase],
    overlay: &Overlay,
    dirs: &mut HashMap<Vec<u8>, DirTimes>,
    excludes: &[Vec<u8>],
) -> ReconcilePlan {
    let mut plan = ReconcilePlan {
        ops: Vec::new(),
        new_dirs: Vec::new(),
        removed_dirs: Vec::new(),
        checked_dirs: 0,
        dirty_dirs: 0,
        missing_dirs: 0,
    };

    let known_dirs: Vec<Vec<u8>> = dirs.keys().cloned().collect();
    let mut dirty: Vec<(Vec<u8>, DirTimes)> = Vec::new();
    let mut missing: Vec<Vec<u8>> = Vec::new();

    for directory in &known_dirs {
        plan.checked_dirs += 1;
        let path = bytes_to_path(directory);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_dir() => {
                let times = times_from_metadata(&metadata);
                if dirs.get(directory) != Some(&times) {
                    dirty.push((directory.clone(), times));
                }
            }
            Ok(metadata) if metadata.file_type().is_file() => {
                missing.push(directory.clone());
                if let Some(meta) = stat_regular_file(&path) {
                    let _ = metadata;
                    plan.ops.push(Op::Upsert(directory.clone(), meta));
                }
            }
            _ => missing.push(directory.clone()),
        }
    }

    for directory in &missing {
        if dirs.remove(directory).is_some() {
            plan.missing_dirs += 1;
            plan.removed_dirs.push(directory.clone());
            plan.ops.push(Op::DeletePrefix(directory.clone()));
        }
    }

    if dirty.is_empty() {
        return plan;
    }
    plan.dirty_dirs = dirty.len();

    let mut wanted_per_root: Vec<HashSet<Vec<u8>>> = vec![HashSet::new(); roots.len()];
    for (directory, _) in &dirty {
        if let Some((root_index, relative)) = root_relative_for(roots, directory) {
            if roots[root_index].base.is_some() {
                wanted_per_root[root_index].insert(relative);
            }
        }
    }
    let base_children: Vec<HashMap<Vec<u8>, Vec<Vec<u8>>>> = roots
        .iter()
        .enumerate()
        .map(|(index, root)| match &root.base {
            Some(base) if !wanted_per_root[index].is_empty() => {
                base.children_for_directories(&wanted_per_root[index])
            }
            _ => HashMap::new(),
        })
        .collect();

    for (directory, new_times) in dirty {
        let path = bytes_to_path(&directory);
        let entries = match fs::read_dir(&path) {
            Ok(value) => value,
            Err(_) => {
                dirs.insert(directory, new_times);
                continue;
            }
        };
        let mut current_files: HashMap<Vec<u8>, FileMeta> = HashMap::new();
        let mut current_dirs: Vec<Vec<u8>> = Vec::new();
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(value) => value,
                Err(_) => continue,
            };
            let name = path_bytes(Path::new(entry.file_name().as_os_str()));
            let child = join_child(&directory, &name);
            if is_excluded_path(excludes, &child) {
                continue;
            }
            if file_type.is_dir() {
                current_dirs.push(name);
            } else if file_type.is_file() {
                if let Some(meta) = stat_regular_file(&entry.path()) {
                    current_files.insert(name, meta);
                }
            }
        }

        let mut known: HashSet<Vec<u8>> = HashSet::new();
        if !overlay.dir_children_shadowed(&directory) {
            if let Some((root_index, relative)) = root_relative_for(roots, &directory) {
                if let Some(names) = base_children[root_index].get(&relative) {
                    for name in names {
                        known.insert(name.clone());
                    }
                }
            }
        }
        for name in overlay.child_names_of(&directory) {
            known.insert(name);
        }

        for (name, meta) in &current_files {
            let child_path = join_child(&directory, name);
            // 基础快照里已经有、覆盖层也没动过的文件不需要重复写进增量层。
            if !known.contains(name) || overlay.entries.contains_key(&child_path) {
                plan.ops.push(Op::Upsert(child_path, *meta));
            }
        }
        let current_dir_set: HashSet<Vec<u8>> = current_dirs.iter().cloned().collect();
        for name in &current_dirs {
            let child = join_child(&directory, name);
            if !dirs.contains_key(&child) {
                plan.ops.push(Op::Delete(child.clone()));
                scan_new_tree(&child, dirs, &mut plan.ops, &mut plan.new_dirs, excludes);
            }
        }
        for name in &known {
            if current_files.contains_key(name) || current_dir_set.contains(name) {
                continue;
            }
            plan.ops.push(Op::Delete(join_child(&directory, name)));
        }
        dirs.insert(directory, new_times);
    }

    plan
}

pub struct Shared {
    pub roots: Vec<PathBuf>,
    pub data_dir: PathBuf,
    pub segment_size: usize,
    pub reindex_threshold: usize,
    pub excludes: Vec<PathBuf>,
    pub excludes_bytes: Vec<Vec<u8>>,
    pub engine: RwLock<Engine>,
    pub rebuilding: AtomicBool,
    pub paused: AtomicBool,
    pub refresh_requested: AtomicBool,
    pub refresh_done: AtomicU64,
    pub generation: AtomicU64,
    pub queries: AtomicU64,
    pub reindex_count: AtomicU64,
    pub reindex_failures: AtomicU64,
    pub reconcile_count: AtomicU64,
    pub http_bind: Option<String>,
    pub http_token_required: bool,
    pub http_allow_remote: bool,
    pub content: RwLock<Option<Arc<ContentService>>>,
    pub config_path: Option<PathBuf>,
    pub socket_path: PathBuf,
    pub started: Instant,
}

impl Shared {
    pub fn content_service(&self) -> Option<Arc<ContentService>> {
        self.content
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn replace_content(&self, service: Option<Arc<ContentService>>) {
        let mut guard = self
            .content
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = service;
    }
}

fn build_root_base(
    root: &Path,
    final_path: &Path,
    segment_size: usize,
    excludes: &[PathBuf],
) -> Result<Option<Arc<Index>>, String> {
    let temp_path = PathBuf::from(format!("{}.tmp", final_path.display()));
    let _ = fs::remove_file(&temp_path);
    match build_index_excluding(root, &temp_path, segment_size, excludes) {
        Ok(_) => {
            fs::rename(&temp_path, final_path).map_err(|error| {
                let _ = fs::remove_file(&temp_path);
                format!("重命名基础索引失败: {}", error)
            })?;
            let index = Index::open_with(final_path, true)?;
            Ok(Some(Arc::new(index)))
        }
        Err(error) if error.contains("没有找到普通文件") => {
            let _ = fs::remove_file(&temp_path);
            Ok(None)
        }
        Err(error) => {
            let _ = fs::remove_file(&temp_path);
            Err(error)
        }
    }
}

fn root_file_stem(generation: u64, index: usize, root_count: usize) -> String {
    if root_count == 1 {
        generation.to_string()
    } else {
        format!("{}-{}", generation, index)
    }
}

fn snapshot_meta_text(roots: &[PathBuf], excludes: &[PathBuf]) -> String {
    use crate::protocol::hex_encode;
    let mut text = String::from("KSSNAP 1\n");
    for root in roots {
        text.push_str("root=");
        text.push_str(&hex_encode(&normalize_root_bytes(root)));
        text.push('\n');
    }
    let mut excluded: Vec<Vec<u8>> = excludes.iter().map(|path| normalize_root_bytes(path)).collect();
    excluded.sort();
    for path in excluded {
        text.push_str("exclude=");
        text.push_str(&hex_encode(&path));
        text.push('\n');
    }
    text
}

fn snapshot_meta_matches(text: &str, roots: &[PathBuf], excludes: &[PathBuf]) -> bool {
    use crate::protocol::hex_decode;
    let mut lines = text.lines();
    if lines.next() != Some("KSSNAP 1") {
        return false;
    }
    let mut meta_roots: Vec<Vec<u8>> = Vec::new();
    let mut meta_excludes: Vec<Vec<u8>> = Vec::new();
    for line in lines {
        if let Some(rest) = line.strip_prefix("root=") {
            match hex_decode(rest) {
                Ok(value) => meta_roots.push(value),
                Err(_) => return false,
            }
        } else if let Some(rest) = line.strip_prefix("exclude=") {
            match hex_decode(rest) {
                Ok(value) => meta_excludes.push(value),
                Err(_) => return false,
            }
        }
    }
    let expected_roots: Vec<Vec<u8>> = roots.iter().map(|path| normalize_root_bytes(path)).collect();
    let mut expected_excludes: Vec<Vec<u8>> = excludes.iter().map(|path| normalize_root_bytes(path)).collect();
    expected_excludes.sort();
    meta_excludes.sort();
    meta_roots == expected_roots && meta_excludes == expected_excludes
}

pub struct Snapshot {
    pub generation: u64,
    pub roots: Vec<RootBase>,
    pub dir_times: HashMap<Vec<u8>, DirTimes>,
    pub meta_path: PathBuf,
}

fn snapshot_file_generation(name: &str) -> Option<u64> {
    let rest = if let Some(value) = name.strip_prefix("snapshot-") {
        value
            .strip_suffix(".meta")
            .or_else(|| value.strip_suffix(".meta.tmp"))?
    } else if let Some(value) = name.strip_prefix("base-") {
        value
            .strip_suffix(".kidx")
            .or_else(|| value.strip_suffix(".kidx.tmp"))?
    } else if let Some(value) = name.strip_prefix("dirs-") {
        value
            .strip_suffix(".state")
            .or_else(|| value.strip_suffix(".state.tmp"))?
    } else if let Some(value) = name.strip_prefix("empty-") {
        value
            .strip_suffix(".marker")
            .or_else(|| value.strip_suffix(".marker.tmp"))?
    } else {
        return None;
    };
    rest.split('-').next()?.parse::<u64>().ok()
}

pub fn cleanup_snapshots(data_dir: &Path, keep_generation: Option<u64>) {
    if let Ok(entries) = fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(generation) = snapshot_file_generation(&name) {
                if Some(generation) != keep_generation {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
}

pub fn build_snapshot_multi(
    roots: &[PathBuf],
    excludes: &[PathBuf],
    data_dir: &Path,
    generation: u64,
    segment_size: usize,
) -> Result<Snapshot, String> {
    if roots.is_empty() {
        return Err("至少需要一个根目录".to_string());
    }
    let meta_path = data_dir.join(format!("snapshot-{}.meta", generation));
    let mut root_bases: Vec<RootBase> = Vec::new();
    let mut dir_times: HashMap<Vec<u8>, DirTimes> = HashMap::new();
    let mut created: Vec<PathBuf> = Vec::new();

    let result = (|| -> Result<(), String> {
        for (index, root) in roots.iter().enumerate() {
            let stem = root_file_stem(generation, index, roots.len());
            let dirs_path = data_dir.join(format!("dirs-{}.state", stem));
            let times = build_dir_state(root, &dirs_path, excludes)?;
            created.push(dirs_path);
            dir_times.extend(times);

            let base_path = data_dir.join(format!("base-{}.kidx", stem));
            let base = build_root_base(root, &base_path, segment_size, excludes)?;
            let base_path_opt = if base.is_some() {
                created.push(base_path.clone());
                Some(base_path)
            } else {
                let marker = data_dir.join(format!("empty-{}.marker", stem));
                fs::write(&marker, b"empty\n")
                    .map_err(|error| format!("无法写入空快照标记: {}", error))?;
                created.push(marker);
                None
            };
            root_bases.push(RootBase {
                root: root.clone(),
                root_bytes: normalize_root_bytes(root),
                base,
                base_path: base_path_opt,
            });
        }
        let meta_text = snapshot_meta_text(roots, excludes);
        let meta_temp = data_dir.join(format!("snapshot-{}.meta.tmp", generation));
        fs::write(&meta_temp, meta_text)
            .map_err(|error| format!("无法写入快照元数据: {}", error))?;
        fs::rename(&meta_temp, &meta_path)
            .map_err(|error| format!("无法替换快照元数据: {}", error))?;
        Ok(())
    })();

    if let Err(error) = result {
        for path in created {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_file(&meta_path);
        return Err(error);
    }

    Ok(Snapshot {
        generation,
        roots: root_bases,
        dir_times,
        meta_path,
    })
}

pub fn build_snapshot(
    root: &Path,
    data_dir: &Path,
    generation: u64,
    segment_size: usize,
    excludes: &[PathBuf],
) -> Result<Snapshot, String> {
    build_snapshot_multi(
        &[root.to_path_buf()],
        excludes,
        data_dir,
        generation,
        segment_size,
    )
}

pub fn load_latest_snapshot_multi(
    roots: &[PathBuf],
    excludes: &[PathBuf],
    data_dir: &Path,
) -> Option<Snapshot> {
    let mut candidates: Vec<(u64, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(rest) = name.strip_prefix("snapshot-").and_then(|value| value.strip_suffix(".meta")) {
                if let Ok(generation) = rest.parse::<u64>() {
                    candidates.push((generation, entry.path()));
                }
            }
        }
    }
    candidates.sort_by(|left, right| right.0.cmp(&left.0));
    for (generation, meta_path) in candidates {
        let meta_text = match fs::read_to_string(&meta_path) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if !snapshot_meta_matches(&meta_text, roots, excludes) {
            continue;
        }
        let mut root_bases: Vec<RootBase> = Vec::new();
        let mut dir_times: HashMap<Vec<u8>, DirTimes> = HashMap::new();
        let mut valid = true;
        for (index, root) in roots.iter().enumerate() {
            let stem = root_file_stem(generation, index, roots.len());
            let dirs_path = data_dir.join(format!("dirs-{}.state", stem));
            let times = match load_dir_state(&dirs_path) {
                Ok(value) => value,
                Err(_) => {
                    valid = false;
                    break;
                }
            };
            dir_times.extend(times);
            let base_path = data_dir.join(format!("base-{}.kidx", stem));
            let marker = data_dir.join(format!("empty-{}.marker", stem));
            let (base, base_path_opt) = if base_path.exists() {
                match Index::open_with(&base_path, true) {
                    Ok(index) => (Some(Arc::new(index)), Some(base_path)),
                    Err(_) => {
                        valid = false;
                        break;
                    }
                }
            } else if marker.exists() {
                (None, None)
            } else {
                valid = false;
                break;
            };
            root_bases.push(RootBase {
                root: root.clone(),
                root_bytes: normalize_root_bytes(root),
                base,
                base_path: base_path_opt,
            });
        }
        if !valid {
            continue;
        }
        cleanup_snapshots(data_dir, Some(generation));
        return Some(Snapshot {
            generation,
            roots: root_bases,
            dir_times,
            meta_path,
        });
    }
    cleanup_snapshots(data_dir, None);
    None
}

pub fn start_reindex(shared: &Arc<Shared>) -> bool {
    if shared
        .rebuilding
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return false;
    }
    let shared_clone = Arc::clone(shared);
    thread::spawn(move || {
        let result = rebuild(&shared_clone);
        match result {
            Ok(()) => {
                shared_clone.reindex_count.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => {
                shared_clone.reindex_failures.fetch_add(1, Ordering::Relaxed);
                eprintln!("[ksearchd] reindex failed: {}", error);
            }
        }
        shared_clone.rebuilding.store(false, Ordering::SeqCst);
    });
    true
}

fn rebuild(shared: &Arc<Shared>) -> Result<(), String> {
    // cutoff 必须在扫描开始前取：seq <= cutoff 的变更都已经发生在扫描之前，
    // 新快照会读到它们的最新结果；扫描期间的新事件 seq > cutoff，必须保留。
    let cutoff = read_engine(shared).overlay.seq();
    let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let snapshot = build_snapshot_multi(
        &shared.roots,
        &shared.excludes,
        &shared.data_dir,
        generation,
        shared.segment_size,
    )?;

    let old_paths = {
        let mut engine = write_engine(shared);
        let old = engine
            .roots
            .iter()
            .filter_map(|root| root.base_path.clone())
            .collect::<Vec<PathBuf>>();
        engine.roots = snapshot.roots;
        engine.overlay.prune(cutoff);
        old
    };
    cleanup_snapshots(&shared.data_dir, Some(generation));
    for path in old_paths {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

pub fn read_engine(shared: &Shared) -> std::sync::RwLockReadGuard<'_, Engine> {
    shared.engine.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn write_engine(shared: &Shared) -> std::sync::RwLockWriteGuard<'_, Engine> {
    shared.engine.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ksearch_engine_{}_{}_{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn make_file(path: &Path, bytes: &[u8]) {
        let mut file = fs::File::create(path).unwrap();
        file.write_all(bytes).unwrap();
    }

    #[test]
    fn overlay_shadows_base_and_delta_is_searchable() {
        let temp = temp_dir("overlay");
        let root = temp.join("corpus");
        fs::create_dir_all(root.join("sub")).unwrap();
        make_file(&root.join("keep.txt"), b"a");
        make_file(&root.join("remove.txt"), b"b");
        make_file(&root.join("sub").join("old.txt"), b"c");
        let data = temp.join("data");
        fs::create_dir_all(&data).unwrap();

        let snapshot = build_snapshot(&root, &data, 1, 100000, &[]).unwrap();
        assert!(snapshot.roots[0].base.is_some());
        let mut engine = Engine::new(snapshot.roots);

        let hits = engine.query("old", QueryMode::Auto, 10, 1).unwrap();
        assert_eq!(hits.len(), 1);

        let root_remove = join_child(&normalize_root_bytes(&root), b"remove.txt");
        let root_sub = join_child(&normalize_root_bytes(&root), b"sub");
        let new_file = join_child(&root_sub, b"new_report.txt");
        engine.apply_ops(vec![
            Op::Delete(root_remove),
            Op::DeletePrefix(root_sub),
            Op::Upsert(
                new_file.clone(),
                FileMeta {
                    size: 42,
                    mtime_ns: 7,
                },
            ),
        ]);

        assert!(engine.query("remove", QueryMode::Auto, 10, 1).unwrap().is_empty());
        let old_hits = engine.query("old", QueryMode::Auto, 10, 1).unwrap();
        assert!(old_hits.is_empty(), "目录前缀删除应屏蔽 base 中的旧文件");
        let new_hits = engine.query("report", QueryMode::Auto, 10, 1).unwrap();
        assert_eq!(new_hits.len(), 1);
        assert_eq!(new_hits[0].path, new_file);
        assert!(new_hits[0].from_delta);

        // cutoff 之前的记录被 prune 后，基础索引会重新提供未变更的文件
        let cutoff = engine.overlay.seq();
        engine.overlay.prune(cutoff);
        assert_eq!(engine.overlay.len(), 0);
        assert_eq!(engine.query("keep", QueryMode::Auto, 10, 1).unwrap().len(), 1);

        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn overlay_prune_keeps_newer_events() {
        let mut overlay = Overlay::new();
        overlay.upsert(b"/r/old.txt".to_vec(), FileMeta { size: 1, mtime_ns: 1 });
        let cutoff = overlay.seq();
        overlay.upsert(b"/r/new.txt".to_vec(), FileMeta { size: 2, mtime_ns: 2 });
        overlay.delete(b"/r/old2.txt".to_vec());
        overlay.delete_prefix(b"/r/gone");
        overlay.prune(cutoff);
        // 目录删除除了前缀记录，还会补一条目录自身的精确墓碑
        assert_eq!(overlay.len(), 4);
        assert_eq!(overlay.live_entries(), 1);
        assert_eq!(overlay.prefix_deletes(), 1);
    }

    #[test]
    fn reconcile_plan_catches_changes_made_without_events() {
        let temp = temp_dir("reconcile");
        let root = temp.join("corpus");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("olddir")).unwrap();
        make_file(&root.join("keep.txt"), b"k");
        make_file(&root.join("remove.txt"), b"r");
        make_file(&root.join("olddir").join("deep.txt"), b"d");
        let data = temp.join("data");
        fs::create_dir_all(&data).unwrap();
        let snapshot = build_snapshot(&root, &data, 1, 100000, &[]).unwrap();
        assert!(snapshot.roots[0].base.is_some());

        // 模拟守护进程停机期间发生的文件和目录变化，不产生任何 inotify 事件。
        std::thread::sleep(std::time::Duration::from_millis(20));
        make_file(&root.join("new.txt"), b"n");
        fs::remove_file(root.join("remove.txt")).unwrap();
        fs::create_dir_all(root.join("newdir").join("nested")).unwrap();
        make_file(&root.join("newdir").join("nested").join("newdeep.txt"), b"x");
        make_file(&root.join("sub").join("subnew.txt"), b"s");
        fs::rename(root.join("olddir"), root.join("renameddir")).unwrap();

        let mut engine = Engine::new(snapshot.roots);
        let mut dirs = snapshot.dir_times;
        let root_bytes = normalize_root_bytes(&root);
        let plan = engine.plan_reconcile(&mut dirs, &[]);
        assert!(plan.dirty_dirs >= 2);
        assert!(plan.removed_dirs.contains(&join_child(&root_bytes, b"olddir")));
        assert!(plan.new_dirs.contains(&join_child(&root_bytes, b"renameddir")));
        assert!(plan.new_dirs.contains(&join_child(&join_child(&root_bytes, b"newdir"), b"nested")));
        // 未变化的文件不应被重复写进增量层（大目录改名时避免把整目录塞进 overlay）
        let keep_path = join_child(&root_bytes, b"keep.txt");
        assert!(!plan.ops.iter().any(|op| matches!(op, Op::Upsert(path, _) if path == &keep_path)));
        engine.apply_ops(plan.ops);

        assert!(engine.query("remove", QueryMode::Auto, 10, 1).unwrap().is_empty());
        assert_eq!(engine.query("keep", QueryMode::Auto, 10, 1).unwrap().len(), 1);
        assert_eq!(engine.query("new.txt", QueryMode::Prefix, 10, 1).unwrap().len(), 1);
        assert_eq!(engine.query("subnew", QueryMode::Auto, 10, 1).unwrap().len(), 1);
        assert_eq!(engine.query("newdeep", QueryMode::Auto, 10, 1).unwrap().len(), 1);

        let deep = engine.query("deep", QueryMode::Prefix, 10, 1).unwrap();
        assert_eq!(deep.len(), 1);
        assert!(deep[0].path.ends_with(b"/renameddir/deep.txt"));
        assert!(!dirs.contains_key(&join_child(&root_bytes, b"olddir")));
        assert!(dirs.contains_key(&join_child(&root_bytes, b"newdir")));

        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn snapshot_round_trip_keeps_base_and_directory_times() {
        let temp = temp_dir("snapshot");
        let root = temp.join("corpus");
        fs::create_dir_all(root.join("sub")).unwrap();
        make_file(&root.join("a.txt"), b"a");
        make_file(&root.join("sub").join("b.txt"), b"b");
        let data = temp.join("data");
        fs::create_dir_all(&data).unwrap();

        let built = build_snapshot(&root, &data, 1, 100000, &[]).unwrap();
        assert_eq!(built.generation, 1);
        assert_eq!(built.roots[0].base.as_ref().unwrap().file_count(), 2);
        assert!(built.dir_times.contains_key(&normalize_root_bytes(&root)));
        drop(built);

        let loaded = load_latest_snapshot_multi(&[root.clone()], &[], &data)
            .expect("应该能加载刚写入的快照");
        assert_eq!(loaded.generation, 1);
        assert_eq!(loaded.roots[0].base.as_ref().unwrap().file_count(), 2);
        assert!(loaded.dir_times.contains_key(&join_child(&normalize_root_bytes(&root), b"sub")));

        // 空目录也能形成可复用的快照
        let empty_root = temp.join("empty");
        fs::create_dir_all(&empty_root).unwrap();
        let empty_data = temp.join("empty-data");
        fs::create_dir_all(&empty_data).unwrap();
        let empty_snapshot = build_snapshot(&empty_root, &empty_data, 1, 100000, &[]).unwrap();
        assert!(empty_snapshot.roots[0].base.is_none());
        let loaded_empty = load_latest_snapshot_multi(&[empty_root.clone()], &[], &empty_data)
            .expect("空目录快照应可加载");
        assert!(loaded_empty.roots[0].base.is_none());

        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn search_supports_directories_filters_and_unicode() {
        let temp = temp_dir("search");
        let root = temp.join("corpus");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("报告文件夹")).unwrap();
        make_file(&root.join("报告.pdf"), b"x");
        make_file(&root.join("sub").join("项目报告.docx"), b"x");
        make_file(&root.join("notes.txt"), b"x");
        make_file(&root.join("ÄPFEL.txt"), b"x");
        make_file(&root.join("big.pdf"), &vec![0u8; 2048]);
        make_file(&root.join("报告文件夹").join("inside.txt"), b"x");
        let data = temp.join("data");
        fs::create_dir_all(&data).unwrap();
        let snapshot = build_snapshot(&root, &data, 1, 100000, &[]).unwrap();
        let mut engine = Engine::new(snapshot.roots);

        let hits = engine.search("报告", 10, 1).unwrap();
        assert_eq!(hits.len(), 3);
        assert!(hits.iter().any(|hit| hit.is_dir && hit.path.ends_with("报告文件夹".as_bytes())));
        assert_eq!(hits.iter().filter(|hit| hit.is_dir).count(), 1);

        let dirs = engine.search("type:dir 报告", 10, 1).unwrap();
        assert_eq!(dirs.len(), 1);
        assert!(dirs[0].is_dir);

        let pdf = engine.search("ext:pdf 报告", 10, 1).unwrap();
        assert_eq!(pdf.len(), 1);
        assert!(pdf[0].path.ends_with(b"/\xe6\x8a\xa5\xe5\x91\x8a.pdf"));

        let big = engine.search("ext:pdf size:>1k", 10, 1).unwrap();
        assert_eq!(big.len(), 1);
        assert!(big[0].path.ends_with(b"big.pdf"));

        let unicode = engine.search("äpfel", 10, 1).unwrap();
        assert_eq!(unicode.len(), 1);
        assert!(unicode[0].path.ends_with(b"\xc3\x84PFEL.txt"));

        // 运行期间新增的目录和文件进入覆盖层后也应能被搜索
        let root_bytes = normalize_root_bytes(&root);
        let new_dir = join_child(&root_bytes, b"newdir");
        let inside = join_child(&new_dir, b"inside_new.txt");
        engine.apply_ops(vec![
            Op::UpsertDir(new_dir.clone()),
            Op::Upsert(inside, FileMeta { size: 3, mtime_ns: 1 }),
        ]);
        let new_dirs = engine.search("newdir type:dir", 10, 1).unwrap();
        assert_eq!(new_dirs.len(), 1);
        assert!(new_dirs[0].from_delta && new_dirs[0].is_dir);
        assert_eq!(engine.search("inside_new", 10, 1).unwrap().len(), 1);

        engine.apply_ops(vec![Op::DeletePrefix(new_dir)]);
        assert!(engine.search("newdir type:dir", 10, 1).unwrap().is_empty());
        assert!(engine.search("inside_new", 10, 1).unwrap().is_empty());

        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn complex_search_does_not_let_directories_starve_files() {
        let temp = temp_dir("mix");
        let root = temp.join("corpus");
        fs::create_dir_all(&root).unwrap();
        for i in 1..=5 {
            fs::create_dir_all(root.join(format!("项目目录{}", i))).unwrap();
        }
        make_file(&root.join("项目文件.txt"), b"x");
        let data = temp.join("data");
        fs::create_dir_all(&data).unwrap();
        let snapshot = build_snapshot(&root, &data, 1, 100000, &[]).unwrap();
        let engine = Engine::new(snapshot.roots);

        let hits = engine.search("项目 | 无关词", 2, 1).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits.iter().filter(|hit| hit.is_dir).count(), 1, "结果应同时包含文件和目录");
        assert_eq!(hits.iter().filter(|hit| !hit.is_dir).count(), 1);

        let dirs = engine.search("type:dir 项目", 10, 1).unwrap();
        assert_eq!(dirs.len(), 5);
        assert!(dirs.iter().all(|hit| hit.is_dir));
        let files = engine.search("type:file 项目", 10, 1).unwrap();
        assert_eq!(files.len(), 1);
        assert!(!files[0].is_dir);

        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn regex_and_sort_options_work() {
        let temp = temp_dir("sort");
        let root = temp.join("corpus");
        fs::create_dir_all(&root).unwrap();
        make_file(&root.join("Report2024.pdf"), &vec![0u8; 100]);
        make_file(&root.join("report2025.docx"), &vec![0u8; 300]);
        make_file(&root.join("notes.txt"), &vec![0u8; 50]);
        let data = temp.join("data");
        fs::create_dir_all(&data).unwrap();
        let snapshot = build_snapshot(&root, &data, 1, 100000, &[]).unwrap();
        let engine = Engine::new(snapshot.roots);

        let regex_hits = engine.search("regex:\"^Report[0-9]+\\\\.pdf$\" type:file", 10, 1).unwrap();
        assert_eq!(regex_hits.len(), 1);
        assert!(regex_hits[0].path.ends_with(b"Report2024.pdf"));

        let by_size = engine.search("type:file sort:size order:desc", 2, 1).unwrap();
        assert_eq!(by_size.len(), 2);
        assert!(by_size[0].path.ends_with(b"report2025.docx"));
        assert!(by_size[1].path.ends_with(b"Report2024.pdf"));

        let by_name = engine.search("type:file sort:name", 3, 1).unwrap();
        let names: Vec<String> = by_name
            .iter()
            .map(|hit| String::from_utf8_lossy(file_name_component(&hit.path)).into_owned())
            .collect();
        assert_eq!(names, vec!["notes.txt", "Report2024.pdf", "report2025.docx"]);

        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn content_filter_integration_with_content_index() {
        let temp = temp_dir("content-filter");
        let root = temp.join("corpus");
        fs::create_dir_all(&root).unwrap();
        make_file(&root.join("a.txt"), b"budget");
        make_file(&root.join("b.txt"), b"other");
        let data = temp.join("data");
        fs::create_dir_all(&data).unwrap();
        let snapshot = build_snapshot(&root, &data, 1, 100000, &[]).unwrap();
        let engine = Engine::new(snapshot.roots);
        let root_bytes = normalize_root_bytes(&root);
        let path_a = join_child(&root_bytes, b"a.txt");
        let mut content = ContentIndex::new();
        content.upsert_indexed(
            path_a.clone(),
            6,
            1,
            "txt".to_string(),
            crate::content::normalize_text("年度预算报告 annual report"),
            false,
        );

        let hits = engine
            .search_with_content("content:预算 ext:txt", 10, 1, Some(&content))
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, path_a);
        let hits = engine
            .search_with_content("content:\"annual report\"", 10, 1, Some(&content))
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(engine
            .search_with_content("content:预算", 10, 1, None)
            .unwrap()
            .is_empty());
        assert!(engine.search("content:预算", 10, 1).unwrap().is_empty());
        let combined = engine
            .search_with_content("content:预算 a.txt", 10, 1, Some(&content))
            .unwrap();
        assert_eq!(combined.len(), 1);

        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn path_helpers_handle_root() {
        assert_eq!(join_child(b"/", b"a"), b"/a");
        assert_eq!(join_child(b"/home/u", b"a"), b"/home/u/a");
        assert_eq!(file_name_component(b"/home/u/a.txt"), b"a.txt");
        assert_eq!(file_name_component(b"a.txt"), b"a.txt");
        assert_eq!(normalize_root_bytes(Path::new("/home/u/")), b"/home/u");
        assert_eq!(
            display_name_component("C:\\Users\\u\\报告.pdf".as_bytes()),
            "报告.pdf".as_bytes()
        );
        assert_eq!(
            display_parent_component("C:\\Users\\u\\报告.pdf".as_bytes()),
            "C:\\Users\\u".as_bytes()
        );
    }

    #[test]
    fn imported_efu_list_participates_in_search_and_export() {
        let temp = temp_dir("efu-list");
        let root = temp.join("corpus");
        fs::create_dir_all(&root).unwrap();
        make_file(&root.join("local_report.txt"), b"local");
        let data = temp.join("data");
        fs::create_dir_all(&data).unwrap();
        let snapshot = build_snapshot(&root, &data, 1, 100000, &[]).unwrap();
        let mut engine = Engine::new(snapshot.roots);

        let entries = vec![
            EfuEntry {
                path: "/virtual/导入报告.pdf".as_bytes().to_vec(),
                size: 999,
                mtime_ns: 1_700_000_000_000_000_000,
                created_ns: 1_690_000_000_000_000_000,
                attributes: ATTR_ARCHIVE,
                is_dir: false,
            },
            EfuEntry {
                path: "/virtual/报告目录".as_bytes().to_vec(),
                size: 0,
                mtime_ns: 0,
                created_ns: 0,
                attributes: ATTR_DIRECTORY,
                is_dir: true,
            },
        ];
        engine.add_list(ImportedList::new("efu-test".to_string(), entries));

        let hits = engine.search("type:file 导入报告", 10, 1).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "/virtual/导入报告.pdf".as_bytes());
        assert!(hits[0].from_list && !hits[0].from_delta);
        assert_eq!(hits[0].size, 999);

        let dirs = engine.search("type:dir 报告目录 ext:pdf", 10, 1).unwrap();
        assert!(dirs.is_empty(), "目录不应参与扩展名过滤");
        let dirs = engine.search("type:dir 报告目录", 10, 1).unwrap();
        assert_eq!(dirs.len(), 1);
        assert!(dirs[0].from_list && dirs[0].is_dir);

        let filtered = engine.search("ext:pdf size:>=900 导入", 10, 1).unwrap();
        assert_eq!(filtered.len(), 1);
        let regex_hits = engine.search("regex:\"^导入.*\\\\.pdf$\"", 10, 1).unwrap();
        assert_eq!(regex_hits.len(), 1);

        let legacy = engine.query("导入", QueryMode::Auto, 10, 1).unwrap();
        assert_eq!(legacy.len(), 1);
        assert!(legacy[0].from_list);

        let exported = engine.export_efu_entries();
        let imported = exported
            .iter()
            .find(|entry| entry.path == "/virtual/导入报告.pdf".as_bytes())
            .expect("导出的列表应包含导入条目");
        assert_eq!(imported.size, 999);
        assert_eq!(imported.created_ns, 1_690_000_000_000_000_000);
        assert!(exported.iter().any(|entry| entry.path.ends_with(b"local_report.txt")));

        assert!(engine.remove_list("efu-test"));
        assert!(engine.search("导入报告", 10, 1).unwrap().is_empty());

        fs::remove_dir_all(&temp).unwrap();
    }
}
