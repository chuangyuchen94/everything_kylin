use crate::content_extract;
use crate::protocol::{hex_decode, hex_encode, one_line};
use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

pub const CONTENT_INDEX_MAGIC: &[u8; 8] = b"KSCONT01";
pub const CONTENT_INDEX_VERSION: u32 = 2;
const MAX_DOC_TEXT_BYTES: usize = 512 * 1024;
const MAX_DOC_TOKENS: usize = 100_000;
const MAX_LOADED_DOCS: u32 = 5_000_000;
const MAX_LOADED_FIELD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct ContentConfig {
    pub enabled: bool,
    pub dirs: Vec<PathBuf>,
    pub types: Vec<String>,
    pub max_file_size: u64,
    pub max_index_bytes: u64,
    pub parse_timeout_secs: u64,
    pub scan_interval_secs: u64,
    pub worker_memory_mb: u64,
    pub workers: usize,
    pub worker_nice: u64,
    pub throttle_ms: u64,
}

impl Default for ContentConfig {
    fn default() -> ContentConfig {
        ContentConfig {
            enabled: false,
            dirs: Vec::new(),
            types: content_extract::SUPPORTED_TYPES
                .iter()
                .map(|value| value.to_string())
                .collect(),
            max_file_size: 10 * 1024 * 1024,
            max_index_bytes: 256 * 1024 * 1024,
            parse_timeout_secs: 10,
            scan_interval_secs: 60,
            worker_memory_mb: 256,
            workers: 2,
            worker_nice: 10,
            throttle_ms: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocStatus {
    Indexed,
    Error(String),
    Skipped(String),
}

#[derive(Clone, Debug)]
pub struct ContentDoc {
    pub path: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
    pub ext: String,
    pub status: DocStatus,
    pub text: String,
    pub truncated: bool,
    pub cost: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContentMatch {
    pub path: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
    pub ext: String,
    pub snippet: String,
    pub truncated: bool,
    pub score: f64,
}

pub fn normalize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_space = true;
    for ch in input.nfkc() {
        for lower in ch.to_lowercase() {
            if lower.is_whitespace() || lower.is_control() {
                if !last_space {
                    out.push(' ');
                    last_space = true;
                }
            } else {
                out.push(lower);
                last_space = false;
            }
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn is_cjk(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    )
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() && !is_cjk(ch)
}

/// 中文连续片段切成二元组；拉丁/数字连续片段切成小写词；返回 (token, 位置) 和是否遇到单个 CJK 字符。
fn tokenize_internal(text: &str) -> (Vec<(String, u32)>, bool) {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<(String, u32)> = Vec::new();
    let mut position: u32 = 0;
    let mut has_single_cjk = false;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if is_cjk(ch) {
            let start = index;
            while index < chars.len() && is_cjk(chars[index]) {
                index += 1;
            }
            if index - start >= 2 {
                for pair_index in start..index - 1 {
                    let mut token = String::new();
                    token.push(chars[pair_index]);
                    token.push(chars[pair_index + 1]);
                    out.push((token, position));
                    position = position.saturating_add(1);
                }
            } else {
                has_single_cjk = true;
            }
        } else if is_word_char(ch) {
            let start = index;
            while index < chars.len() && is_word_char(chars[index]) {
                index += 1;
            }
            let mut token = String::new();
            for &part in &chars[start..index] {
                for lower in part.to_lowercase() {
                    token.push(lower);
                }
            }
            out.push((token, position));
            position = position.saturating_add(1);
        } else {
            index += 1;
        }
    }
    (out, has_single_cjk)
}

pub fn tokenize_positions(text: &str) -> Vec<(String, u32)> {
    tokenize_internal(text).0
}

fn unigram_positions(text: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    for (index, ch) in text.chars().enumerate() {
        if is_cjk(ch) {
            out.push((ch.to_string(), index.min(u32::MAX as usize) as u32));
        }
    }
    out
}

fn wildcard_regex(pattern: &str) -> Option<Regex> {
    let mut expression = String::from("(?s)");
    for ch in pattern.chars() {
        match ch {
            '*' => expression.push_str(".*"),
            '?' => expression.push('.'),
            other => expression.push_str(&regex::escape(&other.to_string())),
        }
    }
    Regex::new(&expression).ok()
}

fn parse_proximity(raw: &str) -> Option<(String, u32)> {
    let trimmed = raw.trim();
    let tilde = trimmed.rfind('~')?;
    let slop_text = &trimmed[tilde + 1..];
    if slop_text.is_empty() || !slop_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let slop: u32 = slop_text.parse().ok()?;
    let prefix = trimmed[..tilde].trim();
    if prefix.len() >= 2 && prefix.starts_with('"') && prefix.ends_with('"') {
        let inner = &prefix[1..prefix.len() - 1];
        let normalized = normalize_text(inner);
        if !normalized.is_empty() {
            return Some((normalized, slop.min(1000)));
        }
    }
    None
}

fn tokenize_capped(text: &str) -> (Vec<(String, u32)>, bool) {
    let mut tokens = tokenize_positions(text);
    if tokens.len() > MAX_DOC_TOKENS {
        tokens.truncate(MAX_DOC_TOKENS);
        (tokens, true)
    } else {
        (tokens, false)
    }
}

fn truncate_text_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

fn doc_cost(path_len: usize, ext_len: usize, text_len: usize, token_count: usize) -> u64 {
    (path_len + ext_len + text_len) as u64 + token_count as u64 * 16 + 64
}

fn path_to_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

fn bytes_to_path(bytes: &[u8]) -> PathBuf {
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

fn count_occurrences(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.match_indices(needle).count()
}

fn make_snippet(doc: &ContentDoc, query_norm: &str, tokens: &[String]) -> String {
    let text = &doc.text;
    if text.is_empty() {
        return String::new();
    }
    let byte_index = text
        .find(query_norm)
        .or_else(|| tokens.iter().filter_map(|token| text.find(token)).min())
        .unwrap_or(0);
    let start_char = text[..byte_index].chars().count();
    let total_chars = text.chars().count();
    let max_chars = 140usize;
    let start = start_char.saturating_sub(40);
    let end = (start + max_chars).min(total_chars);
    let snippet: String = text.chars().skip(start).take(end - start).collect();
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&snippet);
    if end < total_chars {
        out.push('…');
    }
    out
}

#[derive(Default)]
pub struct ContentIndex {
    docs: Vec<Option<ContentDoc>>,
    by_path: HashMap<Vec<u8>, u64>,
    postings: HashMap<String, HashMap<u64, Vec<u32>>>,
    unigrams: HashMap<String, HashMap<u64, Vec<u32>>>,
    used_bytes: u64,
}

impl ContentIndex {
    pub fn new() -> ContentIndex {
        ContentIndex::default()
    }

    pub fn used_bytes(&self) -> u64 {
        self.used_bytes
    }

    pub fn lookup_meta(&self, path: &[u8]) -> Option<(u64, i64)> {
        let id = *self.by_path.get(path)?;
        let doc = self.docs.get(id as usize)?.as_ref()?;
        Some((doc.size, doc.mtime_ns))
    }

    pub fn cost_of(&self, path: &[u8]) -> u64 {
        self.by_path
            .get(path)
            .and_then(|id| self.docs.get(*id as usize))
            .and_then(|doc| doc.as_ref())
            .map(|doc| doc.cost)
            .unwrap_or(0)
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let mut indexed = 0usize;
        let mut errors = 0usize;
        let mut skipped = 0usize;
        for doc in self.docs.iter().flatten() {
            match doc.status {
                DocStatus::Indexed => indexed += 1,
                DocStatus::Error(_) => errors += 1,
                DocStatus::Skipped(_) => skipped += 1,
            }
        }
        (indexed, errors, skipped)
    }

    pub fn error_docs(&self) -> Vec<(Vec<u8>, String)> {
        self.docs
            .iter()
            .flatten()
            .filter_map(|doc| match &doc.status {
                DocStatus::Error(reason) => Some((doc.path.clone(), reason.clone())),
                _ => None,
            })
            .collect()
    }

    pub fn skipped_docs(&self) -> Vec<(Vec<u8>, String)> {
        self.docs
            .iter()
            .flatten()
            .filter_map(|doc| match &doc.status {
                DocStatus::Skipped(reason) => Some((doc.path.clone(), reason.clone())),
                _ => None,
            })
            .collect()
    }

    fn remove_by_id(&mut self, id: u64) {
        let doc = match self.docs.get_mut(id as usize).and_then(|slot| slot.take()) {
            Some(value) => value,
            None => return,
        };
        if !doc.text.is_empty() {
            let terms: HashSet<String> = tokenize_positions(&doc.text)
                .into_iter()
                .map(|(term, _)| term)
                .collect();
            for term in terms {
                let empty = if let Some(map) = self.postings.get_mut(&term) {
                    map.remove(&id);
                    map.is_empty()
                } else {
                    false
                };
                if empty {
                    self.postings.remove(&term);
                }
            }
            let chars: HashSet<String> = unigram_positions(&doc.text)
                .into_iter()
                .map(|(ch, _)| ch)
                .collect();
            for ch in chars {
                let empty = if let Some(map) = self.unigrams.get_mut(&ch) {
                    map.remove(&id);
                    map.is_empty()
                } else {
                    false
                };
                if empty {
                    self.unigrams.remove(&ch);
                }
            }
        }
        self.by_path.remove(&doc.path);
        self.used_bytes = self.used_bytes.saturating_sub(doc.cost);
    }

    pub fn remove(&mut self, path: &[u8]) -> bool {
        if let Some(id) = self.by_path.get(path).copied() {
            self.remove_by_id(id);
            true
        } else {
            false
        }
    }

    pub fn remove_missing(&mut self, current: &HashSet<Vec<u8>>) -> usize {
        let stale: Vec<Vec<u8>> = self
            .by_path
            .keys()
            .filter(|path| !current.contains(*path))
            .cloned()
            .collect();
        let count = stale.len();
        for path in stale {
            self.remove(&path);
        }
        count
    }

    pub fn set_status(
        &mut self,
        path: Vec<u8>,
        size: u64,
        mtime_ns: i64,
        ext: String,
        status: DocStatus,
    ) {
        self.remove(&path);
        let id = self.docs.len() as u64;
        self.by_path.insert(path.clone(), id);
        self.docs.push(Some(ContentDoc {
            path,
            size,
            mtime_ns,
            ext,
            status,
            text: String::new(),
            truncated: false,
            cost: 0,
        }));
    }

    fn upsert_prepared(
        &mut self,
        path: Vec<u8>,
        size: u64,
        mtime_ns: i64,
        ext: String,
        text: String,
        truncated: bool,
        tokens: Vec<(String, u32)>,
        cost: u64,
    ) {
        self.remove(&path);
        let id = self.docs.len() as u64;
        for (term, position) in &tokens {
            self.postings
                .entry(term.clone())
                .or_default()
                .entry(id)
                .or_default()
                .push(*position);
        }
        for (ch, position) in unigram_positions(&text) {
            self.unigrams
                .entry(ch)
                .or_default()
                .entry(id)
                .or_default()
                .push(position);
        }
        self.by_path.insert(path.clone(), id);
        self.docs.push(Some(ContentDoc {
            path,
            size,
            mtime_ns,
            ext,
            status: DocStatus::Indexed,
            text,
            truncated,
            cost,
        }));
        self.used_bytes = self.used_bytes.saturating_add(cost);
    }

    pub fn upsert_indexed(
        &mut self,
        path: Vec<u8>,
        size: u64,
        mtime_ns: i64,
        ext: String,
        normalized_text: String,
        truncated: bool,
    ) -> u64 {
        let (tokens, token_truncated) = tokenize_capped(&normalized_text);
        let cost = doc_cost(path.len(), ext.len(), normalized_text.len(), tokens.len());
        self.upsert_prepared(
            path,
            size,
            mtime_ns,
            ext,
            normalized_text,
            truncated || token_truncated,
            tokens,
            cost,
        );
        cost
    }

    fn scan_regex(&self, regex: &Regex) -> Vec<(u64, f64)> {
        let mut matches = Vec::new();
        for (id, slot) in self.docs.iter().enumerate() {
            if let Some(doc) = slot {
                if matches!(doc.status, DocStatus::Indexed) {
                    let count = regex.find_iter(&doc.text).count();
                    if count > 0 {
                        let length_factor = 1.0 + (doc.text.len() as f64) / 50_000.0;
                        let score = count as f64 * 6.0 / length_factor;
                        matches.push((id as u64, score));
                    }
                }
            }
        }
        matches
    }

    fn scan_substring(&self, needle: &str) -> Vec<(u64, f64)> {
        let mut matches = Vec::new();
        for (id, slot) in self.docs.iter().enumerate() {
            if let Some(doc) = slot {
                if matches!(doc.status, DocStatus::Indexed) {
                    let occurrences = count_occurrences(&doc.text, needle);
                    if occurrences > 0 {
                        let length_factor = 1.0 + (doc.text.len() as f64) / 50_000.0;
                        let score = occurrences as f64 * 6.0 / length_factor;
                        matches.push((id as u64, score));
                    }
                }
            }
        }
        matches
    }

    fn matching_docs(&self, query: &str) -> Vec<(u64, f64)> {
        let raw_trim = query.trim();
        if raw_trim.is_empty() {
            return Vec::new();
        }
        let lower_raw = raw_trim.to_ascii_lowercase();
        if lower_raw.starts_with("regex:") || lower_raw.starts_with("re:") {
            let pattern = if lower_raw.starts_with("regex:") {
                &raw_trim[6..]
            } else {
                &raw_trim[3..]
            };
            let regex = match Regex::new(pattern) {
                Ok(value) => value,
                Err(_) => return Vec::new(),
            };
            return self.scan_regex(&regex);
        }
        let query_norm = normalize_text(raw_trim);
        if query_norm.is_empty() {
            return Vec::new();
        }
        if query_norm.contains('*') || query_norm.contains('?') {
            let regex = match wildcard_regex(&query_norm) {
                Some(value) => value,
                None => return Vec::new(),
            };
            return self.scan_regex(&regex);
        }
        let proximity = parse_proximity(raw_trim);
        let tokens_source = match &proximity {
            Some((inner, _)) => inner.clone(),
            None => query_norm.clone(),
        };
        let (token_positions, has_single_cjk) = tokenize_internal(&tokens_source);
        if proximity.is_none() {
            let non_space: Vec<char> = query_norm
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            if non_space.len() == 1 && is_cjk(non_space[0]) {
                let key = non_space[0].to_string();
                let mut matches = Vec::new();
                if let Some(map) = self.unigrams.get(&key) {
                    for (&doc_id, positions) in map {
                        if let Some(Some(doc)) = self.docs.get(doc_id as usize) {
                            if matches!(doc.status, DocStatus::Indexed) {
                                let count = positions.len().max(1);
                                let length_factor = 1.0 + (doc.text.len() as f64) / 50_000.0;
                                let score = count as f64 * 6.0 / length_factor;
                                matches.push((doc_id, score));
                            }
                        }
                    }
                }
                return matches;
            }
        }
        if has_single_cjk || token_positions.is_empty() {
            return self.scan_substring(&tokens_source);
        }
        let tokens: Vec<String> = token_positions
            .into_iter()
            .map(|(token, _)| token)
            .collect();
        let term_maps: Vec<&HashMap<u64, Vec<u32>>> = match tokens
            .iter()
            .map(|token| self.postings.get(token))
            .collect::<Option<Vec<_>>>()
        {
            Some(maps) => maps,
            None => return Vec::new(),
        };
        let slop = proximity.map(|(_, value)| value).unwrap_or(0);
        let mut matches = Vec::new();
        if slop > 0 {
            let first_map = term_maps[0];
            let max_gap = 1u32.saturating_add(slop);
            for (&doc_id, first_positions) in first_map {
                let mut per_term: Vec<&Vec<u32>> = Vec::with_capacity(tokens.len());
                let mut missing = false;
                for map in &term_maps {
                    match map.get(&doc_id) {
                        Some(positions) => per_term.push(positions),
                        None => {
                            missing = true;
                            break;
                        }
                    }
                }
                if missing {
                    continue;
                }
                let mut matched = false;
                let mut phrase_count = 0usize;
                for &first_position in first_positions {
                    let mut previous = first_position;
                    let mut ok = true;
                    for positions in per_term.iter().skip(1) {
                        let upper = previous.saturating_add(max_gap);
                        let index = match positions.binary_search(&previous) {
                            Ok(pos) => pos + 1,
                            Err(pos) => pos,
                        };
                        if index < positions.len() && positions[index] <= upper {
                            previous = positions[index];
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        matched = true;
                        phrase_count += 1;
                    }
                }
                if matched {
                    let term_freq: usize = per_term.iter().map(|positions| positions.len()).sum();
                    let text_len = self
                        .docs
                        .get(doc_id as usize)
                        .and_then(|slot| slot.as_ref())
                        .map(|doc| doc.text.len())
                        .unwrap_or(0);
                    let length_factor = 1.0 + text_len as f64 / 50_000.0;
                    let score = (phrase_count as f64 * 5.0 + term_freq as f64) / length_factor;
                    matches.push((doc_id, score));
                }
            }
            return matches;
        }
        let anchor_index = match term_maps
            .iter()
            .enumerate()
            .min_by_key(|(_, map)| map.len())
            .map(|(index, _)| index)
        {
            Some(value) => value,
            None => return Vec::new(),
        };
        let anchor_map = term_maps[anchor_index];
        for (&doc_id, anchor_positions) in anchor_map {
            let mut per_term: Vec<&Vec<u32>> = Vec::with_capacity(tokens.len());
            let mut missing = false;
            for map in &term_maps {
                match map.get(&doc_id) {
                    Some(positions) => per_term.push(positions),
                    None => {
                        missing = true;
                        break;
                    }
                }
            }
            if missing {
                continue;
            }
            let mut matched = false;
            let mut phrase_count = 0usize;
            for &anchor_position in anchor_positions {
                let start_i = anchor_position as i64 - anchor_index as i64;
                if start_i < 0 {
                    continue;
                }
                let start = start_i as u32;
                let mut ok = true;
                for (index, positions) in per_term.iter().enumerate() {
                    let target = start + index as u32;
                    if positions.binary_search(&target).is_err() {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    matched = true;
                    phrase_count += 1;
                }
            }
            if matched {
                let term_freq: usize = per_term.iter().map(|positions| positions.len()).sum();
                let text_len = self
                    .docs
                    .get(doc_id as usize)
                    .and_then(|slot| slot.as_ref())
                    .map(|doc| doc.text.len())
                    .unwrap_or(0);
                let length_factor = 1.0 + text_len as f64 / 50_000.0;
                let score = (phrase_count as f64 * 5.0 + term_freq as f64) / length_factor;
                matches.push((doc_id, score));
            }
        }
        matches
    }

    pub fn search_paths(&self, query: &str) -> HashSet<Vec<u8>> {
        let mut result = HashSet::new();
        for (id, _) in self.matching_docs(query) {
            if let Some(Some(doc)) = self.docs.get(id as usize) {
                if matches!(doc.status, DocStatus::Indexed) {
                    result.insert(doc.path.clone());
                }
            }
        }
        result
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<ContentMatch> {
        if limit == 0 {
            return Vec::new();
        }
        let query_norm = normalize_text(query);
        let (tokens, _) = tokenize_internal(&query_norm);
        let tokens: Vec<String> = tokens.into_iter().map(|(token, _)| token).collect();
        let mut matches: Vec<ContentMatch> = Vec::new();
        for (id, score) in self.matching_docs(query) {
            if let Some(Some(doc)) = self.docs.get(id as usize) {
                if !matches!(doc.status, DocStatus::Indexed) {
                    continue;
                }
                matches.push(ContentMatch {
                    path: doc.path.clone(),
                    size: doc.size,
                    mtime_ns: doc.mtime_ns,
                    ext: doc.ext.clone(),
                    snippet: make_snippet(doc, &query_norm, &tokens),
                    truncated: doc.truncated,
                    score,
                });
            }
        }
        matches.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.path.cmp(&right.path))
        });
        matches.truncate(limit);
        matches
    }

    pub fn preview_text(&self, path: &[u8], content_queries: &[String], max_chars: usize) -> Option<String> {
        let id = *self.by_path.get(path)?;
        let doc = self.docs.get(id as usize)?.as_ref()?;
        if !matches!(doc.status, DocStatus::Indexed) || doc.text.is_empty() {
            return None;
        }
        let text = &doc.text;
        let mut highlight: Option<(usize, usize, String)> = None;
        for raw_query in content_queries {
            let query_norm = normalize_text(raw_query);
            if query_norm.is_empty() {
                continue;
            }
            let mut candidates: Vec<(usize, String)> = Vec::new();
            if let Some(position) = text.find(&query_norm) {
                candidates.push((position, query_norm.clone()));
            } else {
                let (tokens, _) = tokenize_internal(&query_norm);
                for (token, _) in tokens {
                    if let Some(position) = text.find(&token) {
                        candidates.push((position, token));
                        break;
                    }
                }
            }
            for (position, needle) in candidates {
                let better = highlight
                    .as_ref()
                    .map(|(best_pos, _, _)| position < *best_pos)
                    .unwrap_or(true);
                if better {
                    highlight = Some((position, needle.len(), needle));
                }
            }
        }
        if highlight.is_none() {
            let total_chars = text.chars().count();
            let mut head: String = text.chars().take(max_chars).collect();
            if total_chars > max_chars {
                head.push('…');
            }
            return Some(head);
        }
        let (match_start, _, needle) = highlight.unwrap();
        let start_char = text[..match_start].chars().count();
        let total_chars = text.chars().count();
        let start = start_char.saturating_sub(40);
        let end = (start + max_chars).min(total_chars);
        let window: String = text.chars().skip(start).take(end - start).collect();
        let mut out = String::new();
        if start > 0 {
            out.push('…');
        }
        let mut cursor = 0usize;
        if needle.is_empty() {
            out.push_str(&window);
        } else {
            while cursor < window.len() {
                if let Some(relative) = window[cursor..].find(&needle) {
                    let position = cursor + relative;
                    out.push_str(&window[cursor..position]);
                    out.push('\u{1}');
                    out.push_str(&window[position..position + needle.len()]);
                    out.push('\u{2}');
                    cursor = position + needle.len();
                } else {
                    out.push_str(&window[cursor..]);
                    cursor = window.len();
                }
            }
        }
        if end < total_chars {
            out.push('…');
        }
        Some(out)
    }

    pub fn text_for_path(&self, path: &[u8], max_chars: usize) -> Option<String> {
        let id = *self.by_path.get(path)?;
        let doc = self.docs.get(id as usize)?.as_ref()?;
        if !matches!(doc.status, DocStatus::Indexed) || doc.text.is_empty() {
            return None;
        }
        let total = doc.text.chars().count();
        let mut text: String = doc.text.chars().take(max_chars).collect();
        if total > max_chars {
            text.push('…');
        }
        Some(text)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut buffer: Vec<u8> = Vec::new();
        buffer.extend_from_slice(CONTENT_INDEX_MAGIC);
        put_u32(&mut buffer, CONTENT_INDEX_VERSION);
        let docs: Vec<&ContentDoc> = self.docs.iter().flatten().collect();
        if docs.len() > u32::MAX as usize {
            return Err("内容索引文档数量过多".to_string());
        }
        put_u32(&mut buffer, docs.len() as u32);
        for doc in &docs {
            put_bytes(&mut buffer, &doc.path);
            put_u64(&mut buffer, doc.size);
            put_i64(&mut buffer, doc.mtime_ns);
            match &doc.status {
                DocStatus::Indexed => {
                    put_u8(&mut buffer, 0);
                    put_bytes(&mut buffer, b"");
                    put_bytes(&mut buffer, doc.ext.as_bytes());
                    put_u8(&mut buffer, if doc.truncated { 1 } else { 0 });
                    put_u64(&mut buffer, doc.cost);
                    put_bytes(&mut buffer, doc.text.as_bytes());
                }
                DocStatus::Error(reason) => {
                    put_u8(&mut buffer, 1);
                    put_bytes(&mut buffer, reason.as_bytes());
                    put_bytes(&mut buffer, doc.ext.as_bytes());
                    put_u8(&mut buffer, 0);
                    put_u64(&mut buffer, 0);
                    put_bytes(&mut buffer, b"");
                }
                DocStatus::Skipped(reason) => {
                    put_u8(&mut buffer, 2);
                    put_bytes(&mut buffer, reason.as_bytes());
                    put_bytes(&mut buffer, doc.ext.as_bytes());
                    put_u8(&mut buffer, 0);
                    put_u64(&mut buffer, 0);
                    put_bytes(&mut buffer, b"");
                }
            }
        }
        write_term_map(&mut buffer, &self.postings)?;
        write_term_map(&mut buffer, &self.unigrams)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("无法创建内容索引目录 {}: {}", parent.display(), error))?;
        }
        let temp = PathBuf::from(format!("{}.tmp.{}", path.display(), std::process::id()));
        fs::write(&temp, &buffer)
            .map_err(|error| format!("无法写入内容索引 {}: {}", temp.display(), error))?;
        if let Err(error) = fs::rename(&temp, path) {
            let _ = fs::remove_file(&temp);
            return Err(format!("无法替换内容索引 {}: {}", path.display(), error));
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<ContentIndex, String> {
        let data = fs::read(path)
            .map_err(|error| format!("无法读取内容索引 {}: {}", path.display(), error))?;
        let mut reader = ByteReader::new(&data);
        let magic = reader.read_exact(8)?;
        if magic != CONTENT_INDEX_MAGIC {
            return Err("内容索引魔数不匹配".to_string());
        }
        let version = reader.read_u32()?;
        if version != CONTENT_INDEX_VERSION {
            return Err(format!("不支持的内容索引版本: {}", version));
        }
        let count = reader.read_u32()?;
        if count > MAX_LOADED_DOCS {
            return Err("内容索引文档数量超出限制".to_string());
        }
        let mut index = ContentIndex::new();
        for _ in 0..count {
            let path_bytes = reader.read_bytes()?;
            if path_bytes.len() > 1024 * 1024 {
                return Err("内容索引路径过长".to_string());
            }
            if index.by_path.contains_key(&path_bytes) {
                return Err("内容索引包含重复路径".to_string());
            }
            let size = reader.read_u64()?;
            let mtime_ns = reader.read_i64()?;
            let kind = reader.read_u8()?;
            let message = reader.read_bytes()?;
            let ext_bytes = reader.read_bytes()?;
            let ext = String::from_utf8(ext_bytes)
                .map_err(|_| "内容索引扩展名不是 UTF-8".to_string())?;
            let truncated = reader.read_u8()? != 0;
            let stored_cost = reader.read_u64()?;
            let text_bytes = reader.read_bytes()?;
            let (status, text, cost) = match kind {
                0 => {
                    let text = String::from_utf8(text_bytes)
                        .map_err(|_| "内容索引文本不是 UTF-8".to_string())?;
                    (DocStatus::Indexed, text, stored_cost)
                }
                1 => {
                    let reason = String::from_utf8(message)
                        .map_err(|_| "内容索引错误信息不是 UTF-8".to_string())?;
                    (DocStatus::Error(reason), String::new(), 0)
                }
                2 => {
                    let reason = String::from_utf8(message)
                        .map_err(|_| "内容索引跳过原因不是 UTF-8".to_string())?;
                    (DocStatus::Skipped(reason), String::new(), 0)
                }
                _ => return Err("内容索引记录状态无效".to_string()),
            };
            let id = index.docs.len() as u64;
            index.by_path.insert(path_bytes.clone(), id);
            index.used_bytes = index.used_bytes.saturating_add(cost);
            index.docs.push(Some(ContentDoc {
                path: path_bytes,
                size,
                mtime_ns,
                ext,
                status,
                text,
                truncated,
                cost,
            }));
        }
        let doc_count = index.docs.len() as u64;
        index.postings = read_term_map(&mut reader, doc_count)?;
        index.unigrams = read_term_map(&mut reader, doc_count)?;
        Ok(index)
    }
}

fn write_term_map(
    buffer: &mut Vec<u8>,
    map: &HashMap<String, HashMap<u64, Vec<u32>>>,
) -> Result<(), String> {
    if map.len() > u32::MAX as usize {
        return Err("内容索引词项数量过多".to_string());
    }
    put_u32(buffer, map.len() as u32);
    for (term, docs) in map {
        put_bytes(buffer, term.as_bytes());
        if docs.len() > u32::MAX as usize {
            return Err("内容索引倒排列表过长".to_string());
        }
        put_u32(buffer, docs.len() as u32);
        for (doc_id, positions) in docs {
            put_u64(buffer, *doc_id);
            if positions.len() > u32::MAX as usize {
                return Err("内容索引位置列表过长".to_string());
            }
            put_u32(buffer, positions.len() as u32);
            for position in positions {
                put_u32(buffer, *position);
            }
        }
    }
    Ok(())
}

fn read_term_map(
    reader: &mut ByteReader,
    doc_count: u64,
) -> Result<HashMap<String, HashMap<u64, Vec<u32>>>, String> {
    let term_count = reader.read_u32()? as usize;
    if term_count > 10_000_000 {
        return Err("内容索引词项数量超出限制".to_string());
    }
    let mut map: HashMap<String, HashMap<u64, Vec<u32>>> = HashMap::new();
    for _ in 0..term_count {
        let term_bytes = reader.read_bytes()?;
        if term_bytes.len() > 4096 {
            return Err("内容索引词项过长".to_string());
        }
        let term = String::from_utf8(term_bytes)
            .map_err(|_| "内容索引词项不是 UTF-8".to_string())?;
        let docs_count = reader.read_u32()? as usize;
        if docs_count > doc_count as usize {
            return Err("内容索引倒排文档数超出限制".to_string());
        }
        let mut docs: HashMap<u64, Vec<u32>> = HashMap::with_capacity(docs_count);
        for _ in 0..docs_count {
            let doc_id = reader.read_u64()?;
            if doc_id >= doc_count {
                return Err("内容索引倒排引用了无效文档".to_string());
            }
            let position_count = reader.read_u32()? as usize;
            if position_count > 2_000_000 {
                return Err("内容索引位置数量超出限制".to_string());
            }
            let mut positions = Vec::with_capacity(position_count);
            for _ in 0..position_count {
                positions.push(reader.read_u32()?);
            }
            docs.insert(doc_id, positions);
        }
        map.insert(term, docs);
    }
    Ok(map)
}

fn put_u8(buffer: &mut Vec<u8>, value: u8) {
    buffer.push(value);
}

fn put_u32(buffer: &mut Vec<u8>, value: u32) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(buffer: &mut Vec<u8>, value: u64) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn put_i64(buffer: &mut Vec<u8>, value: i64) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn put_bytes(buffer: &mut Vec<u8>, bytes: &[u8]) {
    put_u32(buffer, bytes.len() as u32);
    buffer.extend_from_slice(bytes);
}

struct ByteReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> ByteReader<'a> {
    fn new(data: &'a [u8]) -> ByteReader<'a> {
        ByteReader { data, position: 0 }
    }

    fn read_exact(&mut self, length: usize) -> Result<&'a [u8], String> {
        let end = self
            .position
            .checked_add(length)
            .ok_or_else(|| "内容索引数据损坏".to_string())?;
        if end > self.data.len() {
            return Err("内容索引数据不完整".to_string());
        }
        let slice = &self.data[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let bytes = self.read_exact(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        let bytes = self.read_exact(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_i64(&mut self) -> Result<i64, String> {
        let bytes = self.read_exact(8)?;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_bytes(&mut self) -> Result<Vec<u8>, String> {
        let length = self.read_u32()? as usize;
        if length > MAX_LOADED_FIELD_BYTES {
            return Err("内容索引字段过大".to_string());
        }
        Ok(self.read_exact(length)?.to_vec())
    }
}

enum WorkerReply {
    Text(String),
    Error(String),
}

struct WorkerProcess {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    rx: Receiver<WorkerReply>,
    reader: Option<JoinHandle<()>>,
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct Rlimit {
    rlim_cur: u64,
    rlim_max: u64,
}

#[cfg(target_os = "linux")]
extern "C" {
    fn setrlimit(resource: i32, limit: *const Rlimit) -> i32;
}
#[cfg(target_os = "linux")]
const RLIMIT_CPU: i32 = 0;
#[cfg(target_os = "linux")]
const RLIMIT_AS: i32 = 9;
#[cfg(target_os = "linux")]
const PRIO_PROCESS: i32 = 0;

#[cfg(target_os = "linux")]
extern "C" {
    fn setpriority(which: i32, who: u32, priority: i32) -> i32;
}

impl WorkerProcess {
    fn spawn(timeout_secs: u64, memory_mb: u64, nice: u64) -> Result<WorkerProcess, String> {
        #[cfg(not(target_os = "linux"))]
        let _ = (timeout_secs, memory_mb, nice);
        let executable = env::current_exe()
            .map_err(|error| format!("无法获取当前可执行文件路径: {}", error))?;
        let mut command = Command::new(executable);
        command.arg("--content-worker");
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            let memory_bytes = memory_mb.max(32).saturating_mul(1024 * 1024);
            let cpu_seconds = timeout_secs.saturating_mul(2).saturating_add(5).max(5);
            let nice_value = nice.min(19) as i32;
            unsafe {
                command.pre_exec(move || {
                    let memory = Rlimit {
                        rlim_cur: memory_bytes,
                        rlim_max: memory_bytes,
                    };
                    let _ = setrlimit(RLIMIT_AS, &memory);
                    let cpu = Rlimit {
                        rlim_cur: cpu_seconds,
                        rlim_max: cpu_seconds,
                    };
                    let _ = setrlimit(RLIMIT_CPU, &cpu);
                    let _ = setpriority(PRIO_PROCESS, 0, nice_value);
                    Ok(())
                });
            }
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("无法启动内容解析进程: {}", error))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "内容解析进程没有 stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "内容解析进程没有 stdout".to_string())?;
        let (tx, rx): (Sender<WorkerReply>, Receiver<WorkerReply>) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        let reply = if let Some(hex) = trimmed.strip_prefix("OK ") {
                            match hex_decode(hex)
                                .ok()
                                .and_then(|bytes| String::from_utf8(bytes).ok())
                            {
                                Some(text) => WorkerReply::Text(text),
                                None => WorkerReply::Error("内容解析进程返回了无效文本".to_string()),
                            }
                        } else if let Some(hex) = trimmed.strip_prefix("ERR ") {
                            let message = hex_decode(hex)
                                .ok()
                                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                                .unwrap_or_else(|| "内容解析进程返回错误".to_string());
                            WorkerReply::Error(message)
                        } else {
                            WorkerReply::Error("内容解析进程返回了未知响应".to_string())
                        };
                        if tx.send(reply).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(WorkerReply::Error(format!(
                            "读取内容解析进程失败: {}",
                            error
                        )));
                        break;
                    }
                }
            }
        });
        Ok(WorkerProcess {
            child,
            stdin: BufWriter::new(stdin),
            rx,
            reader: Some(reader),
        })
    }

    fn request(&mut self, path: &Path, ext: &str, timeout_secs: u64) -> Result<WorkerReply, String> {
        let request = format!("EXTRACT {} {}\n", ext, hex_encode(&path_to_bytes(path)));
        self.stdin
            .write_all(request.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|_| "无法向内容解析进程发送任务（进程可能已退出）".to_string())?;
        match self.rx.recv_timeout(Duration::from_secs(timeout_secs.max(1))) {
            Ok(reply) => Ok(reply),
            Err(RecvTimeoutError::Timeout) => {
                Err(format!("内容解析超时（超过 {} 秒）", timeout_secs.max(1)))
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err("内容解析进程崩溃或意外退出".to_string())
            }
        }
    }
}

struct Worker {
    process: Option<WorkerProcess>,
    timeout_secs: u64,
    memory_mb: u64,
    nice: u64,
}

impl Worker {
    fn new(timeout_secs: u64, memory_mb: u64, nice: u64) -> Worker {
        Worker {
            process: None,
            timeout_secs,
            memory_mb,
            nice,
        }
    }

    fn extract(&mut self, path: &Path, ext: &str) -> Result<String, String> {
        let timeout_secs = self.timeout_secs;
        for attempt in 0..2 {
            if self.process.is_none() {
                self.process = Some(WorkerProcess::spawn(
                    self.timeout_secs,
                    self.memory_mb,
                    self.nice,
                )?);
            }
            let result = self
                .process
                .as_mut()
                .unwrap()
                .request(path, ext, timeout_secs);
            match result {
                Ok(WorkerReply::Text(text)) => return Ok(text),
                Ok(WorkerReply::Error(message)) => return Err(message),
                Err(transport) => {
                    self.process = None;
                    // 空闲 worker 被杀/崩溃时自动重启并重试一次当前文件；真实超时不重试。
                    if attempt == 0 && !transport.contains("超时") {
                        continue;
                    }
                    return Err(transport);
                }
            }
        }
        Err("内容解析进程不可用".to_string())
    }
}

struct WorkerPool {
    workers: Mutex<Vec<Worker>>,
    size: usize,
    timeout_secs: u64,
    memory_mb: u64,
    nice: u64,
}

impl WorkerPool {
    fn new(size: usize, timeout_secs: u64, memory_mb: u64, nice: u64) -> WorkerPool {
        WorkerPool {
            workers: Mutex::new(Vec::new()),
            size: size.max(1).min(16),
            timeout_secs,
            memory_mb,
            nice,
        }
    }

    fn acquire(&self) -> Worker {
        let existing = self
            .workers
            .lock()
            .ok()
            .and_then(|mut pool| pool.pop());
        existing.unwrap_or_else(|| Worker::new(self.timeout_secs, self.memory_mb, self.nice))
    }

    fn release(&self, worker: Worker) {
        if let Ok(mut pool) = self.workers.lock() {
            if pool.len() < self.size {
                pool.push(worker);
            }
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub struct ContentService {
    pub config: ContentConfig,
    pub data_dir: PathBuf,
    index: RwLock<ContentIndex>,
    scanning: AtomicBool,
    scan_requested: AtomicBool,
    event_scan_requested: AtomicBool,
    paused: AtomicBool,
    stopped: AtomicBool,
    manager_done: AtomicBool,
    retry_paths: Mutex<Vec<Vec<u8>>>,
    generation: AtomicU64,
    scan_count: AtomicU64,
    last_scan_unix: AtomicU64,
    last_scan_ms: AtomicU64,
    last_error: Mutex<String>,
}

impl ContentService {
    pub fn content_dir(data_dir: &Path) -> PathBuf {
        data_dir.join("content")
    }

    pub fn index_path(data_dir: &Path) -> PathBuf {
        ContentService::content_dir(data_dir).join("index.bin")
    }

    pub fn load(config: ContentConfig, data_dir: PathBuf) -> Arc<ContentService> {
        let path = ContentService::index_path(&data_dir);
        let index = if path.exists() {
            match ContentIndex::load(&path) {
                Ok(value) => value,
                Err(error) => {
                    eprintln!(
                        "[ksearchd] content: 无法加载内容索引（将重新构建）: {}",
                        error
                    );
                    ContentIndex::new()
                }
            }
        } else {
            ContentIndex::new()
        };
        Arc::new(ContentService {
            config,
            data_dir,
            index: RwLock::new(index),
            scanning: AtomicBool::new(false),
            scan_requested: AtomicBool::new(false),
            event_scan_requested: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            manager_done: AtomicBool::new(false),
            retry_paths: Mutex::new(Vec::new()),
            generation: AtomicU64::new(0),
            scan_count: AtomicU64::new(0),
            last_scan_unix: AtomicU64::new(0),
            last_scan_ms: AtomicU64::new(0),
            last_error: Mutex::new(String::new()),
        })
    }

    pub fn index_read(&self) -> RwLockReadGuard<'_, ContentIndex> {
        self.index
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn index_write(&self) -> std::sync::RwLockWriteGuard<'_, ContentIndex> {
        self.index
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<ContentMatch> {
        self.index_read().search(query, limit)
    }

    pub fn search_paths(&self, query: &str) -> HashSet<Vec<u8>> {
        self.index_read().search_paths(query)
    }

    pub fn preview(&self, path: &[u8], max_chars: usize) -> Option<String> {
        self.index_read().text_for_path(path, max_chars)
    }

    pub fn preview_with_queries(
        &self,
        path: &[u8],
        content_queries: &[String],
        max_chars: usize,
    ) -> Option<String> {
        self.index_read().preview_text(path, content_queries, max_chars)
    }

    pub fn request_scan(&self) {
        self.scan_requested.store(true, Ordering::SeqCst);
    }

    pub fn notify_change(&self) {
        self.event_scan_requested.store(true, Ordering::SeqCst);
    }

    pub fn request_retry(&self, path: Vec<u8>) {
        if let Ok(mut queue) = self.retry_paths.lock() {
            if !queue.iter().any(|existing| existing == &path) {
                queue.push(path);
            }
        }
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    pub fn manager_done(&self) -> bool {
        self.manager_done.load(Ordering::SeqCst)
    }

    /// 判断路径是否位于任一内容目录内（用于把 inotify/对账事件转成内容重扫触发）。
    pub fn affects_path(&self, path: &[u8]) -> bool {
        for dir in &self.config.dirs {
            let dir_bytes = path_to_bytes(dir);
            if path == dir_bytes.as_slice() {
                return true;
            }
            if path.starts_with(&dir_bytes)
                && (dir_bytes == b"/" || path.get(dir_bytes.len()) == Some(&b'/'))
            {
                return true;
            }
        }
        false
    }

    /// 清空内容索引并立即触发重扫（供 CONTENT_RESET 使用）。
    pub fn reset_index(&self) -> Result<(), String> {
        {
            let mut index = self.index_write();
            *index = ContentIndex::new();
        }
        {
            let index = self.index_read();
            index.save(&ContentService::index_path(&self.data_dir))?;
        }
        self.request_scan();
        Ok(())
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    pub fn status_lines(&self) -> Vec<String> {
        let (indexed, errors, skipped, used, error_docs, skipped_docs) = {
            let index = self.index_read();
            let (indexed, errors, skipped) = index.counts();
            (
                indexed,
                errors,
                skipped,
                index.used_bytes(),
                index.error_docs(),
                index.skipped_docs(),
            )
        };
        let last_error = self
            .last_error
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default();
        let mut lines = vec![
            "content_enabled=true".to_string(),
            format!("content_scanning={}", self.scanning.load(Ordering::Relaxed)),
            format!("content_generation={}", self.generation.load(Ordering::Relaxed)),
            format!("content_scan_count={}", self.scan_count.load(Ordering::Relaxed)),
            format!("content_indexed={}", indexed),
            format!("content_errors={}", errors),
            format!("content_skipped={}", skipped),
            format!("content_used_bytes={}", used),
            format!("content_quota_bytes={}", self.config.max_index_bytes),
            format!("content_types={}", self.config.types.join(",")),
            format!(
                "content_unsupported_types={}",
                content_extract::UNSUPPORTED_TYPES.join(",")
            ),
            format!("content_dir_count={}", self.config.dirs.len()),
            format!("content_workers={}", self.config.workers),
            format!("content_worker_nice={}", self.config.worker_nice),
            format!("content_throttle_ms={}", self.config.throttle_ms),
            format!(
                "content_last_scan_unix={}",
                self.last_scan_unix.load(Ordering::Relaxed)
            ),
            format!(
                "content_last_scan_ms={}",
                self.last_scan_ms.load(Ordering::Relaxed)
            ),
            format!("content_last_error={}", one_line(&last_error)),
        ];
        for (index, dir) in self.config.dirs.iter().enumerate() {
            lines.push(format!(
                "content_dir[{}].path={}",
                index,
                one_line(&dir.to_string_lossy())
            ));
        }
        for (index, (path, reason)) in error_docs.iter().take(20).enumerate() {
            lines.push(format!(
                "content_error[{}].path={}",
                index,
                one_line(&String::from_utf8_lossy(path))
            ));
            lines.push(format!(
                "content_error[{}].reason={}",
                index,
                one_line(reason)
            ));
        }
        for (index, (path, reason)) in skipped_docs.iter().take(20).enumerate() {
            lines.push(format!(
                "content_skip[{}].path={}",
                index,
                one_line(&String::from_utf8_lossy(path))
            ));
            lines.push(format!(
                "content_skip[{}].reason={}",
                index,
                one_line(reason)
            ));
        }
        lines
    }

    pub fn spawn_manager(service: Arc<ContentService>) {
        thread::spawn(move || manager_loop(service));
    }
}

fn collect_files(
    root: &Path,
    data_dir: &Path,
    types: &[String],
    out: &mut HashMap<Vec<u8>, (u64, i64, String)>,
) -> Result<(), String> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(current) = stack.pop() {
        if current == data_dir || current.starts_with(data_dir) {
            continue;
        }
        let entries = match fs::read_dir(&current) {
            Ok(value) => value,
            Err(error) => {
                if current == root {
                    return Err(format!("无法读取内容目录 {}: {}", root.display(), error));
                }
                continue;
            }
        };
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(value) => value,
                Err(_) => continue,
            };
            let path = entry.path();
            if file_type.is_dir() {
                if path == data_dir || path.starts_with(data_dir) {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                let ext = match path.extension().and_then(|value| value.to_str()) {
                    Some(value) => value.to_ascii_lowercase(),
                    None => continue,
                };
                if !types.iter().any(|wanted| wanted == &ext) {
                    continue;
                }
                let metadata = match fs::metadata(&path) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                let mtime_ns = metadata
                    .modified()
                    .map(system_time_to_ns)
                    .unwrap_or(0);
                out.insert(
                    path_to_bytes(&path),
                    (metadata.len(), mtime_ns, ext),
                );
            }
        }
    }
    Ok(())
}

fn store_extracted(
    service: &Arc<ContentService>,
    path: Vec<u8>,
    size: u64,
    mtime_ns: i64,
    ext: String,
    raw: String,
) {
    let normalized = normalize_text(&raw);
    let (text, text_truncated) = truncate_text_bytes(&normalized, MAX_DOC_TEXT_BYTES);
    let (tokens, token_truncated) = tokenize_capped(&text);
    let cost = doc_cost(path.len(), ext.len(), text.len(), tokens.len());
    let mut index = service.index_write();
    let old_cost = index.cost_of(&path);
    let quota = service.config.max_index_bytes;
    let fits = quota == 0
        || index
            .used_bytes()
            .saturating_sub(old_cost)
            .saturating_add(cost)
            <= quota;
    if fits {
        index.upsert_prepared(
            path,
            size,
            mtime_ns,
            ext,
            text,
            text_truncated || token_truncated,
            tokens,
            cost,
        );
    } else {
        index.set_status(
            path,
            size,
            mtime_ns,
            ext,
            DocStatus::Skipped(format!("超出内容索引配额 {} 字节", quota)),
        );
    }
}

fn store_error(
    service: &Arc<ContentService>,
    path: Vec<u8>,
    size: u64,
    mtime_ns: i64,
    ext: String,
    reason: String,
) {
    let mut index = service.index_write();
    index.set_status(path, size, mtime_ns, ext, DocStatus::Error(reason));
}

fn process_task(
    service: &Arc<ContentService>,
    worker: &mut Worker,
    path: Vec<u8>,
    size: u64,
    mtime_ns: i64,
    ext: String,
) {
    let fs_path = bytes_to_path(&path);
    match worker.extract(&fs_path, &ext) {
        Ok(raw) => store_extracted(service, path, size, mtime_ns, ext, raw),
        Err(reason) => {
            let parsed_reason = one_line(&reason);
            eprintln!(
                "[ksearchd] content parse failed {}: {}",
                fs_path.display(),
                parsed_reason
            );
            store_error(service, path, size, mtime_ns, ext, parsed_reason);
        }
    }
    if service.config.throttle_ms > 0 {
        thread::sleep(Duration::from_millis(service.config.throttle_ms.min(60_000)));
    }
}

fn scan_once(service: &Arc<ContentService>, pool: &WorkerPool) -> Result<bool, String> {
    let config = &service.config;
    let mut current: HashMap<Vec<u8>, (u64, i64, String)> = HashMap::new();
    for dir in &config.dirs {
        collect_files(dir, &service.data_dir, &config.types, &mut current)?;
    }
    let current_keys: HashSet<Vec<u8>> = current.keys().cloned().collect();
    let mut changed = false;
    {
        let mut index = service.index_write();
        if index.remove_missing(&current_keys) > 0 {
            changed = true;
        }
    }
    let mut paths: Vec<Vec<u8>> = current.keys().cloned().collect();
    paths.sort();
    let mut tasks: Vec<(Vec<u8>, u64, i64, String)> = Vec::new();
    for path in paths {
        if service.paused.load(Ordering::SeqCst) {
            service.scan_requested.store(true, Ordering::SeqCst);
            break;
        }
        let (size, mtime_ns, ext) = match current.get(&path) {
            Some(value) => value.clone(),
            None => continue,
        };
        let old_meta = service.index_read().lookup_meta(&path);
        if let Some((old_size, old_mtime)) = old_meta {
            if old_size == size && old_mtime == mtime_ns {
                continue;
            }
        }
        if size > config.max_file_size {
            let mut index = service.index_write();
            index.set_status(
                path,
                size,
                mtime_ns,
                ext,
                DocStatus::Skipped(format!(
                    "文件大小 {} 字节超过上限 {} 字节",
                    size, config.max_file_size
                )),
            );
            changed = true;
            continue;
        }
        tasks.push((path, size, mtime_ns, ext));
    }
    if !tasks.is_empty() && !service.paused.load(Ordering::SeqCst) {
        let task_count = tasks.len();
        let queue: Mutex<VecDeque<(Vec<u8>, u64, i64, String)>> =
            Mutex::new(VecDeque::from(tasks));
        let worker_count = pool.size.min(task_count).max(1);
        let any_changed = AtomicBool::new(false);
        thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| {
                    let mut worker = pool.acquire();
                    loop {
                        if service.stopped.load(Ordering::SeqCst) {
                            break;
                        }
                        if service.paused.load(Ordering::SeqCst) {
                            service.scan_requested.store(true, Ordering::SeqCst);
                            break;
                        }
                        let task = match queue.lock() {
                            Ok(mut guard) => guard.pop_front(),
                            Err(_) => None,
                        };
                        let (path, size, mtime_ns, ext) = match task {
                            Some(value) => value,
                            None => break,
                        };
                        process_task(service, &mut worker, path, size, mtime_ns, ext);
                        any_changed.store(true, Ordering::SeqCst);
                    }
                    pool.release(worker);
                });
            }
        });
        if any_changed.load(Ordering::SeqCst) {
            changed = true;
        }
    }
    if changed {
        let index = service.index_read();
        index.save(&ContentService::index_path(&service.data_dir))?;
    }
    Ok(changed)
}

fn retry_paths(
    service: &Arc<ContentService>,
    pool: &WorkerPool,
    paths: Vec<Vec<u8>>,
) -> Result<bool, String> {
    let config = &service.config;
    let mut changed = false;
    for path in paths {
        if service.stopped.load(Ordering::SeqCst) {
            break;
        }
        if service.paused.load(Ordering::SeqCst) {
            service.request_retry(path);
            continue;
        }
        if !service.affects_path(&path) {
            continue;
        }
        let fs_path = bytes_to_path(&path);
        let ext = match fs_path.extension().and_then(|value| value.to_str()) {
            Some(value) => value.to_ascii_lowercase(),
            None => continue,
        };
        if !config.types.iter().any(|wanted| wanted == &ext) {
            continue;
        }
        let metadata = match fs::metadata(&fs_path) {
            Ok(value) if value.is_file() => value,
            _ => {
                let mut index = service.index_write();
                index.remove(&path);
                changed = true;
                continue;
            }
        };
        let size = metadata.len();
        let mtime_ns = metadata.modified().map(system_time_to_ns).unwrap_or(0);
        if size > config.max_file_size {
            let mut index = service.index_write();
            index.set_status(
                path,
                size,
                mtime_ns,
                ext,
                DocStatus::Skipped(format!(
                    "文件大小 {} 字节超过上限 {} 字节",
                    size, config.max_file_size
                )),
            );
            changed = true;
            continue;
        }
        let mut worker = pool.acquire();
        process_task(service, &mut worker, path, size, mtime_ns, ext);
        pool.release(worker);
        changed = true;
    }
    if changed {
        let index = service.index_read();
        index.save(&ContentService::index_path(&service.data_dir))?;
    }
    Ok(changed)
}

fn manager_loop(service: Arc<ContentService>) {
    let pool = WorkerPool::new(
        service.config.workers,
        service.config.parse_timeout_secs,
        service.config.worker_memory_mb,
        service.config.worker_nice,
    );
    let mut first = true;
    let mut last_scan = Instant::now();
    loop {
        if service.stopped.load(Ordering::Relaxed) {
            break;
        }
        if service.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        let retries: Vec<Vec<u8>> = match service.retry_paths.lock() {
            Ok(mut queue) => std::mem::take(&mut *queue),
            Err(_) => Vec::new(),
        };
        if !retries.is_empty() {
            service.scanning.store(true, Ordering::SeqCst);
            let started = Instant::now();
            match retry_paths(&service, &pool, retries) {
                Ok(_) => {
                    service.scan_count.fetch_add(1, Ordering::SeqCst);
                    service.generation.fetch_add(1, Ordering::SeqCst);
                    service
                        .last_scan_unix
                        .store(unix_now(), Ordering::Relaxed);
                    service
                        .last_scan_ms
                        .store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                    if let Ok(mut last_error) = service.last_error.lock() {
                        last_error.clear();
                    }
                }
                Err(error) => {
                    eprintln!("[ksearchd] content retry failed: {}", error);
                    if let Ok(mut last_error) = service.last_error.lock() {
                        *last_error = one_line(&error);
                    }
                }
            }
            service.scanning.store(false, Ordering::SeqCst);
        }
        let requested = service.scan_requested.swap(false, Ordering::SeqCst);
        let event_pending = service.event_scan_requested.load(Ordering::SeqCst);
        let event_ready =
            event_pending && last_scan.elapsed() >= Duration::from_millis(400);
        let periodic = service.config.scan_interval_secs > 0
            && last_scan.elapsed() >= Duration::from_secs(service.config.scan_interval_secs);
        if first || requested || periodic || event_ready {
            first = false;
            if event_pending {
                service.event_scan_requested.store(false, Ordering::SeqCst);
            }
            service.scanning.store(true, Ordering::SeqCst);
            let started = Instant::now();
            let result = scan_once(&service, &pool);
            service.scanning.store(false, Ordering::SeqCst);
            last_scan = Instant::now();
            service.scan_count.fetch_add(1, Ordering::SeqCst);
            service.generation.fetch_add(1, Ordering::SeqCst);
            service
                .last_scan_unix
                .store(unix_now(), Ordering::Relaxed);
            service
                .last_scan_ms
                .store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
            match result {
                Ok(_) => {
                    if let Ok(mut last_error) = service.last_error.lock() {
                        last_error.clear();
                    }
                    let (indexed, errors, skipped, used) = {
                        let index = service.index_read();
                        let (indexed, errors, skipped) = index.counts();
                        (indexed, errors, skipped, index.used_bytes())
                    };
                    eprintln!(
                        "[ksearchd] content scan done: indexed={} errors={} skipped={} used_bytes={} dirs={} workers={}",
                        indexed,
                        errors,
                        skipped,
                        used,
                        service.config.dirs.len(),
                        service.config.workers
                    );
                }
                Err(error) => {
                    eprintln!("[ksearchd] content scan failed: {}", error);
                    if let Ok(mut last_error) = service.last_error.lock() {
                        *last_error = one_line(&error);
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
    service.manager_done.store(true, Ordering::SeqCst);
}

/// 独立解析进程入口（由 ksearchd --content-worker 调用）。
pub fn run_worker() -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    loop {
        let mut line = String::new();
        let count = reader
            .read_line(&mut line)
            .map_err(|error| format!("读取 worker 请求失败: {}", error))?;
        if count == 0 {
            break;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "QUIT" {
            break;
        }
        if line == "PING" {
            writeln!(writer, "PONG").map_err(|error| error.to_string())?;
            writer.flush().map_err(|error| error.to_string())?;
            continue;
        }
        if let Some(rest) = line.strip_prefix("EXTRACT ") {
            let mut parts = rest.split_whitespace();
            let ext = parts.next().unwrap_or("").to_string();
            let path_hex = parts.next().unwrap_or("");
            let response = match hex_decode(path_hex) {
                Ok(path_bytes) => {
                    let path = bytes_to_path(&path_bytes);
                    if let Ok(raw_delay) = env::var("KSEARCH_CONTENT_WORKER_DELAY_MS") {
                        if let Ok(delay) = raw_delay.trim().parse::<u64>() {
                            if delay > 0 {
                                thread::sleep(Duration::from_millis(delay.min(60_000)));
                            }
                        }
                    }
                    match content_extract::extract_text(&path, &ext) {
                        Ok(text) => format!("OK {}", hex_encode(text.as_bytes())),
                        Err(error) => {
                            format!("ERR {}", hex_encode(one_line(&error).as_bytes()))
                        }
                    }
                }
                Err(error) => format!("ERR {}", hex_encode(error.as_bytes())),
            };
            writeln!(writer, "{}", response).map_err(|error| error.to_string())?;
            writer.flush().map_err(|error| error.to_string())?;
        } else {
            writeln!(
                writer,
                "ERR {}",
                hex_encode("unknown request".as_bytes())
            )
            .map_err(|error| error.to_string())?;
            writer.flush().map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, text: &str) -> ContentDoc {
        let normalized = normalize_text(text);
        let (tokens, truncated) = tokenize_capped(&normalized);
        let cost = doc_cost(path.len(), 3, normalized.len(), tokens.len());
        ContentDoc {
            path: path.as_bytes().to_vec(),
            size: text.len() as u64,
            mtime_ns: 1,
            ext: "txt".to_string(),
            status: DocStatus::Indexed,
            text: normalized,
            truncated,
            cost,
        }
    }

    fn insert(index: &mut ContentIndex, path: &str, text: &str) {
        let _ = entry(path, text);
        index.upsert_indexed(
            path.as_bytes().to_vec(),
            text.len() as u64,
            1,
            "txt".to_string(),
            normalize_text(text),
            false,
        );
    }

    #[test]
    fn normalize_and_tokenize_chinese_and_words() {
        assert_eq!(normalize_text("  ＡＢＣ  Report\n"), "abc report");
        let tokens = tokenize_positions("年度预算报告 annual report 2026");
        let terms: Vec<&str> = tokens.iter().map(|(term, _)| term.as_str()).collect();
        assert_eq!(
            terms,
            vec!["年度", "度预", "预算", "算报", "报告", "annual", "report", "2026"]
        );
        assert!(tokens.windows(2).all(|pair| pair[1].1 == pair[0].1 + 1));
    }

    #[test]
    fn phrase_search_uses_positions_and_fallback_single_cjk() {
        let mut index = ContentIndex::new();
        insert(&mut index, "/a.txt", "年度预算报告 项目计划 annual report 2026");
        insert(&mut index, "/b.txt", "年度报告 annual budget report");
        insert(&mut index, "/c.txt", "报 单");

        let hits = index.search("预算报告", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, b"/a.txt");
        assert!(hits[0].snippet.contains("预算报告"), "{}", hits[0].snippet);

        let hits = index.search("annual report", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, b"/a.txt");

        let hits = index.search("annual budget report", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, b"/b.txt");

        // 单字查询走归一化文本回退扫描
        let hits = index.search("单", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, b"/c.txt");
        let paths = index.search_paths("预算");
        assert!(paths.contains(b"/a.txt".as_ref()));
        assert!(!paths.contains(b"/b.txt".as_ref()));

        assert!(index.remove(b"/a.txt"));
        assert!(index.search("预算", 10).is_empty());
        assert_eq!(index.search("年度", 10).len(), 1);
    }

    #[test]
    fn search_ranks_more_occurrences_first() {
        let mut index = ContentIndex::new();
        insert(&mut index, "/one.txt", "年度预算说明");
        insert(&mut index, "/many.txt", "预算 预算 预算 年度预算报告 预算");
        let hits = index.search("预算", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, b"/many.txt");
        assert!(hits[0].score > hits[1].score);
        let hits = index.search("年度预算报告", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, b"/many.txt");
    }

    #[test]
    fn single_cjk_wildcard_regex_proximity_queries() {
        let mut index = ContentIndex::new();
        insert(&mut index, "/a.txt", "年度预算报告 项目计划 annual report");
        insert(&mut index, "/b.txt", "报告草稿 预算 年度说明");
        insert(&mut index, "/c.txt", "预算 中间很多无关词语 报告");
        let names = |hits: Vec<ContentMatch>| -> Vec<String> {
            hits.into_iter()
                .map(|hit| String::from_utf8(hit.path).unwrap())
                .collect()
        };
        let single = names(index.search("报", 10));
        assert_eq!(single.len(), 3, "single={:?}", single);

        let wildcard = names(index.search("rep*", 10));
        assert_eq!(wildcard, vec!["/a.txt".to_string()]);

        let regex = names(index.search("re:预算.{0,2}报告", 10));
        assert_eq!(regex, vec!["/a.txt".to_string()]);

        let prox = names(index.search("\"预算 报告\"~2", 10));
        assert_eq!(prox, vec!["/a.txt".to_string()]);
        assert!(index.search("\"预算 报告\"", 10).is_empty());
    }

    #[test]
    fn preview_marks_content_match_context() {
        let mut index = ContentIndex::new();
        insert(&mut index, "/p.txt", "前文 年度预算报告 项目计划 后文");
        let marked = index
            .preview_text(b"/p.txt", &["预算".to_string()], 200)
            .unwrap();
        assert!(marked.contains('\u{1}'), "marked={:?}", marked);
        assert!(marked.contains("预算"));
        assert!(marked.contains('\u{2}'));
        let plain = index.preview_text(b"/p.txt", &[], 200).unwrap();
        assert!(!plain.contains('\u{1}'));
        assert!(plain.starts_with("前文"));
        assert!(index.preview_text(b"/missing.txt", &[], 100).is_none());
    }

    #[test]
    fn save_load_round_trip_keeps_status_and_postings() {
        let temp = env::temp_dir().join(format!(
            "ksearch_content_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let path = temp.join("index.bin");
        let mut index = ContentIndex::new();
        insert(&mut index, "/a.txt", "项目计划 预算报告");
        index.set_status(
            "/bad.pdf".as_bytes().to_vec(),
            10,
            2,
            "pdf".to_string(),
            DocStatus::Error("PDF 解析失败".to_string()),
        );
        index.set_status(
            "/big.txt".as_bytes().to_vec(),
            999999,
            3,
            "txt".to_string(),
            DocStatus::Skipped("超过大小上限".to_string()),
        );
        index.save(&path).unwrap();
        let loaded = ContentIndex::load(&path).unwrap();
        assert_eq!(loaded.counts(), (1, 1, 1));
        assert_eq!(loaded.used_bytes(), index.used_bytes());
        let hits = loaded.search("项目计划", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, b"/a.txt");
        let single = loaded.search("预", 10);
        assert_eq!(single.len(), 1, "unigram postings should load from v2 index");
        let errors = loaded.error_docs();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].1, "PDF 解析失败");
        assert_eq!(loaded.skipped_docs().len(), 1);
        assert!(ContentIndex::load(&temp.join("missing.bin")).is_err());
        fs::write(&path, b"broken").unwrap();
        assert!(ContentIndex::load(&path).is_err());
        fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn remove_missing_and_quota_accounting() {
        let mut index = ContentIndex::new();
        insert(&mut index, "/a.txt", "alpha beta");
        insert(&mut index, "/b.txt", "gamma delta");
        let used_before = index.used_bytes();
        assert!(used_before > 0);
        let mut current = HashSet::new();
        current.insert(b"/a.txt".to_vec());
        assert_eq!(index.remove_missing(&current), 1);
        assert!(index.used_bytes() < used_before);
        assert!(index.lookup_meta(b"/b.txt").is_none());
        assert!(index.lookup_meta(b"/a.txt").is_some());
    }
}
