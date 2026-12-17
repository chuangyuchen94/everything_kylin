use crate::dirstate::{build_dir_state, load_dir_state, times_from_metadata, DirTimes};
use crate::index::{
    build_index_excluding, contains_folded, fold_bytes, Index, QueryMode,
};
use crate::query;
use std::collections::{HashMap, HashSet};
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

pub struct Engine {
    pub root: PathBuf,
    root_bytes: Vec<u8>,
    pub base: Option<Arc<Index>>,
    pub base_path: Option<PathBuf>,
    pub overlay: Overlay,
}

impl Engine {
    pub fn new(root: PathBuf, base: Option<Arc<Index>>, base_path: Option<PathBuf>) -> Engine {
        let root_bytes = normalize_root_bytes(&root);
        Engine {
            root,
            root_bytes,
            base,
            base_path,
            overlay: Overlay::new(),
        }
    }

    fn absolute_from_relative(&self, relative: &[u8]) -> Vec<u8> {
        if self.root_bytes == b"/" {
            return relative.to_vec();
        }
        let mut out = Vec::with_capacity(self.root_bytes.len() + relative.len());
        out.extend_from_slice(&self.root_bytes);
        out.extend_from_slice(relative);
        out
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

        if let Some(base) = &self.base {
            // base 的结果可能被覆盖层的删除/更新挡住（尤其是一个目录前缀删除可以挡住很多条），
            // 取回来的候选不够 limit 就扩大 fetch 上限重试，直到够数或 base 已经取尽。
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
                    let absolute = self.absolute_from_relative(&relative);
                    if self.overlay.shadows(&absolute) {
                        continue;
                    }
                    hits.push(QueryHit {
                        path: absolute,
                        size: base.file_size(hit.segment as usize, hit.id as usize),
                        mtime_ns: base.file_mtime_ns(hit.segment as usize, hit.id as usize),
                        from_delta: false,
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
                        is_dir: false,
                    });
                }
            }
        }

        hits.sort_unstable_by(|left, right| left.path.cmp(&right.path));
        hits.truncate(limit);
        Ok(hits)
    }

    /// 新查询语法入口：解析布尔/通配符/过滤器表达式，结果同时包含文件和目录。
    pub fn search(
        &self,
        query_text: &str,
        limit: usize,
        threads: usize,
    ) -> Result<Vec<QueryHit>, String> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let expr = query::parse_query(query_text)?;
        if let Some(literal) = query::simple_literal(&expr) {
            return Ok(self.search_simple(literal, limit, threads));
        }
        Ok(self.search_scan(&expr, limit))
    }

    fn search_simple(&self, literal: &str, limit: usize, threads: usize) -> Vec<QueryHit> {
        let folded = fold_bytes(literal.as_bytes());
        let file_hits = self
            .query(literal, QueryMode::Auto, limit, threads)
            .unwrap_or_default();
        let mut dir_hits: Vec<QueryHit> = Vec::new();

        if let Some(base) = &self.base {
            base.for_each_directory(|parent, name| {
                if dir_hits.len() >= limit {
                    return false;
                }
                if !contains_folded(name, &folded) {
                    return true;
                }
                let relative = join_child(parent, name);
                let absolute = self.absolute_from_relative(&relative);
                if self.overlay.shadows(&absolute) {
                    return true;
                }
                dir_hits.push(QueryHit {
                    path: absolute,
                    size: 0,
                    mtime_ns: 0,
                    from_delta: false,
                    is_dir: true,
                });
                true
            });
        }
        for (path, entry) in &self.overlay.entries {
            if dir_hits.len() >= limit {
                break;
            }
            if entry.kind == EntryKind::Dir
                && entry.meta.is_some()
                && self.overlay.matches(path, &folded, QueryMode::Auto)
            {
                dir_hits.push(QueryHit {
                    path: path.clone(),
                    size: 0,
                    mtime_ns: 0,
                    from_delta: true,
                    is_dir: true,
                });
            }
        }

        merge_hits(file_hits, dir_hits, limit)
    }

    fn search_scan(&self, expr: &query::Expr, limit: usize) -> Vec<QueryHit> {
        let (want_files, want_dirs) = query::possible_kinds(expr);
        let mut file_hits: Vec<QueryHit> = Vec::new();
        let mut dir_hits: Vec<QueryHit> = Vec::new();

        if let Some(base) = &self.base {
            if want_files {
                base.for_each_file(|entry| {
                    if file_hits.len() >= limit {
                        return false;
                    }
                    if query::evaluate(expr, entry.name, entry.parent_path, false, entry.size, entry.mtime_ns) {
                        let relative = join_child(entry.parent_path, entry.name);
                        let absolute = self.absolute_from_relative(&relative);
                        if !self.overlay.shadows(&absolute) {
                            file_hits.push(QueryHit {
                                path: absolute,
                                size: entry.size,
                                mtime_ns: entry.mtime_ns,
                                from_delta: false,
                                is_dir: false,
                            });
                        }
                    }
                    true
                });
            }
            if want_dirs {
                base.for_each_dir_entry(|entry| {
                    if dir_hits.len() >= limit {
                        return false;
                    }
                    if query::evaluate(expr, entry.name, entry.parent_path, true, 0, 0) {
                        let relative = join_child(entry.parent_path, entry.name);
                        let absolute = self.absolute_from_relative(&relative);
                        if !self.overlay.shadows(&absolute) {
                            dir_hits.push(QueryHit {
                                path: absolute,
                                size: 0,
                                mtime_ns: 0,
                                from_delta: false,
                                is_dir: true,
                            });
                        }
                    }
                    true
                });
            }
        }

        for (path, entry) in &self.overlay.entries {
            let meta = match entry.meta {
                Some(value) => value,
                None => continue,
            };
            let is_dir = entry.kind == EntryKind::Dir;
            if (is_dir && (!want_dirs || dir_hits.len() >= limit))
                || (!is_dir && (!want_files || file_hits.len() >= limit))
            {
                continue;
            }
            if let Some((parent, name)) = split_parent_name(path) {
                if query::evaluate(expr, name, parent, is_dir, meta.size, meta.mtime_ns) {
                    let hit = QueryHit {
                        path: path.clone(),
                        size: meta.size,
                        mtime_ns: meta.mtime_ns,
                        from_delta: true,
                        is_dir,
                    };
                    if is_dir {
                        dir_hits.push(hit);
                    } else {
                        file_hits.push(hit);
                    }
                }
            }
        }

        merge_hits(file_hits, dir_hits, limit)
    }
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

/// 目录 mtime 对账的核心：
///   - 对已知目录逐个 stat，时间没变就跳过；
///   - 时间变了的目录重新 readdir，与“基础快照里的直接子文件 + 覆盖层里该目录的已知名字”
///     做差集，产出 Upsert/Delete；
///   - 消失的目录产出前缀删除并移出目录表；
///   - readdir 里新出现的目录递归扫描并加入目录表。
///
/// 它不依赖 inotify，也不持有锁，可以在普通单元测试里直接驱动。
pub fn reconcile_plan(
    root_bytes: &[u8],
    base: Option<&Index>,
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

    let mut wanted_relative: HashSet<Vec<u8>> = HashSet::new();
    for (directory, _) in &dirty {
        if let Some(relative) = relative_to_root(root_bytes, directory) {
            wanted_relative.insert(relative);
        }
    }
    let base_children = match base {
        Some(index) if !wanted_relative.is_empty() => index.children_for_directories(&wanted_relative),
        _ => HashMap::new(),
    };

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
            if let Some(relative) = relative_to_root(root_bytes, &directory) {
                if let Some(names) = base_children.get(&relative) {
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
            // 只有新名字、或覆盖层里已有记录（可能被删除过、需要复活/刷新）才 upsert。
            if !known.contains(name) || overlay.entries.contains_key(&child_path) {
                plan.ops.push(Op::Upsert(child_path, *meta));
            }
        }
        let current_dir_set: HashSet<Vec<u8>> = current_dirs.iter().cloned().collect();
        for name in &current_dirs {
            let child = join_child(&directory, name);
            if !dirs.contains_key(&child) {
                // 同名路径上原来是文件的话，需要把它从结果里盖掉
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
    pub root: PathBuf,
    pub root_bytes: Vec<u8>,
    pub data_dir: PathBuf,
    pub segment_size: usize,
    pub reindex_threshold: usize,
    pub excludes: Vec<PathBuf>,
    pub excludes_bytes: Vec<Vec<u8>>,
    pub engine: RwLock<Engine>,
    pub rebuilding: AtomicBool,
    pub generation: AtomicU64,
    pub queries: AtomicU64,
    pub reindex_count: AtomicU64,
    pub reindex_failures: AtomicU64,
    pub started: Instant,
}

pub fn build_base(
    root: &Path,
    data_dir: &Path,
    generation: u64,
    segment_size: usize,
    excludes: &[PathBuf],
) -> Result<(Option<Arc<Index>>, Option<PathBuf>), String> {
    let temp_path = data_dir.join(format!("base-{}.kidx.tmp", generation));
    let final_path = data_dir.join(format!("base-{}.kidx", generation));
    if temp_path.exists() {
        let _ = fs::remove_file(&temp_path);
    }
    match build_index_excluding(root, &temp_path, segment_size, excludes) {
        Ok(_summary) => {
            fs::rename(&temp_path, &final_path).map_err(|error| {
                let _ = fs::remove_file(&temp_path);
                format!("重命名基础索引失败: {}", error)
            })?;
            let index = Index::open_with(&final_path, true)?;
            Ok((Some(Arc::new(index)), Some(final_path)))
        }
        Err(error) if error.contains("没有找到普通文件") => {
            let _ = fs::remove_file(&temp_path);
            Ok((None, None))
        }
        Err(error) => {
            let _ = fs::remove_file(&temp_path);
            Err(error)
        }
    }
}

pub struct Snapshot {
    pub generation: u64,
    pub base: Option<Arc<Index>>,
    pub base_path: Option<PathBuf>,
    pub dir_times: HashMap<Vec<u8>, DirTimes>,
    pub dirs_path: PathBuf,
}

fn snapshot_file_generation(name: &str) -> Option<u64> {
    let rest = if let Some(value) = name.strip_prefix("base-") {
        value.strip_suffix(".kidx").or_else(|| value.strip_suffix(".kidx.tmp"))?
    } else if let Some(value) = name.strip_prefix("dirs-") {
        value.strip_suffix(".state").or_else(|| value.strip_suffix(".state.tmp"))?
    } else if let Some(value) = name.strip_prefix("empty-") {
        value.strip_suffix(".marker")?
    } else {
        return None;
    };
    rest.parse::<u64>().ok()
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

pub fn build_snapshot(
    root: &Path,
    data_dir: &Path,
    generation: u64,
    segment_size: usize,
    excludes: &[PathBuf],
) -> Result<Snapshot, String> {
    let dirs_path = data_dir.join(format!("dirs-{}.state", generation));
    let base_path = data_dir.join(format!("base-{}.kidx", generation));
    let empty_marker = data_dir.join(format!("empty-{}.marker", generation));
    let _ = fs::remove_file(&dirs_path);
    let _ = fs::remove_file(&base_path);
    let _ = fs::remove_file(&empty_marker);

    // 先采集目录时间，再做基础快照扫描。时间先取意味着之后发生的任何变化都会让
    // 目录 mtime/ctime 与记录不同，下一次对账必然能发现；反过来先扫描后取时间可能漏掉变化。
    let dir_times = build_dir_state(root, &dirs_path, excludes)?;
    match build_base(root, data_dir, generation, segment_size, excludes) {
        Ok((base, base_path_opt)) => {
            if base.is_none() {
                if let Err(error) = fs::write(&empty_marker, b"empty\n") {
                    let _ = fs::remove_file(&dirs_path);
                    return Err(format!("无法写入空快照标记: {}", error));
                }
            }
            Ok(Snapshot {
                generation,
                base,
                base_path: base_path_opt,
                dir_times,
                dirs_path,
            })
        }
        Err(error) => {
            let _ = fs::remove_file(&dirs_path);
            Err(error)
        }
    }
}

pub fn load_latest_snapshot(data_dir: &Path) -> Option<Snapshot> {
    let mut candidates: Vec<(u64, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(rest) = name.strip_prefix("dirs-").and_then(|value| value.strip_suffix(".state")) {
                if let Ok(generation) = rest.parse::<u64>() {
                    candidates.push((generation, entry.path()));
                }
            }
        }
    }
    candidates.sort_by(|left, right| right.0.cmp(&left.0));
    for (generation, dirs_path) in candidates {
        let dir_times = match load_dir_state(&dirs_path) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let base_path = data_dir.join(format!("base-{}.kidx", generation));
        let empty_marker = data_dir.join(format!("empty-{}.marker", generation));
        let (base, base_path_opt) = if base_path.exists() {
            match Index::open_with(&base_path, true) {
                Ok(index) => (Some(Arc::new(index)), Some(base_path)),
                Err(_) => continue,
            }
        } else if empty_marker.exists() {
            (None, None)
        } else {
            continue;
        };
        cleanup_snapshots(data_dir, Some(generation));
        return Some(Snapshot {
            generation,
            base,
            base_path: base_path_opt,
            dir_times,
            dirs_path,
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
    let snapshot = build_snapshot(
        &shared.root,
        &shared.data_dir,
        generation,
        shared.segment_size,
        &shared.excludes,
    )?;

    let old_path = {
        let mut engine = write_engine(shared);
        let old = engine.base_path.take();
        engine.base = snapshot.base;
        engine.base_path = snapshot.base_path;
        engine.overlay.prune(cutoff);
        old
    };
    cleanup_snapshots(&shared.data_dir, Some(generation));
    if let Some(path) = old_path {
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

        let (base, base_path) = build_base(&root, &data, 1, 100000, &[]).unwrap();
        assert!(base.is_some());
        let mut engine = Engine::new(root.clone(), base, base_path);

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
        assert!(snapshot.base.is_some());

        // 模拟守护进程停机期间发生的文件和目录变化，不产生任何 inotify 事件。
        std::thread::sleep(std::time::Duration::from_millis(20));
        make_file(&root.join("new.txt"), b"n");
        fs::remove_file(root.join("remove.txt")).unwrap();
        fs::create_dir_all(root.join("newdir").join("nested")).unwrap();
        make_file(&root.join("newdir").join("nested").join("newdeep.txt"), b"x");
        make_file(&root.join("sub").join("subnew.txt"), b"s");
        fs::rename(root.join("olddir"), root.join("renameddir")).unwrap();

        let mut engine = Engine::new(root.clone(), snapshot.base, snapshot.base_path);
        let mut dirs = snapshot.dir_times;
        let root_bytes = normalize_root_bytes(&root);
        let plan = reconcile_plan(
            &root_bytes,
            engine.base.as_deref(),
            &engine.overlay,
            &mut dirs,
            &[],
        );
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
        assert_eq!(built.base.as_ref().unwrap().file_count(), 2);
        assert!(built.dir_times.contains_key(&normalize_root_bytes(&root)));
        drop(built);

        let loaded = load_latest_snapshot(&data).expect("应该能加载刚写入的快照");
        assert_eq!(loaded.generation, 1);
        assert_eq!(loaded.base.as_ref().unwrap().file_count(), 2);
        assert!(loaded.dir_times.contains_key(&join_child(&normalize_root_bytes(&root), b"sub")));

        // 空目录也能形成可复用的快照
        let empty_root = temp.join("empty");
        fs::create_dir_all(&empty_root).unwrap();
        let empty_data = temp.join("empty-data");
        fs::create_dir_all(&empty_data).unwrap();
        let empty_snapshot = build_snapshot(&empty_root, &empty_data, 1, 100000, &[]).unwrap();
        assert!(empty_snapshot.base.is_none());
        let loaded_empty = load_latest_snapshot(&empty_data).expect("空目录快照应可加载");
        assert!(loaded_empty.base.is_none());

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
        let mut engine = Engine::new(root.clone(), snapshot.base, snapshot.base_path);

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
        let engine = Engine::new(root.clone(), snapshot.base, snapshot.base_path);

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
    fn path_helpers_handle_root() {
        assert_eq!(join_child(b"/", b"a"), b"/a");
        assert_eq!(join_child(b"/home/u", b"a"), b"/home/u/a");
        assert_eq!(file_name_component(b"/home/u/a.txt"), b"a.txt");
        assert_eq!(file_name_component(b"a.txt"), b"a.txt");
        assert_eq!(normalize_root_bytes(Path::new("/home/u/")), b"/home/u");
    }
}
