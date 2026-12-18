use crate::index::{contains_folded, fold_bytes};
use regex::Regex;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Term {
    Literal(String),
    Wildcard(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CmpOp {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    Ext(Vec<String>),
    Type { files: bool, dirs: bool },
    Size { op: CmpOp, bytes: u64 },
    Modified { op: CmpOp, day: i64 },
    Path(String),
    Regex(String),
    Content(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Term(Term),
    Filter(Filter),
    MatchAll,
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Path,
    Size,
    Modified,
    Type,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedQuery {
    pub expr: Expr,
    pub sort: Option<SortKey>,
    pub descending: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    Word { quoted: bool },
    LParen,
    RParen,
    Or,
    Not,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    text: String,
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                tokens.push(Token { kind: TokenKind::LParen, text: "(".to_string() });
                i += 1;
            }
            ')' => {
                tokens.push(Token { kind: TokenKind::RParen, text: ")".to_string() });
                i += 1;
            }
            '|' => {
                tokens.push(Token { kind: TokenKind::Or, text: "|".to_string() });
                i += 1;
            }
            '!' => {
                tokens.push(Token { kind: TokenKind::Not, text: "!".to_string() });
                i += 1;
            }
            _ => {
                let mut text = String::new();
                let mut quoted = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch.is_whitespace() || ch == '(' || ch == ')' || ch == '|' || ch == '!' {
                        break;
                    }
                    if ch == '"' {
                        quoted = true;
                        i += 1;
                        let mut closed = false;
                        while i < chars.len() {
                            let inner = chars[i];
                            if inner == '\\' && i + 1 < chars.len() {
                                let next = chars[i + 1];
                                match next {
                                    '"' | '\\' => {
                                        text.push(next);
                                        i += 2;
                                        continue;
                                    }
                                    _ => {
                                        text.push(inner);
                                        i += 1;
                                        continue;
                                    }
                                }
                            }
                            if inner == '"' {
                                closed = true;
                                i += 1;
                                break;
                            }
                            text.push(inner);
                            i += 1;
                        }
                        if !closed {
                            return Err("查询里的双引号没有闭合".to_string());
                        }
                        continue;
                    }
                    text.push(ch);
                    i += 1;
                }
                if !text.is_empty() || quoted {
                    tokens.push(Token {
                        kind: TokenKind::Word { quoted },
                        text,
                    });
                }
            }
        }
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
    sort: Option<SortKey>,
    descending: bool,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.position).cloned();
        if token.is_some() {
            self.position += 1;
        }
        token
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut parts = vec![self.parse_and()?];
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Or)) {
            self.next();
            parts.push(self.parse_and()?);
        }
        if parts.len() == 1 {
            Ok(parts.remove(0))
        } else {
            Ok(Expr::Or(parts))
        }
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut parts = Vec::new();
        loop {
            match self.peek().map(|t| &t.kind) {
                None | Some(TokenKind::RParen) | Some(TokenKind::Or) => break,
                _ => parts.push(self.parse_unary()?),
            }
        }
        if parts.is_empty() {
            Err("查询条件不完整".to_string())
        } else if parts.len() == 1 {
            Ok(parts.remove(0))
        } else {
            Ok(Expr::And(parts))
        }
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek().map(|t| t.kind.clone()) {
            Some(TokenKind::Not) => {
                self.next();
                Ok(Expr::Not(Box::new(self.parse_unary()?)))
            }
            Some(TokenKind::LParen) => {
                self.next();
                let expr = self.parse_or()?;
                match self.next() {
                    Some(Token { kind: TokenKind::RParen, .. }) => Ok(expr),
                    _ => Err("查询里的括号没有闭合".to_string()),
                }
            }
            Some(TokenKind::Word { .. }) => self.parse_atom(),
            _ => Err("查询条件不完整".to_string()),
        }
    }

    fn parse_atom(&mut self) -> Result<Expr, String> {
        let token = self
            .next()
            .ok_or_else(|| "查询条件不完整".to_string())?;
        let quoted = matches!(token.kind, TokenKind::Word { quoted: true });
        let text = token.text;

        if let Some(colon) = text.find(':') {
            let name = text[..colon].to_ascii_lowercase();
            let value = text[colon + 1..].to_string();
            match name.as_str() {
                "ext" => return parse_ext(&value).map(Expr::Filter),
                "type" => return parse_type(&value).map(Expr::Filter),
                "size" => return parse_size(&value).map(Expr::Filter),
                "dm" => return parse_modified(&value).map(Expr::Filter),
                "path" => {
                    if value.is_empty() {
                        return Err("path: 后面需要路径关键字".to_string());
                    }
                    return Ok(Expr::Filter(Filter::Path(value)));
                }
                "regex" => {
                    if value.is_empty() {
                        return Err("regex: 后面需要正则表达式；含空格或 | ! ( ) 时请加双引号".to_string());
                    }
                    if let Err(error) = Regex::new(&value) {
                        return Err(format!("正则表达式无效: {}", error));
                    }
                    return Ok(Expr::Filter(Filter::Regex(value)));
                }
                "content" => {
                    if value.trim().is_empty() {
                        return Err("content: 后面需要内容关键词；含空格时请加双引号".to_string());
                    }
                    return Ok(Expr::Filter(Filter::Content(value)));
                }
                "sort" => {
                    self.sort = Some(match value.to_ascii_lowercase().as_str() {
                        "name" => SortKey::Name,
                        "path" => SortKey::Path,
                        "size" => SortKey::Size,
                        "dm" | "modified" | "time" | "date" => SortKey::Modified,
                        "type" => SortKey::Type,
                        other => {
                            return Err(format!(
                                "未知的 sort 字段 \"{}\"，可用 name/path/size/dm/type",
                                other
                            ))
                        }
                    });
                    return Ok(Expr::MatchAll);
                }
                "order" => {
                    self.descending = match value.to_ascii_lowercase().as_str() {
                        "asc" | "ascending" => false,
                        "desc" | "descending" => true,
                        other => {
                            return Err(format!("未知的 order 值 \"{}\"，可用 asc 或 desc", other))
                        }
                    };
                    return Ok(Expr::MatchAll);
                }
                _ => {}
            }
        }

        if text.is_empty() {
            return Err("查询词不能为空".to_string());
        }
        if !quoted && (text.contains('*') || text.contains('?')) {
            Ok(Expr::Term(Term::Wildcard(text)))
        } else {
            Ok(Expr::Term(Term::Literal(text)))
        }
    }
}

fn parse_ext(value: &str) -> Result<Filter, String> {
    let mut extensions = Vec::new();
    for part in value.split(',') {
        let cleaned = part.trim().trim_start_matches('.').to_lowercase();
        if !cleaned.is_empty() {
            extensions.push(cleaned);
        }
    }
    if extensions.is_empty() {
        return Err("ext: 后面需要扩展名，例如 ext:pdf,docx".to_string());
    }
    Ok(Filter::Ext(extensions))
}

fn parse_type(value: &str) -> Result<Filter, String> {
    let mut files = false;
    let mut dirs = false;
    for part in value.split(',') {
        match part.trim().to_ascii_lowercase().as_str() {
            "file" | "f" | "文件" => files = true,
            "dir" | "d" | "folder" | "directory" | "目录" | "文件夹" => dirs = true,
            other if !other.is_empty() => {
                return Err(format!("未知的 type 值 \"{}\"，可用 file 或 dir", other));
            }
            _ => {}
        }
    }
    if !files && !dirs {
        return Err("type: 后面需要 file 或 dir".to_string());
    }
    Ok(Filter::Type { files, dirs })
}

fn parse_cmp(value: &str) -> Result<(CmpOp, &str), String> {
    if let Some(rest) = value.strip_prefix(">=") {
        Ok((CmpOp::Ge, rest))
    } else if let Some(rest) = value.strip_prefix("<=") {
        Ok((CmpOp::Le, rest))
    } else if let Some(rest) = value.strip_prefix('>') {
        Ok((CmpOp::Gt, rest))
    } else if let Some(rest) = value.strip_prefix('<') {
        Ok((CmpOp::Lt, rest))
    } else if let Some(rest) = value.strip_prefix('=') {
        Ok((CmpOp::Eq, rest))
    } else {
        Ok((CmpOp::Eq, value))
    }
}

fn parse_size(value: &str) -> Result<Filter, String> {
    let (op, rest) = parse_cmp(value.trim())?;
    let trimmed = rest.trim().to_ascii_lowercase();
    let split = trimmed
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(trimmed.len());
    let (number_text, unit) = trimmed.split_at(split);
    if number_text.is_empty() {
        return Err("size: 需要数值，例如 size:>10m".to_string());
    }
    let number: f64 = number_text
        .parse()
        .map_err(|_| format!("无法解析 size 数值 \"{}\"", number_text))?;
    if !number.is_finite() || number < 0.0 {
        return Err("size 数值必须是非负数".to_string());
    }
    let multiplier: f64 = match unit.trim() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        other => return Err(format!("未知的 size 单位 \"{}\"", other)),
    };
    let bytes = (number * multiplier).round();
    if bytes > u64::MAX as f64 {
        return Err("size 数值过大".to_string());
    }
    Ok(Filter::Size {
        op,
        bytes: bytes as u64,
    })
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn parse_date_days(text: &str) -> Result<i64, String> {
    let parts: Vec<&str> = text.trim().split('-').collect();
    if parts.len() != 3 {
        return Err("日期格式应为 YYYY-MM-DD".to_string());
    }
    let year: i64 = parts[0]
        .parse()
        .map_err(|_| "日期年份无效".to_string())?;
    let month: u32 = parts[1]
        .parse()
        .map_err(|_| "日期月份无效".to_string())?;
    let day: u32 = parts[2]
        .parse()
        .map_err(|_| "日期日无效".to_string())?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err("日期超出范围".to_string());
    }
    Ok(days_from_civil(year, month, day))
}

fn parse_modified(value: &str) -> Result<Filter, String> {
    let (op, rest) = parse_cmp(value.trim())?;
    let day = parse_date_days(rest)?;
    Ok(Filter::Modified { op, day })
}

pub fn parse_query_full(input: &str) -> Result<ParsedQuery, String> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err("查询为空".to_string());
    }
    let mut parser = Parser {
        tokens,
        position: 0,
        sort: None,
        descending: false,
    };
    let expr = parser.parse_or()?;
    if parser.peek().is_some() {
        return Err("查询里有多余的内容或括号不匹配".to_string());
    }
    Ok(ParsedQuery {
        expr,
        sort: parser.sort,
        descending: parser.descending,
    })
}

pub fn parse_query(input: &str) -> Result<Expr, String> {
    parse_query_full(input).map(|parsed| parsed.expr)
}

fn compare<T: Ord>(left: T, op: CmpOp, right: T) -> bool {
    match op {
        CmpOp::Lt => left < right,
        CmpOp::Le => left <= right,
        CmpOp::Eq => left == right,
        CmpOp::Ge => left >= right,
        CmpOp::Gt => left > right,
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            star_text = ti;
        } else if let Some(star_pos) = star {
            pi = star_pos + 1;
            star_text += 1;
            ti = star_text;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn extension_of(name: &[u8]) -> Option<&[u8]> {
    let position = name.iter().rposition(|byte| *byte == b'.')?;
    if position + 1 >= name.len() || position == 0 {
        return None;
    }
    Some(&name[position + 1..])
}

fn path_bytes<'a>(parent: &[u8], name: &[u8], buffer: &'a mut Vec<u8>) -> &'a [u8] {
    buffer.clear();
    buffer.extend_from_slice(parent);
    if !buffer.ends_with(b"/") {
        buffer.push(b'/');
    }
    buffer.extend_from_slice(name);
    &buffer[..]
}

fn term_matches(term: &Term, name: &[u8]) -> bool {
    match term {
        Term::Literal(text) => contains_folded(name, &fold_bytes(text.as_bytes())),
        Term::Wildcard(pattern) => {
            let haystack = String::from_utf8_lossy(&fold_bytes(name)).into_owned();
            let needle = String::from_utf8_lossy(&fold_bytes(pattern.as_bytes())).into_owned();
            wildcard_match(&needle, &haystack)
        }
    }
}

fn filter_matches(
    filter: &Filter,
    regexes: &HashMap<String, Regex>,
    name: &[u8],
    parent: &[u8],
    is_dir: bool,
    size: u64,
    mtime_ns: i64,
    content_match: &dyn Fn(&str) -> bool,
) -> bool {
    match filter {
        Filter::Ext(extensions) => {
            if is_dir {
                return false;
            }
            let extension = match extension_of(name) {
                Some(value) => String::from_utf8_lossy(&fold_bytes(value)).into_owned(),
                None => return false,
            };
            extensions.iter().any(|wanted| wanted == &extension)
        }
        Filter::Type { files, dirs } => {
            if is_dir {
                *dirs
            } else {
                *files
            }
        }
        Filter::Size { op, bytes } => {
            if is_dir {
                return false;
            }
            compare(size, *op, *bytes)
        }
        Filter::Modified { op, day } => {
            if is_dir || mtime_ns <= 0 {
                return false;
            }
            let seconds = mtime_ns.div_euclid(1_000_000_000);
            let item_day = seconds.div_euclid(86_400);
            compare(item_day, *op, *day)
        }
        Filter::Path(text) => {
            let mut buffer = Vec::new();
            let path = path_bytes(parent, name, &mut buffer);
            contains_folded(path, &fold_bytes(text.as_bytes()))
        }
        Filter::Regex(pattern) => match regexes.get(pattern) {
            Some(regex) => regex.is_match(&String::from_utf8_lossy(name)),
            None => false,
        },
        Filter::Content(text) => !is_dir && content_match(text),
    }
}

/// 预编译正则之后的查询，可在扫描大量条目时复用。
#[derive(Clone)]
pub struct PreparedQuery {
    expr: Expr,
    regexes: HashMap<String, Regex>,
    content_queries: Vec<String>,
    sort: Option<SortKey>,
    descending: bool,
}

impl PreparedQuery {
    pub fn new(parsed: ParsedQuery) -> Result<PreparedQuery, String> {
        let mut patterns: Vec<String> = Vec::new();
        collect_regexes(&parsed.expr, &mut patterns);
        let mut regexes = HashMap::new();
        for pattern in patterns {
            if regexes.contains_key(&pattern) {
                continue;
            }
            let compiled = Regex::new(&pattern)
                .map_err(|error| format!("正则表达式无效: {}", error))?;
            regexes.insert(pattern, compiled);
        }
        let mut content_queries: Vec<String> = Vec::new();
        collect_content_queries(&parsed.expr, &mut content_queries);
        content_queries.sort();
        content_queries.dedup();
        Ok(PreparedQuery {
            expr: parsed.expr,
            regexes,
            content_queries,
            sort: parsed.sort,
            descending: parsed.descending,
        })
    }

    pub fn expr(&self) -> &Expr {
        &self.expr
    }

    pub fn sort(&self) -> Option<SortKey> {
        self.sort
    }

    pub fn descending(&self) -> bool {
        self.descending
    }

    pub fn content_queries(&self) -> &[String] {
        &self.content_queries
    }

    pub fn has_content(&self) -> bool {
        !self.content_queries.is_empty()
    }

    pub fn evaluate(
        &self,
        name: &[u8],
        parent: &[u8],
        is_dir: bool,
        size: u64,
        mtime_ns: i64,
    ) -> bool {
        self.evaluate_with_content(name, parent, is_dir, size, mtime_ns, &|_| false)
    }

    pub fn evaluate_with_content(
        &self,
        name: &[u8],
        parent: &[u8],
        is_dir: bool,
        size: u64,
        mtime_ns: i64,
        content_match: &dyn Fn(&str) -> bool,
    ) -> bool {
        evaluate_expr(
            &self.expr,
            &self.regexes,
            name,
            parent,
            is_dir,
            size,
            mtime_ns,
            content_match,
        )
    }
}

fn collect_regexes(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Filter(Filter::Regex(pattern)) => out.push(pattern.clone()),
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                collect_regexes(item, out);
            }
        }
        Expr::Not(inner) => collect_regexes(inner, out),
        _ => {}
    }
}

fn collect_content_queries(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Filter(Filter::Content(text)) => out.push(text.clone()),
        Expr::And(items) | Expr::Or(items) => {
            for item in items {
                collect_content_queries(item, out);
            }
        }
        Expr::Not(inner) => collect_content_queries(inner, out),
        _ => {}
    }
}

/// 按路径各段和名字求值；parent 是相对 root 的父目录路径（根目录为空字节串）。
fn evaluate_expr(
    expr: &Expr,
    regexes: &HashMap<String, Regex>,
    name: &[u8],
    parent: &[u8],
    is_dir: bool,
    size: u64,
    mtime_ns: i64,
    content_match: &dyn Fn(&str) -> bool,
) -> bool {
    match expr {
        Expr::Term(term) => term_matches(term, name),
        Expr::Filter(filter) => filter_matches(
            filter,
            regexes,
            name,
            parent,
            is_dir,
            size,
            mtime_ns,
            content_match,
        ),
        Expr::MatchAll => true,
        Expr::And(items) => items.iter().all(|item| {
            evaluate_expr(
                item,
                regexes,
                name,
                parent,
                is_dir,
                size,
                mtime_ns,
                content_match,
            )
        }),
        Expr::Or(items) => items.iter().any(|item| {
            evaluate_expr(
                item,
                regexes,
                name,
                parent,
                is_dir,
                size,
                mtime_ns,
                content_match,
            )
        }),
        Expr::Not(inner) => !evaluate_expr(
            inner,
            regexes,
            name,
            parent,
            is_dir,
            size,
            mtime_ns,
            content_match,
        ),
    }
}

/// 保守估计表达式是否可能匹配文件/目录，用于跳过明显不可能命中的扫描。
pub fn possible_kinds(expr: &Expr) -> (bool, bool) {
    match expr {
        Expr::Term(_) | Expr::MatchAll => (true, true),
        Expr::Filter(Filter::Ext(_))
        | Expr::Filter(Filter::Size { .. })
        | Expr::Filter(Filter::Modified { .. })
        | Expr::Filter(Filter::Content(_)) => {
            (true, false)
        }
        Expr::Filter(Filter::Type { files, dirs }) => (*files, *dirs),
        Expr::Filter(Filter::Path(_)) | Expr::Filter(Filter::Regex(_)) => (true, true),
        Expr::Not(_) => (true, true),
        Expr::And(items) => {
            let mut files = true;
            let mut dirs = true;
            for item in items {
                let (f, d) = possible_kinds(item);
                files = files && f;
                dirs = dirs && d;
            }
            (files, dirs)
        }
        Expr::Or(items) => {
            let mut files = false;
            let mut dirs = false;
            for item in items {
                let (f, d) = possible_kinds(item);
                files = files || f;
                dirs = dirs || d;
            }
            (files, dirs)
        }
    }
}

/// 返回表达式求值时必须满足的一个正向 content: 条件（仅 Filter(Content) 或 And 顶层分支）。
/// 用于内容倒排候选优先的快速路径；遇到 Or/Not 等返回 None 时回退完整扫描。
pub fn required_content_query(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Filter(Filter::Content(query)) => Some(query),
        Expr::And(items) => {
            for item in items {
                if let Some(query) = required_content_query(item) {
                    return Some(query);
                }
            }
            None
        }
        _ => None,
    }
}

/// 单个字面量词（无布尔/过滤/通配符）可以走索引的快速子串查询路径。
pub fn simple_literal(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Term(Term::Literal(text)) if !text.contains('*') && !text.contains('?') => Some(text),
        Expr::And(items) if items.len() == 1 => simple_literal(&items[0]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(query: &str, name: &str, parent: &str, is_dir: bool, size: u64, mtime_ns: i64) -> bool {
        let parsed = parse_query_full(query).unwrap();
        let prepared = PreparedQuery::new(parsed).unwrap();
        prepared.evaluate(name.as_bytes(), parent.as_bytes(), is_dir, size, mtime_ns)
    }

    #[test]
    fn boolean_and_quotes_and_wildcards() {
        assert!(matches("报告 | 项目", "项目报告.docx", "/sub", false, 1, 0));
        assert!(!matches("报告 !草稿", "报告草稿.txt", "", false, 1, 0));
        assert!(matches("报告 !草稿", "报告终稿.txt", "", false, 1, 0));
        assert!(matches("alpha beta", "beta_alpha.txt", "", false, 1, 0));
        assert!(matches("\"alpha beta\"", "x_alpha beta_y.txt", "", false, 1, 0));
        assert!(!matches("\"alpha beta\"", "alpha_x_beta.txt", "", false, 1, 0));
        assert!(matches("rep*.txt", "report.txt", "", false, 1, 0));
        assert!(matches("re?ort", "report", "", false, 1, 0));
        assert!(!matches("re?ort", "reort", "", false, 1, 0));
        assert!(matches("(报告 | 项目) !草稿", "项目报告.txt", "", false, 1, 0));
    }

    #[test]
    fn filters() {
        assert!(matches("ext:pdf,docx", "报告.PDF", "/x", false, 1, 0));
        assert!(!matches("ext:pdf", "报告.txt", "/x", false, 1, 0));
        assert!(matches("type:dir", "sub", "", true, 0, 0));
        assert!(!matches("type:file", "sub", "", true, 0, 0));
        assert!(matches("type:file,dir", "sub", "", true, 0, 0));
        assert!(matches("size:>1m", "big.bin", "", false, 2 * 1024 * 1024, 0));
        assert!(!matches("size:>1m", "small.bin", "", false, 1024, 0));
        assert!(!matches("size:>0", "sub", "", true, 0, 0));
        // 2026-01-02 00:00 UTC
        let jan2 = days_from_civil(2026, 1, 2) * 86_400 * 1_000_000_000;
        assert!(matches("dm:>=2026-01-02", "a.txt", "", false, 1, jan2));
        assert!(!matches("dm:<2026-01-02", "a.txt", "", false, 1, jan2));
        assert!(matches("path:sub", "a.txt", "/x/sub", false, 1, 0));
        assert!(!matches("path:other", "a.txt", "/x/sub", false, 1, 0));
        assert!(matches("content:\"预算 报告\"", "a.txt", "", false, 1, 0) == false);
    }

    #[test]
    fn content_filter_uses_supplied_matcher_and_excludes_dirs() {
        let parsed = parse_query_full("content:预算 ext:txt").unwrap();
        let prepared = PreparedQuery::new(parsed).unwrap();
        assert_eq!(prepared.content_queries(), &["预算".to_string()]);
        assert!(prepared.has_content());
        let matcher = |query: &str| query == "预算";
        assert!(prepared.evaluate_with_content(b"a.txt", b"", false, 1, 0, &matcher));
        assert!(!prepared.evaluate_with_content(b"a.pdf", b"", false, 1, 0, &matcher));
        assert!(!prepared.evaluate_with_content(b"a.txt", b"", false, 1, 0, &|_| false));
        assert!(!prepared.evaluate_with_content(b"dir", b"", true, 0, 0, &matcher));
        let (files, dirs) = possible_kinds(&parse_query("content:预算").unwrap());
        assert!(files && !dirs);
        assert!(parse_query("content:").is_err());
    }

    #[test]
    fn regex_sort_and_nfkc() {
        assert!(matches("regex:\"^报告.*\\.pdf$\"", "报告2026.pdf", "", false, 1, 0));
        assert!(!matches("regex:\"^报告.*\\.pdf$\"", "报告2026.docx", "", false, 1, 0));
        assert!(matches("regex:\"(?i)readme\"", "README.md", "", false, 1, 0));
        assert!(matches("regex:\"project|计划\"", "年度计划.docx", "", false, 1, 0));
        assert!(matches("abc123", "ＡＢＣ１２３.txt", "", false, 1, 0));
        assert!(matches("café", "cafe\u{0301}.txt", "", false, 1, 0));

        let parsed = parse_query_full("报告 sort:size order:desc").unwrap();
        assert_eq!(parsed.sort, Some(SortKey::Size));
        assert!(parsed.descending);
        let parsed = parse_query_full("sort:name").unwrap();
        assert_eq!(parsed.sort, Some(SortKey::Name));
        assert!(!parsed.descending);
        assert!(parse_query_full("sort:unknown").is_err());
        assert!(parse_query_full("order:sideways").is_err());
        assert!(parse_query("regex:\"(\"").is_err());
    }

    #[test]
    fn unicode_fold_and_errors() {
        assert!(matches("äpfel", "ÄPFEL.txt", "", false, 1, 0));
        assert!(matches("ÄPFEL*", "äpfel.txt", "", false, 1, 0));
        assert!(parse_query("\"未闭合").is_err());
        assert!(parse_query("(a | b").is_err());
        assert!(parse_query("ext:").is_err());
        assert!(parse_query("type:weird").is_err());
        assert!(parse_query("size:>10x").is_err());
    }
}
