//! 检查更新：后台线程通过 WinHTTP 拉取更新清单 JSON（{"version","url","notes"}），
//! 与当前编译版本比较后把结果 PostMessage 回设置窗口。

use super::*;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

pub(super) struct UpdateResult {
    pub version: String,
    pub url: String,
    pub notes: String,
    pub newer: bool,
    pub error: Option<String>,
}

fn err_result(msg: impl Into<String>) -> UpdateResult {
    UpdateResult {
        version: String::new(),
        url: String::new(),
        notes: String::new(),
        newer: false,
        error: Some(msg.into()),
    }
}

pub(super) fn spawn_check(hwnd: HWND, url: String) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        let res = check(&url);
        let ptr = Box::into_raw(Box::new(res));
        unsafe {
            // 投递失败（设置窗口刚好销毁）必须自己收回 Box，否则结果永久泄漏
            if PostMessageW(
                Some(hwnd_from(h)),
                WM_APP_UPDATE_DONE,
                WPARAM(0),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                drop(Box::from_raw(ptr));
            }
        }
    });
}

/// 解析 http/https 地址为（主机, 端口, 路径, 是否 https）
fn parse_url(url: &str) -> Option<(String, u16, String, bool)> {
    let url = url.trim();
    // 用 get 取前缀再切片：直接写 url[..7] 在地址以非 ASCII 字符开头时会切在字符中间直接 panic
    let is_http = url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"));
    let is_https = url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    let (scheme, rest, secure, def_port) = if is_http {
        ("http", &url[7..], false, 80u16)
    } else if is_https {
        ("https", &url[8..], true, 443u16)
    } else {
        return None;
    };
    let _ = scheme;
    // 权限段到第一个 `/`、`?`、`#` 为止；查询串保留在请求路径里（`http://host?x=1` → `/?x=1`）
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let path = match rest.as_bytes().get(end) {
        Some(b'/') => rest[end..].to_string(),
        Some(b'?') => format!("/{}", &rest[end..]),
        _ => "/".to_string(),
    };
    if authority.is_empty() {
        return None;
    }
    // IPv6 字面量 `[::1]:8080`：冒号在方括号里不能当端口分隔符
    let (host, port) = if let Some(rest_after) = authority.strip_prefix('[') {
        let (h, tail) = rest_after.split_once(']')?;
        let port = match tail {
            "" => def_port,
            _ => tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok())?,
        };
        (h.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => {
                if h.is_empty() || p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                (h.to_string(), p.parse::<u16>().ok()?)
            }
            None => (authority.to_string(), def_port),
        }
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port, path, secure))
}

fn parse_version(s: &str) -> Vec<u32> {
    s.trim()
        .trim_start_matches(['v', 'V'])
        .split('.')
        .map(|p| p.trim().parse::<u32>().unwrap_or(0))
        .collect()
}

/// candidate 是否比 current 新（逐段数字比较，缺失段视为 0）
fn version_gt(candidate: &str, current: &str) -> bool {
    let a = parse_version(candidate);
    let b = parse_version(current);
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

fn check(url: &str) -> UpdateResult {
    let Some((host, port, path, secure)) = parse_url(url) else {
        return err_result("更新地址无效（需要 http:// 或 https:// 开头的完整地址）");
    };
    unsafe {
        let agent = to_wide("Corral/0.2.0");
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return err_result("初始化网络会话失败");
        }
        let _ = WinHttpSetTimeouts(session, 8000, 8000, 8000, 12000);
        let host_w = to_wide(&host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), port, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return err_result("无法连接更新服务器");
        }
        let path_w = to_wide(&path);
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let verb = to_wide("GET");
        let req = WinHttpOpenRequest(
            connect,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return err_result("创建 HTTP 请求失败");
        }
        let result = (|| -> UpdateResult {
            if let Err(e) = WinHttpSendRequest(req, None, None, 0, 0, 0) {
                return err_result(format!("发送请求失败：{e}"));
            }
            if let Err(e) = WinHttpReceiveResponse(req, std::ptr::null_mut()) {
                return err_result(format!("读取响应失败：{e}"));
            }
            let mut code: u32 = 0;
            let mut len = size_of::<u32>() as u32;
            let _ = WinHttpQueryHeaders(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut code as *mut u32 as *mut c_void),
                &mut len,
                std::ptr::null_mut(),
            );
            if code != 200 {
                return err_result(format!("服务器返回 HTTP {code}"));
            }
            let mut body: Vec<u8> = Vec::new();
            loop {
                let mut buf = [0u8; 4096];
                let mut read: u32 = 0;
                if let Err(e) = WinHttpReadData(req, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read) {
                    return err_result(format!("下载更新清单失败：{e}"));
                }
                if read == 0 {
                    break;
                }
                body.extend_from_slice(&buf[..read as usize]);
                if body.len() > 512 * 1024 {
                    return err_result("更新清单过大");
                }
            }
            let text = String::from_utf8_lossy(&body);
            let v: serde_json::Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => return err_result(format!("更新清单不是有效 JSON：{e}")),
            };
            let version = v
                .get("version")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .trim_start_matches(['v', 'V'])
                .to_string();
            if version.is_empty() {
                return err_result("更新清单缺少 version 字段");
            }
            let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let notes = v.get("notes").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let newer = version_gt(&version, env!("CARGO_PKG_VERSION"));
            UpdateResult { version, url, notes, newer, error: None }
        })();
        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(version_gt("0.3.0", "0.2.0"));
        assert!(version_gt("0.2.10", "0.2.9"));
        assert!(version_gt("1.0", "0.9.9"));
        assert!(!version_gt("0.2.0", "0.2.0"));
        assert!(!version_gt("0.2.0", "0.2.1"));
        assert!(!version_gt("v0.2.0", "0.2.0.0"));
        assert!(version_gt("0.2.0.1", "0.2.0"));
    }

    #[test]
    fn url_parse() {
        let (h, p, path, s) = parse_url("https://example.com/updates/corral.json").unwrap();
        assert_eq!((h.as_str(), p, path.as_str(), s), ("example.com", 443, "/updates/corral.json", true));
        let (h, p, path, s) = parse_url("http://example.com:8080").unwrap();
        assert_eq!((h.as_str(), p, path.as_str(), s), ("example.com", 8080, "/", false));
        assert!(parse_url("ftp://example.com/x.json").is_none());
        assert!(parse_url("https:///x.json").is_none());
        assert!(parse_url("example.com/x.json").is_none());
        // 没有路径、只有查询串 / 片段：查询串进请求路径，片段不算路径
        let (h, p, path, s) = parse_url("http://example.com?x=1").unwrap();
        assert_eq!((h.as_str(), p, path.as_str(), s), ("example.com", 80, "/?x=1", false));
        let (h, p, path, _) = parse_url("https://example.com#frag").unwrap();
        assert_eq!((h.as_str(), p, path.as_str()), ("example.com", 443, "/"));
        // IPv6 字面量与非法端口
        let (h, p, path, _) = parse_url("http://[::1]:8080/x").unwrap();
        assert_eq!((h.as_str(), p, path.as_str()), ("::1", 8080, "/x"));
        assert!(parse_url("http://example.com:abc/").is_none());
    }
}
