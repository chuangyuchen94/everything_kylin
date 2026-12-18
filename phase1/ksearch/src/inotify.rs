#![cfg(target_os = "linux")]

use crate::dirstate::{dir_times_now, DirTimes};
use crate::engine::{
    bytes_to_path, join_child, read_engine, start_reindex, stat_regular_file, write_engine, Op,
    ReconcilePlan, Shared,
};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::raw::{c_int, c_ulong, c_void};
use std::os::unix::io::RawFd;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const IN_ATTRIB: u32 = 0x0000_0004;
const IN_CLOSE_WRITE: u32 = 0x0000_0008;
const IN_MOVED_FROM: u32 = 0x0000_0040;
const IN_MOVED_TO: u32 = 0x0000_0080;
const IN_CREATE: u32 = 0x0000_0100;
const IN_DELETE: u32 = 0x0000_0200;
const IN_DELETE_SELF: u32 = 0x0000_0400;
const IN_MOVE_SELF: u32 = 0x0000_0800;
const IN_Q_OVERFLOW: u32 = 0x0000_4000;
const IN_IGNORED: u32 = 0x0000_8000;
const IN_ONLYDIR: u32 = 0x0100_0000;
const IN_DONT_FOLLOW: u32 = 0x0200_0000;
const IN_EXCL_UNLINK: u32 = 0x0400_0000;
const IN_ISDIR: u32 = 0x4000_0000;

const WATCH_MASK: u32 = IN_ATTRIB
    | IN_CLOSE_WRITE
    | IN_MOVED_FROM
    | IN_MOVED_TO
    | IN_CREATE
    | IN_DELETE
    | IN_DELETE_SELF
    | IN_MOVE_SELF
    | IN_ONLYDIR
    | IN_DONT_FOLLOW
    | IN_EXCL_UNLINK;

const EVENT_HEADER_LEN: usize = 16;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

extern "C" {
    fn inotify_init1(flags: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, pathname: *const i8, mask: u32) -> c_int;
    fn inotify_rm_watch(fd: c_int, wd: c_int) -> c_int;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
}

fn notify_content_changes(shared: &Arc<Shared>, ops: &[Op]) {
    if let Some(content) = shared.content_service() {
        let mut hit = false;
        for op in ops {
            let path = match op {
                Op::Upsert(path, _) | Op::UpsertDir(path) | Op::Delete(path) | Op::DeletePrefix(path) => path,
            };
            if content.affects_path(path) {
                hit = true;
                break;
            }
        }
        if hit && !shared.paused.load(Ordering::Relaxed) {
            content.notify_change();
        }
    }
}

pub struct Watcher {
    fd: RawFd,
    wd_to_path: HashMap<i32, Vec<u8>>,
    path_to_wd: HashMap<Vec<u8>, i32>,
    watch_failures: u64,
    excludes: Vec<Vec<u8>>,
    dir_times: HashMap<Vec<u8>, DirTimes>,
}

impl Watcher {
    pub fn new(
        excludes: Vec<Vec<u8>>,
        dir_times: HashMap<Vec<u8>, DirTimes>,
    ) -> Result<Watcher, String> {
        let fd = unsafe { inotify_init1(0) };
        if fd < 0 {
            return Err(format!(
                "inotify_init1 失败: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(Watcher {
            fd,
            wd_to_path: HashMap::new(),
            path_to_wd: HashMap::new(),
            watch_failures: 0,
            excludes,
            dir_times,
        })
    }

    pub fn set_dir_times(&mut self, dir_times: HashMap<Vec<u8>, DirTimes>) {
        self.dir_times = dir_times;
    }

    /// 给目录表中的所有现有目录挂 watch（快照复用启动时使用）。
    pub fn watch_dirs_from_times(&mut self) {
        let dirs: Vec<Vec<u8>> = self.dir_times.keys().cloned().collect();
        for directory in dirs {
            let path = bytes_to_path(&directory);
            if fs::metadata(&path).map(|metadata| metadata.is_dir()).unwrap_or(false) {
                self.add_watch(&directory);
            }
        }
    }

    fn record_dir_times(&mut self, directory: &[u8]) {
        if let Some(times) = dir_times_now(directory) {
            self.dir_times.insert(directory.to_vec(), times);
        }
    }

    fn is_excluded(&self, path: &[u8]) -> bool {
        for excluded in &self.excludes {
            if path == excluded.as_slice() {
                return true;
            }
            if path.starts_with(excluded) && path.get(excluded.len()) == Some(&b'/') {
                return true;
            }
        }
        false
    }

    pub fn watch_failures(&self) -> u64 {
        self.watch_failures
    }

    pub fn watched_dirs(&self) -> usize {
        self.path_to_wd.len()
    }

    fn add_watch(&mut self, directory: &[u8]) -> bool {
        if self.path_to_wd.contains_key(directory) {
            return true;
        }
        let cpath = match CString::new(directory) {
            Ok(value) => value,
            Err(_) => return false,
        };
        let wd = unsafe { inotify_add_watch(self.fd, cpath.as_ptr(), WATCH_MASK) };
        if wd < 0 {
            self.watch_failures += 1;
            if self.watch_failures <= 20 {
                eprintln!(
                    "[ksearchd] inotify_add_watch 失败 {}: {}",
                    bytes_to_path(directory).display(),
                    io::Error::last_os_error()
                );
            }
            return false;
        }
        // 同一个 inode 被重新加 watch 时内核可能返回相同 wd，先清掉旧映射。
        if let Some(old_path) = self.wd_to_path.insert(wd, directory.to_vec()) {
            if old_path != directory {
                self.path_to_wd.remove(&old_path);
            }
        }
        self.path_to_wd.insert(directory.to_vec(), wd);
        true
    }

    /// 启动时在扫描基础快照之前调用：只挂 watch，不收集文件。
    /// 多根目录首次构建时使用：给每个根及其子目录挂 watch。
    pub fn watch_trees_initial(&mut self, roots: &[Vec<u8>]) {
        for root in roots {
            self.watch_tree_initial(root);
        }
    }

    pub fn watch_tree_initial(&mut self, root: &[u8]) {
        self.add_watch(root);
        let path = bytes_to_path(root);
        let entries = match fs::read_dir(&path) {
            Ok(value) => value,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(value) => value,
                Err(_) => continue,
            };
            if !file_type.is_dir() {
                continue;
            }
            let child = join_child(root, &os_name_bytes(&entry.file_name()));
            if self.is_excluded(&child) {
                continue;
            }
            self.watch_tree_initial(&child);
        }
    }

    /// 新出现的目录：先挂 watch 再读目录，返回目录内所有普通文件的 Upsert 操作。
    fn watch_new_subtree(&mut self, directory: &[u8], ops: &mut Vec<Op>) {
        if self.is_excluded(directory) {
            return;
        }
        self.add_watch(directory);
        self.record_dir_times(directory);
        ops.push(Op::UpsertDir(directory.to_vec()));
        let path = bytes_to_path(directory);
        let entries = match fs::read_dir(&path) {
            Ok(value) => value,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(value) => value,
                Err(_) => continue,
            };
            let name = os_name_bytes(&entry.file_name());
            let child = join_child(directory, &name);
            if self.is_excluded(&child) {
                continue;
            }
            if file_type.is_dir() {
                self.watch_new_subtree(&child, ops);
            } else if file_type.is_file() {
                if let Some(meta) = stat_regular_file(&entry.path()) {
                    ops.push(Op::Upsert(child, meta));
                }
            }
        }
    }

    fn remove_watches_under(&mut self, directory: &[u8]) {
        let mut prefix = directory.to_vec();
        if !prefix.ends_with(b"/") {
            prefix.push(b'/');
        }
        let wds: Vec<i32> = self
            .path_to_wd
            .iter()
            .filter(|(path, _)| path.as_slice() == directory || path.starts_with(&prefix))
            .map(|(_, wd)| *wd)
            .collect();
        for wd in wds {
            unsafe {
                inotify_rm_watch(self.fd, wd);
            }
            if let Some(path) = self.wd_to_path.remove(&wd) {
                if let Some(current) = self.path_to_wd.get(&path) {
                    if *current == wd {
                        self.path_to_wd.remove(&path);
                    }
                }
            }
        }
        self.path_to_wd
            .retain(|path, _| path.as_slice() != directory && !path.starts_with(&prefix));
        self.dir_times
            .retain(|path, _| path.as_slice() != directory && !path.starts_with(&prefix));
    }

    fn handle_appear(&mut self, child: &[u8], ops: &mut Vec<Op>) {
        let path = bytes_to_path(child);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_dir() => {
                self.watch_new_subtree(child, ops);
            }
            Ok(metadata) if metadata.file_type().is_file() => {
                let _ = metadata;
                match stat_regular_file(&path) {
                    Some(meta) => ops.push(Op::Upsert(child.to_vec(), meta)),
                    None => ops.push(Op::Delete(child.to_vec())),
                }
            }
            _ => {
                // 不存在，或变成了符号链接/特殊文件：按删除处理
                ops.push(Op::Delete(child.to_vec()));
            }
        }
    }

    fn handle_event(&mut self, wd: i32, mask: u32, name: &[u8], ops: &mut Vec<Op>) -> bool {
        if mask & IN_Q_OVERFLOW != 0 {
            return true;
        }
        if mask & IN_IGNORED != 0 {
            // 我们自己 rm_watch 之前已经从映射表里删除了路径；
            // 内核异步送来的 IN_IGNORED 可能和复用的新 wd 冲突，这里不处理。
            return false;
        }
        let directory = match self.wd_to_path.get(&wd) {
            Some(value) => value.clone(),
            None => return false,
        };
        if name.is_empty() {
            // 被监视目录自身被删除/移走。父目录的事件也会处理一次；这里兜底清空。
            if mask & (IN_DELETE_SELF | IN_MOVE_SELF) != 0 {
                ops.push(Op::DeletePrefix(directory.clone()));
                self.remove_watches_under(&directory);
            }
            return false;
        }
        let child = join_child(&directory, name);
        if self.is_excluded(&child) {
            return false;
        }

        if mask & IN_MOVED_FROM != 0 {
            if mask & IN_ISDIR != 0 {
                ops.push(Op::DeletePrefix(child.clone()));
                self.remove_watches_under(&child);
            } else {
                ops.push(Op::Delete(child));
            }
            return false;
        }
        if mask & IN_DELETE != 0 {
            if mask & IN_ISDIR != 0 {
                ops.push(Op::DeletePrefix(child.clone()));
                self.remove_watches_under(&child);
            } else {
                ops.push(Op::Delete(child));
            }
            return false;
        }
        if mask & (IN_CREATE | IN_MOVED_TO) != 0 {
            self.handle_appear(&child, ops);
            return false;
        }
        if mask & (IN_CLOSE_WRITE | IN_ATTRIB) != 0 {
            if mask & IN_ISDIR != 0 {
                return false;
            }
            match stat_regular_file(&bytes_to_path(&child)) {
                Some(meta) => ops.push(Op::Upsert(child, meta)),
                None => ops.push(Op::Delete(child)),
            }
        }
        false
    }

    /// 执行一轮目录 mtime 对账，把结果应用到增量层，并同步挂/摘 watch。
    pub fn reconcile_once(&mut self, shared: &Arc<Shared>) -> ReconcilePlan {
        shared.reconcile_count.fetch_add(1, Ordering::Relaxed);
        let mut plan = {
            let engine = read_engine(shared);
            engine.plan_reconcile(&mut self.dir_times, &shared.excludes_bytes)
        };

        for directory in &plan.removed_dirs {
            self.remove_watches_under(directory);
        }
        for directory in &plan.new_dirs {
            self.add_watch(directory);
        }

        // 关掉“扫描新目录”到“挂上 watch”之间的竞态窗口：
        // 再读一次每个新目录的直接文件并 upsert，之后的变化由 watch 负责。
        let mut ops = std::mem::take(&mut plan.ops);
        for directory in &plan.new_dirs {
            let path = bytes_to_path(directory);
            let entries = match fs::read_dir(&path) {
                Ok(value) => value,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let file_type = match entry.file_type() {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                if !file_type.is_file() {
                    continue;
                }
                if let Some(meta) = stat_regular_file(&entry.path()) {
                    let name = os_name_bytes(&entry.file_name());
                    ops.push(Op::Upsert(join_child(directory, &name), meta));
                }
            }
        }

        notify_content_changes(shared, &ops);
        let should_reindex = {
            let mut engine = write_engine(shared);
            engine.apply_ops(ops);
            shared.reindex_threshold > 0 && engine.overlay.len() >= shared.reindex_threshold
        };
        if should_reindex {
            start_reindex(shared);
        }
        plan
    }

    fn maintenance(
        &mut self,
        shared: &Arc<Shared>,
        last_periodic: &mut Instant,
        last_reconcile: &mut Instant,
        periodic_secs: u64,
        reconcile_interval_secs: u64,
    ) {
        if reconcile_interval_secs > 0
            && last_reconcile.elapsed() >= Duration::from_secs(reconcile_interval_secs)
        {
            let plan = self.reconcile_once(shared);
            *last_reconcile = Instant::now();
            if plan.dirty_dirs > 0 || plan.missing_dirs > 0 || !plan.new_dirs.is_empty() {
                eprintln!(
                    "[ksearchd] reconcile: checked={} dirty={} missing={} new_dirs={}",
                    plan.checked_dirs,
                    plan.dirty_dirs,
                    plan.missing_dirs,
                    plan.new_dirs.len()
                );
            }
        }
        if periodic_secs > 0 && last_periodic.elapsed() >= Duration::from_secs(periodic_secs) {
            if start_reindex(shared) {
                *last_periodic = Instant::now();
            }
        }
    }

    pub fn run(mut self, shared: Arc<Shared>, periodic_secs: u64, reconcile_interval_secs: u64) {
        let mut buffer = vec![0u8; 64 * 1024];
        let mut last_periodic = Instant::now();
        let mut last_reconcile = Instant::now();
        let mut was_paused = false;
        loop {
            if shared.paused.load(Ordering::Relaxed) {
                if !was_paused {
                    was_paused = true;
                    eprintln!("[ksearchd] indexing paused");
                }
                // 暂停时不读取 inotify 事件：事件留在内核队列里，恢复后继续处理；
                // 队列溢出的情况下恢复后会看到 IN_Q_OVERFLOW 并触发重建。
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            if was_paused {
                was_paused = false;
                last_periodic = Instant::now();
                last_reconcile = Instant::now();
                eprintln!("[ksearchd] indexing resumed");
            }
            if shared.refresh_requested.swap(false, Ordering::SeqCst) {
                let plan = self.reconcile_once(&shared);
                last_reconcile = Instant::now();
                shared.refresh_done.fetch_add(1, Ordering::SeqCst);
                eprintln!(
                    "[ksearchd] refresh: checked={} dirty={} missing={} new_dirs={}",
                    plan.checked_dirs,
                    plan.dirty_dirs,
                    plan.missing_dirs,
                    plan.new_dirs.len()
                );
            }
            let mut poll_fd = PollFd {
                fd: self.fd,
                events: 1, // POLLIN
                revents: 0,
            };
            let ready = unsafe { poll(&mut poll_fd, 1, 200) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eprintln!("[ksearchd] poll 失败: {}", error);
                thread::sleep(Duration::from_millis(200));
                continue;
            }
            if ready == 0 {
                self.maintenance(
                    &shared,
                    &mut last_periodic,
                    &mut last_reconcile,
                    periodic_secs,
                    reconcile_interval_secs,
                );
                continue;
            }
            if shared.paused.load(Ordering::Relaxed) {
                // 暂停命令和 inotify 事件同时到达：不读取事件，留在内核队列里等恢复。
                continue;
            }
            let count = unsafe { read(self.fd, buffer.as_mut_ptr() as *mut c_void, buffer.len()) };
            if count <= 0 {
                if count < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted
                        || error.kind() == io::ErrorKind::WouldBlock
                    {
                        continue;
                    }
                    eprintln!("[ksearchd] 读取 inotify 事件失败: {}", error);
                    thread::sleep(Duration::from_millis(200));
                }
                continue;
            }
            let count = count as usize;
            let mut offset = 0usize;
            let mut ops: Vec<Op> = Vec::new();
            let mut overflow = false;
            while offset + EVENT_HEADER_LEN <= count {
                let header = &buffer[offset..offset + EVENT_HEADER_LEN];
                let wd = i32::from_ne_bytes([header[0], header[1], header[2], header[3]]);
                let mask = u32::from_ne_bytes([header[4], header[5], header[6], header[7]]);
                let name_len = u32::from_ne_bytes([header[12], header[13], header[14], header[15]])
                    as usize;
                let name_start = offset + EVENT_HEADER_LEN;
                if name_start + name_len > count {
                    break;
                }
                let raw_name = &buffer[name_start..name_start + name_len];
                let name = match raw_name.iter().position(|byte| *byte == 0) {
                    Some(position) => &raw_name[..position],
                    None => raw_name,
                };
                if self.handle_event(wd, mask, name, &mut ops) {
                    overflow = true;
                }
                offset = name_start + name_len;
            }

            notify_content_changes(&shared, &ops);
            let should_reindex = {
                let mut engine = write_engine(&shared);
                engine.apply_ops(ops);
                let overlay_len = engine.overlay.len();
                overflow
                    || (shared.reindex_threshold > 0 && overlay_len >= shared.reindex_threshold)
            };
            if should_reindex {
                start_reindex(&shared);
                last_periodic = Instant::now();
            }
            self.maintenance(
                &shared,
                &mut last_periodic,
                &mut last_reconcile,
                periodic_secs,
                reconcile_interval_secs,
            );
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        unsafe {
            close(self.fd);
        }
    }
}

fn os_name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    name.as_bytes().to_vec()
}
