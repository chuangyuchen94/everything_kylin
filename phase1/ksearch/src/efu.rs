use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// Windows 文件属性位（与 Everything EFU 的 Attributes 列一致）。
pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_ARCHIVE: u32 = 0x20;

/// 1601-01-01 到 1970-01-01 之间的 100ns 数（Windows FILETIME 纪元偏移）。
const FILETIME_EPOCH_100NS: i128 = 116_444_736_000_000_000;

/// EFU 文件列表中的一条记录。路径按 UTF-8 文本保存，内部用原始字节存储。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EfuEntry {
    pub path: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
    pub created_ns: i64,
    pub attributes: u32,
    pub is_dir: bool,
}

/// Windows FILETIME（100ns，自 1601-01-01 UTC）转 Unix 纳秒。
/// 0 视为“未知/未提供”，原样返回 0。
pub fn filetime_to_unix_ns(filetime: u64) -> i64 {
    if filetime == 0 {
        return 0;
    }
    let value = (filetime as i128 - FILETIME_EPOCH_100NS) * 100;
    if value > i64::MAX as i128 {
        i64::MAX
    } else if value < i64::MIN as i128 {
        i64::MIN
    } else {
        value as i64
    }
}

/// Unix 纳秒转 Windows FILETIME（100ns，自 1601-01-01 UTC）。
pub fn unix_ns_to_filetime(ns: i64) -> u64 {
    let value = (ns as i128) / 100 + FILETIME_EPOCH_100NS;
    if value <= 0 {
        0
    } else if value > u64::MAX as i128 {
        u64::MAX
    } else {
        value as u64
    }
}

/// 公历日期到 1970-01-01 起的天数（Howard Hinnant 算法）。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_datetime_utc(text: &str) -> Result<i64, String> {
    let normalized = text.trim().replace('T', " ");
    let mut parts = normalized.split_whitespace();
    let date = parts.next().ok_or_else(|| "日期为空".to_string())?;
    let time = parts.next().unwrap_or("00:00:00");
    if parts.next().is_some() {
        return Err(format!("日期格式无效: {}", text));
    }
    let date_parts: Vec<&str> = date.split(|ch| ch == '/' || ch == '-').collect();
    if date_parts.len() != 3 {
        return Err(format!("日期格式无效: {}", text));
    }
    let year: i64 = date_parts[0]
        .parse()
        .map_err(|_| format!("日期年份无效: {}", text))?;
    let month: i64 = date_parts[1]
        .parse()
        .map_err(|_| format!("日期月份无效: {}", text))?;
    let day: i64 = date_parts[2]
        .parse()
        .map_err(|_| format!("日期日无效: {}", text))?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(format!("日期超出范围: {}", text));
    }
    let time_parts: Vec<&str> = time.split(':').collect();
    if time_parts.len() < 2 || time_parts.len() > 3 {
        return Err(format!("时间格式无效: {}", text));
    }
    let hour: i64 = time_parts[0]
        .parse()
        .map_err(|_| format!("小时无效: {}", text))?;
    let minute: i64 = time_parts[1]
        .parse()
        .map_err(|_| format!("分钟无效: {}", text))?;
    let (second, frac_ns): (i64, i64) = if time_parts.len() == 3 {
        let sec_text = time_parts[2];
        let (sec_part, frac_part) = match sec_text.find('.') {
            Some(position) => (&sec_text[..position], &sec_text[position + 1..]),
            None => (sec_text, ""),
        };
        let second: i64 = sec_part
            .parse()
            .map_err(|_| format!("秒无效: {}", text))?;
        if !frac_part.chars().all(|ch| ch.is_ascii_digit()) {
            return Err(format!("秒的小数部分无效: {}", text));
        }
        let mut frac = String::from(frac_part);
        if frac.len() > 9 {
            frac.truncate(9);
        }
        while frac.len() < 9 {
            frac.push('0');
        }
        let frac_ns: i64 = if frac.is_empty() {
            0
        } else {
            frac.parse().unwrap_or(0)
        };
        (second, frac_ns)
    } else {
        (0, 0)
    };
    if !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return Err(format!("时间超出范围: {}", text));
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    let ns = (seconds as i128) * 1_000_000_000 + frac_ns as i128;
    if ns > i64::MAX as i128 {
        Ok(i64::MAX)
    } else if ns < i64::MIN as i128 {
        Ok(i64::MIN)
    } else {
        Ok(ns as i64)
    }
}

/// 解析 EFU 的日期列：支持 Windows FILETIME 十进制整数，也兼容
/// `YYYY/MM/DD HH:MM:SS`、`YYYY-MM-DD HH:MM:SS[.fraction]`（按 UTC 解释）。
pub fn parse_efu_time(raw: &str) -> Result<i64, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(0);
    }
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        let filetime: u64 = text
            .parse()
            .map_err(|_| format!("FILETIME 数值无效: {}", text))?;
        return Ok(filetime_to_unix_ns(filetime));
    }
    parse_datetime_utc(text)
}

fn parse_attributes(raw: &str) -> Result<u32, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(0);
    }
    let parsed = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else {
        text.parse::<u32>()
    };
    parsed.map_err(|_| format!("Attributes 无效: {}", text))
}

struct CsvReader<'a> {
    text: &'a str,
    position: usize,
}

impl<'a> CsvReader<'a> {
    fn new(text: &'a str) -> CsvReader<'a> {
        CsvReader { text, position: 0 }
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.text[self.position..].chars().next()?;
        self.position += ch.len_utf8();
        Some(ch)
    }

    fn peek_char(&self) -> Option<char> {
        self.text[self.position..].chars().next()
    }

    fn next_record(&mut self) -> Result<Option<Vec<String>>, String> {
        if self.position >= self.text.len() {
            return Ok(None);
        }
        let mut fields: Vec<String> = Vec::new();
        let mut field = String::new();
        let mut in_quotes = false;
        loop {
            let ch = match self.next_char() {
                Some(value) => value,
                None => {
                    if in_quotes {
                        return Err("CSV 引号没有闭合".to_string());
                    }
                    fields.push(field);
                    return Ok(Some(fields));
                }
            };
            if in_quotes {
                if ch == '"' {
                    if self.peek_char() == Some('"') {
                        self.next_char();
                        field.push('"');
                    } else {
                        in_quotes = false;
                    }
                } else {
                    field.push(ch);
                }
                continue;
            }
            match ch {
                ',' => {
                    fields.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if self.peek_char() == Some('\n') {
                        self.next_char();
                    }
                    fields.push(field);
                    return Ok(Some(fields));
                }
                '\n' => {
                    fields.push(field);
                    return Ok(Some(fields));
                }
                '"' if field.is_empty() => {
                    in_quotes = true;
                }
                other => {
                    field.push(other);
                }
            }
        }
    }
}

fn is_blank_record(record: &[String]) -> bool {
    record.is_empty() || (record.len() == 1 && record[0].trim().is_empty())
}

fn normalized_header(name: &str) -> String {
    name.trim()
        .trim_start_matches('\u{feff}')
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 解析 Everything EFU（CSV）内容。
///
/// 表头需要至少包含 Filename 列；Size、Date Modified、Date Created、Attributes
/// 缺失时取默认值。空行会被忽略。路径必须是 UTF-8。
pub fn parse_efu_bytes(bytes: &[u8]) -> Result<Vec<EfuEntry>, String> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|error| format!("EFU 不是有效的 UTF-8: {}", error))?;
    let mut reader = CsvReader::new(text);

    let header = loop {
        match reader.next_record()? {
            None => return Ok(Vec::new()),
            Some(record) if is_blank_record(&record) => continue,
            Some(record) => break record,
        }
    };

    let mut filename_col: Option<usize> = None;
    let mut size_col: Option<usize> = None;
    let mut modified_col: Option<usize> = None;
    let mut created_col: Option<usize> = None;
    let mut attributes_col: Option<usize> = None;
    for (index, name) in header.iter().enumerate() {
        match normalized_header(name).as_str() {
            "filename" | "path" | "name" => filename_col = Some(index),
            "size" => size_col = Some(index),
            "date modified" | "modified" | "datemodified" => modified_col = Some(index),
            "date created" | "created" | "datecreated" => created_col = Some(index),
            "attributes" | "attributes " | "attr" | "attrib" => attributes_col = Some(index),
            _ => {}
        }
    }
    let filename_col = filename_col.ok_or_else(|| "EFU 表头缺少 Filename 列".to_string())?;

    let mut entries: Vec<EfuEntry> = Vec::new();
    let mut record_number = 1usize;
    loop {
        let record = match reader.next_record()? {
            Some(value) => value,
            None => break,
        };
        record_number += 1;
        if is_blank_record(&record) {
            continue;
        }
        let field = |column: Option<usize>| -> &str {
            column
                .and_then(|index| record.get(index))
                .map(String::as_str)
                .unwrap_or("")
        };
        let raw_path = record.get(filename_col).map(String::as_str).unwrap_or("");
        if raw_path.is_empty() {
            return Err(format!("EFU 第 {} 条记录缺少 Filename", record_number - 1));
        }
        let size_text = field(size_col).trim();
        let size: u64 = if size_text.is_empty() {
            0
        } else {
            size_text
                .parse()
                .map_err(|_| format!("EFU 第 {} 条记录 Size 无效: {}", record_number - 1, size_text))?
        };
        let mtime_ns = parse_efu_time(field(modified_col))
            .map_err(|error| format!("EFU 第 {} 条记录 Date Modified: {}", record_number - 1, error))?;
        let created_ns = parse_efu_time(field(created_col))
            .map_err(|error| format!("EFU 第 {} 条记录 Date Created: {}", record_number - 1, error))?;
        let attributes = parse_attributes(field(attributes_col))
            .map_err(|error| format!("EFU 第 {} 条记录: {}", record_number - 1, error))?;
        let mut path = raw_path.as_bytes().to_vec();
        let trailing_separator = path.ends_with(b"/") || path.ends_with(b"\\");
        let is_dir = (attributes & ATTR_DIRECTORY) != 0 || trailing_separator;
        if is_dir {
            while path.len() > 1 && (path.ends_with(b"/") || path.ends_with(b"\\")) {
                path.pop();
            }
        }
        let attributes = if is_dir {
            attributes | ATTR_DIRECTORY
        } else {
            attributes
        };
        entries.push(EfuEntry {
            path,
            size,
            mtime_ns,
            created_ns,
            attributes,
            is_dir,
        });
    }
    Ok(entries)
}

pub fn parse_efu_file(path: &Path) -> Result<Vec<EfuEntry>, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("无法读取 EFU 文件 {}: {}", path.display(), error))?;
    parse_efu_bytes(&bytes)
}

fn csv_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

pub fn write_efu_header<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(b"Filename,Size,Date Modified,Date Created,Attributes\r\n")
}

pub fn write_efu_entry<W: Write>(writer: &mut W, entry: &EfuEntry) -> io::Result<()> {
    let path = String::from_utf8_lossy(&entry.path);
    let modified = if entry.mtime_ns == 0 {
        0
    } else {
        unix_ns_to_filetime(entry.mtime_ns)
    };
    let created = if entry.created_ns == 0 {
        0
    } else {
        unix_ns_to_filetime(entry.created_ns)
    };
    write!(
        writer,
        "{},{},{},{},{}\r\n",
        csv_quote(&path),
        entry.size,
        modified,
        created,
        entry.attributes
    )
}

pub fn write_efu<W: Write>(writer: &mut W, entries: &[EfuEntry]) -> io::Result<()> {
    write_efu_header(writer)?;
    for entry in entries {
        write_efu_entry(writer, entry)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_conversion_known_epoch() {
        assert_eq!(filetime_to_unix_ns(0), 0);
        assert_eq!(unix_ns_to_filetime(0), 116_444_736_000_000_000);
        assert_eq!(filetime_to_unix_ns(116_444_736_000_000_000), 0);
        let ns = 1_704_067_200_000_000_000i64; // 2024-01-01T00:00:00Z
        let ft = unix_ns_to_filetime(ns);
        assert_eq!(filetime_to_unix_ns(ft), ns);
        assert_eq!(parse_efu_time("2024/01/01 00:00:00").unwrap(), ns);
        assert_eq!(parse_efu_time("2024-01-01T00:00:00").unwrap(), ns);
        assert_eq!(parse_efu_time("2024-01-01 00:00:00.5").unwrap(), ns + 500_000_000);
    }

    #[test]
    fn parse_efu_handles_quotes_commas_unicode_and_bom() {
        let text = "\u{feff}Filename,Size,Date Modified,Date Created,Attributes\r\n\
                    \"C:\\data\\报告, 2024.pdf\",123,133485408000000000,133485408000000000,32\r\n\
                    \"C:\\data\\say \"\"hi\"\".txt\",0,2024/01/01 00:00:00,2024/01/01 00:00:00,32\r\n\
                    \"C:\\data\\目录\",,0,0,16\r\n";
        let entries = parse_efu_bytes(text.as_bytes()).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, "C:\\data\\报告, 2024.pdf".as_bytes());
        assert_eq!(entries[0].size, 123);
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].mtime_ns, 1_704_067_200_000_000_000);
        assert_eq!(entries[1].path, "C:\\data\\say \"hi\".txt".as_bytes());
        assert_eq!(entries[1].mtime_ns, 1_704_067_200_000_000_000);
        assert_eq!(entries[2].path, "C:\\data\\目录".as_bytes());
        assert!(entries[2].is_dir);
        assert_eq!(entries[2].attributes & ATTR_DIRECTORY, ATTR_DIRECTORY);

        // 没有属性位但路径以分隔符结尾时也识别为目录，并在导出时补上目录属性
        let dirs = parse_efu_bytes(b"Filename,Size\n\"/data/only-dir/\",0\n").unwrap();
        assert_eq!(dirs.len(), 1);
        assert!(dirs[0].is_dir);
        assert_eq!(dirs[0].path, b"/data/only-dir");
        assert_eq!(dirs[0].attributes & ATTR_DIRECTORY, ATTR_DIRECTORY);
    }

    #[test]
    fn efu_round_trip_preserves_fields() {
        let entries = vec![
            EfuEntry {
                path: "/data/报告 \"final\", v2.pdf".as_bytes().to_vec(),
                size: 4096,
                mtime_ns: 1_704_067_200_123_456_700,
                created_ns: 1_700_000_000_000_000_000,
                attributes: ATTR_ARCHIVE,
                is_dir: false,
            },
            EfuEntry {
                path: "/data/目录".as_bytes().to_vec(),
                size: 0,
                mtime_ns: 0,
                created_ns: 0,
                attributes: ATTR_DIRECTORY,
                is_dir: true,
            },
        ];
        let mut output = Vec::new();
        write_efu(&mut output, &entries).unwrap();
        let parsed = parse_efu_bytes(&output).unwrap();
        assert_eq!(parsed.len(), entries.len());
        assert_eq!(parsed[0], entries[0]);
        assert_eq!(parsed[1], entries[1]);
    }

    #[test]
    fn malformed_efu_returns_errors() {
        assert!(parse_efu_bytes(b"Size,Attributes\n1,2\n").is_err());
        assert!(parse_efu_bytes(b"Filename,Size\n\"unterminated,1\n").is_err());
        assert!(parse_efu_bytes(b"Filename,Size\n\"a.txt\",not-a-number\n").is_err());
        assert!(parse_efu_bytes(b"Filename,Size\n,1\n").is_err());
        assert_eq!(parse_efu_bytes(b"").unwrap().len(), 0);
    }
}
