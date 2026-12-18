use encoding_rs::GB18030;
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use zip::ZipArchive;

/// 首期支持的内容类型（扩展名小写，不含点）。
pub const SUPPORTED_TYPES: &[&str] = &[
    "txt", "md", "markdown", "log", "csv", "json", "xml", "html", "htm", "docx", "xlsx",
    "pptx", "odt", "ods", "odp", "pdf",
];

/// 明确不承诺索引的旧版二进制 Office 与 WPS 私有格式（状态/界面中用于覆盖范围提示）。
pub const UNSUPPORTED_TYPES: &[&str] = &[
    "doc", "xls", "ppt", "docm", "xlsm", "pptm", "wps", "et", "dps",
];

/// 单次提取返回的文本上限（父进程还会按配额进一步截断）。
pub const MAX_EXTRACTED_BYTES: usize = 4 * 1024 * 1024;
const MAX_ZIP_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
const HARD_MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;

pub fn is_supported_type(ext: &str) -> bool {
    let lower = ext.to_ascii_lowercase();
    SUPPORTED_TYPES.contains(&lower.as_str())
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    char::decode_utf16(units)
        .map(|item| item.unwrap_or('\u{FFFD}'))
        .collect()
}

/// 纯文本解码：支持 UTF-8（含 BOM）、UTF-16 LE/BE（BOM 或无 BOM 启发式）和 GB18030。
pub fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    // 无 BOM 的 UTF-16 启发式：ASCII 为主的文本在奇数/偶数位置大量出现 0 字节。
    if bytes.len() >= 4 && bytes.len() % 2 == 0 {
        let sample = bytes.len().min(4096);
        let pairs = sample / 2;
        let mut odd_zero = 0usize;
        let mut even_zero = 0usize;
        for pair in bytes[..sample].chunks_exact(2) {
            if pair[1] == 0 {
                odd_zero += 1;
            }
            if pair[0] == 0 {
                even_zero += 1;
            }
        }
        if pairs > 0 && odd_zero * 3 > pairs * 2 {
            return decode_utf16(bytes, true);
        }
        if pairs > 0 && even_zero * 3 > pairs * 2 {
            return decode_utf16(bytes, false);
        }
    }
    let (decoded, _, _) = GB18030.decode(bytes);
    decoded.into_owned()
}

fn decode_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => return Some("&".to_string()),
        "lt" => return Some("<".to_string()),
        "gt" => return Some(">".to_string()),
        "quot" => return Some("\"".to_string()),
        "apos" => return Some("'".to_string()),
        "nbsp" => return Some(" ".to_string()),
        "ensp" | "emsp" | "thinsp" => return Some(" ".to_string()),
        "mdash" | "ndash" => return Some("-".to_string()),
        "hellip" => return Some("…".to_string()),
        "ldquo" => return Some("“".to_string()),
        "rdquo" => return Some("”".to_string()),
        "lsquo" => return Some("‘".to_string()),
        "rsquo" => return Some("’".to_string()),
        _ => {}
    }
    if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        if let Ok(value) = u32::from_str_radix(hex, 16) {
            if let Some(ch) = char::from_u32(value) {
                return Some(ch.to_string());
            }
        }
        return None;
    }
    if let Some(decimal) = entity.strip_prefix('#') {
        if let Ok(value) = decimal.parse::<u32>() {
            if let Some(ch) = char::from_u32(value) {
                return Some(ch.to_string());
            }
        }
    }
    None
}

fn append_decoded(segment: &str, out: &mut String) {
    let bytes = segment.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'&' {
            if let Some(semicolon) = segment[index..].find(';') {
                if semicolon > 0 && semicolon <= 12 {
                    let entity = &segment[index + 1..index + semicolon];
                    if let Some(decoded) = decode_entity(entity) {
                        out.push_str(&decoded);
                        index += semicolon + 1;
                        continue;
                    }
                }
            }
        }
        if let Some(ch) = segment[index..].chars().next() {
            out.push(ch);
            index += ch.len_utf8();
        } else {
            break;
        }
    }
}

fn is_block_tag(name: &str) -> bool {
    if matches!(
        name,
        "p" | "div"
            | "br"
            | "li"
            | "tr"
            | "td"
            | "th"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "pre"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "title"
            | "table"
            | "ul"
            | "ol"
    ) {
        return true;
    }
    if let Some(local) = name.rsplit(':').next() {
        return matches!(
            local,
            "p" | "br"
                | "tr"
                | "td"
                | "row"
                | "table-cell"
                | "table-row"
                | "h"
                | "list-item"
                | "li"
                | "section"
        );
    }
    false
}

/// 去掉 HTML / XML 标签并解码常见实体；跳过 script/style/注释，CDATA 保留内容。
pub fn strip_markup(input: &str) -> String {
    strip_markup_impl(input, None)
}

fn strip_markup_skipping(input: &str, skip_tag: &str) -> String {
    strip_markup_impl(input, Some(skip_tag))
}

fn strip_markup_impl(input: &str, extra_skip: Option<&str>) -> String {
    let bytes = input.as_bytes();
    let length = bytes.len();
    let mut out = String::new();
    let mut index = 0usize;
    let mut text_start = 0usize;
    while index < length {
        if bytes[index] != b'<' {
            index += 1;
            continue;
        }
        if text_start < index {
            append_decoded(&input[text_start..index], &mut out);
            if out.len() >= MAX_EXTRACTED_BYTES {
                return out;
            }
        }
        if input[index..].starts_with("<!--") {
            if let Some(relative) = input[index + 4..].find("-->") {
                index = index + 4 + relative + 3;
            } else {
                index = length;
            }
            text_start = index;
            continue;
        }
        if input[index..].starts_with("<![CDATA[") {
            let content_start = index + 9;
            if let Some(relative) = input[content_start..].find("]]>") {
                out.push_str(&input[content_start..content_start + relative]);
                index = content_start + relative + 3;
            } else {
                out.push_str(&input[content_start..]);
                index = length;
            }
            text_start = index;
            continue;
        }
        // 查找标签结束的 '>'，忽略引号内的 '>'。
        let mut scan = index + 1;
        let mut quote: u8 = 0;
        while scan < length {
            let byte = bytes[scan];
            if quote != 0 {
                if byte == quote {
                    quote = 0;
                }
            } else if byte == b'"' || byte == b'\'' {
                quote = byte;
            } else if byte == b'>' {
                break;
            }
            scan += 1;
        }
        if scan >= length {
            break;
        }
        let tag = &input[index + 1..scan];
        let closing = tag.starts_with('/');
        let trimmed = tag.trim_start_matches('/').trim_start();
        let name: String = trimmed
            .chars()
            .take_while(|ch| !ch.is_whitespace() && *ch != '/' && *ch != '>')
            .collect::<String>()
            .to_ascii_lowercase();
        let should_skip = !closing
            && (name == "script"
                || name == "style"
                || extra_skip.map_or(false, |tag| name == tag));
        if should_skip {
            let needle = format!("</{}", name);
            let lower_rest = input[scan + 1..].to_ascii_lowercase();
            if let Some(relative) = lower_rest.find(&needle) {
                let close_start = scan + 1 + relative;
                if let Some(end_relative) = input[close_start..].find('>') {
                    index = close_start + end_relative + 1;
                } else {
                    index = length;
                }
            } else {
                index = length;
            }
            text_start = index;
            continue;
        }
        if is_block_tag(&name) {
            out.push(' ');
        }
        index = scan + 1;
        text_start = index;
    }
    if text_start < length {
        append_decoded(&input[text_start..], &mut out);
    }
    if out.len() > MAX_EXTRACTED_BYTES {
        let mut end = MAX_EXTRACTED_BYTES;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

fn open_zip(bytes: &[u8]) -> Result<ZipArchive<Cursor<&[u8]>>, String> {
    ZipArchive::new(Cursor::new(bytes)).map_err(|error| format!("ZIP 解析失败: {}", error))
}

fn zip_names(archive: &mut ZipArchive<Cursor<&[u8]>>) -> Vec<String> {
    let mut names: Vec<String> = archive.file_names().map(|value| value.to_string()).collect();
    names.sort();
    names
}

fn read_zip_entry(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    name: &str,
) -> Result<Option<Vec<u8>>, String> {
    match archive.by_name(name) {
        Ok(entry) => {
            let mut limited = entry.take(MAX_ZIP_ENTRY_BYTES + 1);
            let mut buffer = Vec::new();
            limited
                .read_to_end(&mut buffer)
                .map_err(|error| format!("读取压缩包条目 {} 失败: {}", name, error))?;
            if buffer.len() as u64 > MAX_ZIP_ENTRY_BYTES {
                return Err(format!("压缩包内 {} 解压后超过大小限制", name));
            }
            Ok(Some(buffer))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(error) => Err(format!("读取压缩包条目 {} 失败: {}", name, error)),
    }
}

fn push_part(out: &mut String, part: &str) {
    if out.len() >= MAX_EXTRACTED_BYTES {
        return;
    }
    let remaining = MAX_EXTRACTED_BYTES - out.len();
    if part.len() <= remaining {
        out.push_str(part);
    } else {
        let mut end = remaining;
        while end > 0 && !part.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&part[..end]);
    }
    out.push('\n');
}

fn extract_docx(bytes: &[u8]) -> Result<String, String> {
    let mut archive = open_zip(bytes)?;
    let names = zip_names(&mut archive);
    let mut found = false;
    let mut out = String::new();
    for name in names {
        let lower = name.to_ascii_lowercase();
        let wanted = lower == "word/document.xml"
            || ((lower.starts_with("word/header")
                || lower.starts_with("word/footer")
                || lower == "word/footnotes.xml"
                || lower == "word/endnotes.xml")
                && lower.ends_with(".xml"));
        if !wanted {
            continue;
        }
        found = true;
        if let Some(entry) = read_zip_entry(&mut archive, &name)? {
            let text = decode_text(&entry);
            push_part(&mut out, &strip_markup(&text));
        }
        if out.len() >= MAX_EXTRACTED_BYTES {
            break;
        }
    }
    if !found {
        return Err("DOCX 缺少 word/document.xml".to_string());
    }
    Ok(out)
}

fn extract_xlsx(bytes: &[u8]) -> Result<String, String> {
    let mut archive = open_zip(bytes)?;
    let names = zip_names(&mut archive);
    let mut found = false;
    let mut out = String::new();
    for name in names {
        let lower = name.to_ascii_lowercase();
        let wanted = lower == "xl/sharedstrings.xml"
            || (lower.starts_with("xl/worksheets/sheet") && lower.ends_with(".xml"));
        if !wanted {
            continue;
        }
        found = true;
        if let Some(entry) = read_zip_entry(&mut archive, &name)? {
            let text = decode_text(&entry);
            let stripped = if lower == "xl/sharedstrings.xml" {
                strip_markup(&text)
            } else {
                strip_markup_skipping(&text, "f")
            };
            push_part(&mut out, &stripped);
        }
        if out.len() >= MAX_EXTRACTED_BYTES {
            break;
        }
    }
    if !found {
        return Err("XLSX 缺少工作表内容".to_string());
    }
    Ok(out)
}

fn extract_pptx(bytes: &[u8]) -> Result<String, String> {
    let mut archive = open_zip(bytes)?;
    let names = zip_names(&mut archive);
    let mut found = false;
    let mut out = String::new();
    for name in names {
        let lower = name.to_ascii_lowercase();
        let wanted = (lower.starts_with("ppt/slides/slide")
            || lower.starts_with("ppt/notesslides/notesslide"))
            && lower.ends_with(".xml");
        if !wanted {
            continue;
        }
        found = true;
        if let Some(entry) = read_zip_entry(&mut archive, &name)? {
            let text = decode_text(&entry);
            push_part(&mut out, &strip_markup(&text));
        }
        if out.len() >= MAX_EXTRACTED_BYTES {
            break;
        }
    }
    if !found {
        return Err("PPTX 缺少幻灯片内容".to_string());
    }
    Ok(out)
}

fn extract_odf(bytes: &[u8]) -> Result<String, String> {
    let mut archive = open_zip(bytes)?;
    match read_zip_entry(&mut archive, "content.xml")? {
        Some(entry) => {
            let text = decode_text(&entry);
            Ok(strip_markup(&text))
        }
        None => Err("ODF 缺少 content.xml".to_string()),
    }
}

/// 按扩展名提取文档纯文本；失败时返回中文原因。
pub fn extract_bytes(bytes: &[u8], ext: &str) -> Result<String, String> {
    let ext = ext.to_ascii_lowercase();
    let text = match ext.as_str() {
        "txt" | "md" | "markdown" | "log" | "csv" | "json" | "xml" => decode_text(bytes),
        "html" | "htm" => {
            let decoded = decode_text(bytes);
            strip_markup(&decoded)
        }
        "docx" => extract_docx(bytes)?,
        "xlsx" => extract_xlsx(bytes)?,
        "pptx" => extract_pptx(bytes)?,
        "odt" | "ods" | "odp" => extract_odf(bytes)?,
        "pdf" => match pdf_extract::extract_text_from_mem(bytes) {
            Ok(text) => text,
            Err(error) => {
                let raw = error.to_string();
                let lower = raw.to_lowercase();
                if lower.contains("encrypt") || lower.contains("password") {
                    return Err("PDF 已加密，未索引（请先解密或另存后再索引）".to_string());
                }
                if lower.contains("header") || lower.contains("parse input") {
                    return Err(format!("PDF 解析失败（不是有效 PDF 或文件损坏）: {}", raw));
                }
                return Err(format!("PDF 解析失败: {}", raw));
            }
        },
        other => return Err(format!("不支持的内容类型: {}", other)),
    };
    let mut result = text;
    if result.len() > MAX_EXTRACTED_BYTES {
        let mut end = MAX_EXTRACTED_BYTES;
        while end > 0 && !result.is_char_boundary(end) {
            end -= 1;
        }
        result.truncate(end);
    }
    Ok(result)
}

pub fn extract_text(path: &Path, ext: &str) -> Result<String, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("无法读取文件信息 {}: {}", path.display(), error))?;
    if !metadata.is_file() {
        return Err("不是普通文件".to_string());
    }
    let size = metadata.len();
    if size > HARD_MAX_FILE_BYTES {
        return Err(format!("文件过大（{} 字节）", size));
    }
    let bytes = fs::read(path)
        .map_err(|error| format!("无法读取文件 {}: {}", path.display(), error))?;
    extract_bytes(&bytes, ext)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::FileOptions;
    use zip::CompressionMethod;

    fn make_zip(entries: &[(&str, &str)]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let options = FileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, content) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn decodes_utf8_utf16_and_gb18030() {
        assert_eq!(decode_text("中文abc".as_bytes()), "中文abc");
        let mut utf16le = vec![0xFF, 0xFE];
        for unit in "报告".encode_utf16() {
            utf16le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_text(&utf16le), "报告");
        let mut utf16be = vec![0xFE, 0xFF];
        for unit in "Report".encode_utf16() {
            utf16be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_text(&utf16be), "Report");
        let (encoded, _, had_errors) = GB18030.encode("预算报告");
        assert!(!had_errors);
        assert_eq!(decode_text(&encoded), "预算报告");
    }

    #[test]
    fn strips_html_and_xml_markup() {
        let html = "<html><head><title>T</title><style>p{color:red}</style><script>alert('x')</script></head><body><p>Hello &amp; &ldquo;world&rdquo;</p><div>中文&#x62a5;&#21578;</div><br/></body></html>";
        let text = strip_markup(html);
        assert!(text.contains("Hello & “world”"), "text={}", text);
        assert!(text.contains("中文报告"), "text={}", text);
        assert!(!text.contains("color:red"));
        assert!(!text.contains("alert"));
        let xml = "<w:document><w:body><w:p><w:r><w:t>项目</w:t></w:r><w:r><w:t>计划</w:t></w:r></w:p></w:body></w:document>";
        let text = strip_markup(xml);
        assert!(text.contains("项目计划"), "text={}", text);
        assert!(strip_markup("a <![CDATA[b < c]]> d").contains("b < c"));
    }

    #[test]
    fn extracts_ooxml_and_odf_from_zip() {
        let docx = make_zip(&[(
            "word/document.xml",
            "<w:document><w:body><w:p><w:r><w:t>年度预算报告</w:t></w:r></w:p></w:body></w:document>",
        )]);
        let text = extract_bytes(&docx, "docx").unwrap();
        assert!(text.contains("年度预算报告"), "text={}", text);

        let xlsx = make_zip(&[
            ("xl/sharedStrings.xml", "<sst><si><t>季度收入</t></si></sst>"),
            (
                "xl/worksheets/sheet1.xml",
                "<worksheet><sheetData><row><c><v>12345</v></c></row></sheetData></worksheet>",
            ),
        ]);
        let text = extract_bytes(&xlsx, "xlsx").unwrap();
        assert!(text.contains("季度收入"));
        assert!(text.contains("12345"));
        let xlsx_formula = make_zip(&[(
            "xl/worksheets/sheet1.xml",
            "<worksheet><sheetData><row><c><f>SUM(A1:A2)</f><v>42</v></c></row></sheetData></worksheet>",
        )]);
        let formula_text = extract_bytes(&xlsx_formula, "xlsx").unwrap();
        assert!(formula_text.contains("42"));
        assert!(!formula_text.contains("SUM"));

        let pptx = make_zip(&[(
            "ppt/slides/slide1.xml",
            "<p:sld><a:t>Presentation Title</a:t></p:sld>",
        )]);
        assert!(extract_bytes(&pptx, "pptx").unwrap().contains("Presentation Title"));

        let odt = make_zip(&[(
            "content.xml",
            "<office:document-content><text:p>项目<text:span>计划</text:span></text:p></office:document-content>",
        )]);
        assert!(extract_bytes(&odt, "odt").unwrap().contains("项目计划"));

        let bad = b"not a zip".to_vec();
        assert!(extract_bytes(&bad, "docx").is_err());
    }

    #[test]
    fn extracts_simple_pdf_text() {
        fn make_pdf(text: &str) -> Vec<u8> {
            let stream = format!("BT /F1 18 Tf 20 100 Td ({}) Tj ET\n", text);
            let objects = vec![
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
                format!("<< /Length {} >>\nstream\n{}endstream", stream.len(), stream),
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            ];
            let mut pdf = String::from("%PDF-1.4\n");
            let mut offsets = Vec::new();
            for (index, body) in objects.iter().enumerate() {
                offsets.push(pdf.len());
                pdf.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
            }
            let xref_offset = pdf.len();
            pdf.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
            pdf.push_str("0000000000 65535 f \n");
            for offset in offsets {
                pdf.push_str(&format!("{:010} 00000 n \n", offset));
            }
            pdf.push_str(&format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                objects.len() + 1,
                xref_offset
            ));
            pdf.into_bytes()
        }
        let pdf = make_pdf("Annual Report 2026");
        let text = extract_bytes(&pdf, "pdf").unwrap();
        assert!(text.contains("Annual Report 2026"), "text={}", text);
        assert!(extract_bytes(b"not a pdf", "pdf").is_err());
    }

    #[test]
    fn unsupported_types_report_error() {
        assert!(extract_bytes(b"data", "doc").is_err());
        assert!(is_supported_type("PDF"));
        assert!(!is_supported_type("doc"));
    }
}
