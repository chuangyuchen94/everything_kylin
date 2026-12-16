/// 行协议里路径和查询文本用十六进制传递，避免空格、换行、非法 UTF-8 破坏分帧。
pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>, String> {
    let raw = text.as_bytes();
    if raw.len() % 2 != 0 {
        return Err("十六进制字符串长度必须是偶数".to_string());
    }
    fn nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    let mut position = 0usize;
    while position < raw.len() {
        let high = nibble(raw[position]).ok_or_else(|| "十六进制字符串含非法字符".to_string())?;
        let low = nibble(raw[position + 1]).ok_or_else(|| "十六进制字符串含非法字符".to_string())?;
        out.push((high << 4) | low);
        position += 2;
    }
    Ok(out)
}

/// 用在单行错误/状态消息里，避免换行把协议帧拆坏。
pub fn one_line(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let values = [b"abc def".as_ref(), &[0u8, 1, 255], "项目报告".as_bytes()];
        for value in values {
            assert_eq!(hex_decode(&hex_encode(value)).unwrap(), value.to_vec());
        }
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());
    }

    #[test]
    fn one_line_keeps_single_line() {
        assert_eq!(one_line("a\nb\tc\r\nd"), "a b c  d");
    }
}
