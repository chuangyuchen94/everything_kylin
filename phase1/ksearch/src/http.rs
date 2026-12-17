use std::collections::HashMap;

/// 解析后的 HTTP/1.x 请求（只实现本服务需要的子集）。
#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub params: Vec<(String, String)>,
    headers: HashMap<String, String>,
}

impl HttpRequest {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err("百分号编码不完整".to_string());
                }
                let high = hex_value(bytes[index + 1])
                    .ok_or_else(|| "百分号编码含非法字符".to_string())?;
                let low = hex_value(bytes[index + 2])
                    .ok_or_else(|| "百分号编码含非法字符".to_string())?;
                out.push((high << 4) | low);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "URL 解码结果不是有效的 UTF-8".to_string())
}

fn parse_query(raw: &str) -> Result<Vec<(String, String)>, String> {
    let mut params = Vec::new();
    if raw.is_empty() {
        return Ok(params);
    }
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.split_once('=') {
            Some((key, value)) => (key, value),
            None => (pair, ""),
        };
        params.push((percent_decode(key)?, percent_decode(value)?));
    }
    Ok(params)
}

/// 解析请求头（不含 body；本服务只使用 GET，忽略请求体）。
pub fn parse_request(bytes: &[u8]) -> Result<HttpRequest, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "请求不是有效的 UTF-8".to_string())?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or_else(|| "缺少请求行".to_string())?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or_else(|| "缺少请求方法".to_string())?;
    let target = parts.next().ok_or_else(|| "缺少请求路径".to_string())?;
    let version = parts.next().unwrap_or("");
    if version != "HTTP/1.0" && version != "HTTP/1.1" {
        return Err("不支持的 HTTP 版本".to_string());
    }
    if !target.starts_with('/') {
        return Err("请求目标必须以 / 开头".to_string());
    }
    let (path_raw, query_raw) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    };
    let path = percent_decode(path_raw)?;
    let params = parse_query(query_raw)?;
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    Ok(HttpRequest {
        method: method.to_string(),
        path,
        params,
        headers,
    })
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "Error",
    }
}

pub fn response(
    status: u16,
    content_type: &str,
    body: &str,
    extra_headers: &[(&str, &str)],
) -> Vec<u8> {
    let mut out = String::new();
    out.push_str(&format!(
        "HTTP/1.1 {} {}\r\n",
        status,
        reason_phrase(status)
    ));
    out.push_str(&format!("Content-Type: {}\r\n", content_type));
    out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    out.push_str("Connection: close\r\n");
    out.push_str("Cache-Control: no-store\r\n");
    out.push_str("X-Content-Type-Options: nosniff\r\n");
    for (name, value) in extra_headers {
        out.push_str(&format!("{}: {}\r\n", name, value));
    }
    out.push_str("\r\n");
    out.push_str(body);
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_get_with_percent_encoded_query() {
        let request = parse_request(
            b"GET /v1/search?q=%E6%8A%A5%E5%91%8A+ext%3Apdf&limit=10 HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret\r\n\r\n",
        )
        .unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/v1/search");
        assert_eq!(request.param("q"), Some("报告 ext:pdf"));
        assert_eq!(request.param("limit"), Some("10"));
        assert_eq!(request.header("authorization"), Some("Bearer secret"));
    }

    #[test]
    fn rejects_bad_encoding_and_targets() {
        assert!(parse_request(b"GET /v1/search?q=%zz HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_request(b"GET /v1/search?q=%E6%8A HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_request(b"GET nope HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_request(b"GET /v1/search HTTP/9\r\n\r\n").is_err());
    }

    #[test]
    fn response_has_length_and_headers() {
        let bytes = response(401, "application/json; charset=utf-8", "{\"ok\":false}", &[("WWW-Authenticate", "Bearer")]);
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(text.contains("Content-Length: 12\r\n"));
        assert!(text.contains("WWW-Authenticate: Bearer\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"ok\":false}"));
    }
}
