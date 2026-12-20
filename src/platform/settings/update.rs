//! 检查更新与下载安装包（后台线程 + WinHTTP，结果 PostMessage 回设置窗口）：
//! - GitHub 仓库：读 `releases/latest` 的 tag / 说明 / 资产。仓库为私有时需要访问令牌（PAT），
//!   来自设置页输入并存入本地配置，留空时回退环境变量 `GITHUB_TOKEN` / `GH_TOKEN`。
//! - 兼容旧的自定义更新清单 JSON：`{"version":"x.y.z","url":"https://…","notes":"…"}`。
//! - 下载安装包：GitHub 资产先经 API（带令牌）返回 302，跳到带签名的对象存储地址后**不再带令牌**，
//!   流式写入 `%LOCALAPPDATA%\Corral\updates\`，过程中原子变量记进度并通知设置窗口重绘。

use super::*;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle,
    WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

const GH_ACCEPT: &str = "application/vnd.github+json";

/// 安装包体积上限：防止异常 / 恶意服务器无限流把磁盘写满
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// Windows 保留设备名：即使带扩展名（CON.exe）也不能作为文件名
const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// GitHub Release 里可下载的安装包资产
#[derive(Clone)]
pub(crate) struct Asset {
    pub name: String,
    pub size: u64,
    /// GitHub API 资产地址（`https://api.github.com/repos/.../releases/assets/<id>`）
    pub api_url: String,
}

pub(super) struct UpdateResult {
    pub version: String,
    pub notes: String,
    /// 浏览器打开的下载页（Release 页面；自定义清单则为清单里的 url 字段）
    pub page_url: String,
    /// 可直接下载的安装包（自定义清单没有）
    pub asset: Option<Asset>,
    pub newer: bool,
    pub error: Option<String>,
}

pub(super) struct DownloadResult {
    pub version: String,
    pub path: String,
    pub error: Option<String>,
}

/// 下载进度（字节）：paint 每帧读取，供当前页画进度条
static DL_DONE: AtomicU64 = AtomicU64::new(0);
static DL_TOTAL: AtomicU64 = AtomicU64::new(0);

pub(super) fn download_progress() -> (u64, u64) {
    (DL_DONE.load(Ordering::Relaxed), DL_TOTAL.load(Ordering::Relaxed))
}

fn err_result(msg: impl Into<String>) -> UpdateResult {
    UpdateResult {
        version: String::new(),
        notes: String::new(),
        page_url: String::new(),
        asset: None,
        newer: false,
        error: Some(msg.into()),
    }
}

fn err_download(version: String, msg: impl Into<String>) -> DownloadResult {
    DownloadResult { version, path: String::new(), error: Some(msg.into()) }
}

// ---------------------------------------------------------------- 线程入口

pub(super) fn spawn_check(hwnd: HWND, url: String, token: String) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        let res = check(&url, &token);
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

pub(super) fn spawn_download(
    hwnd: HWND,
    api_url: String,
    name: String,
    size: u64,
    token: String,
    version: String,
) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        let token = effective_token(&token).map(|t| clean_token(&t)).filter(|t| !t.is_empty());
        let res = match download(&api_url, &name, size, token.as_deref(), h) {
            Ok(path) => DownloadResult { version, path, error: None },
            Err(e) => err_download(version, e),
        };
        let ptr = Box::into_raw(Box::new(res));
        unsafe {
            if PostMessageW(
                Some(hwnd_from(h)),
                WM_APP_UPDATE_DL_DONE,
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

// ---------------------------------------------------------------- 地址解析

/// `http://` / `https://` 开头的地址拆成（主机, 端口, 路径, 是否 https）；非 http(s) 返回 None
fn parse_url(url: &str) -> Option<(String, u16, String, bool)> {
    let url = url.trim();
    // 用 get 取前缀再切片：直接写 url[..7] 在地址以非 ASCII 字符开头时会切在字符中间直接 panic
    let is_http = url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"));
    let is_https = url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    let (rest, secure, def_port) = if is_http {
        (&url[7..], false, 80u16)
    } else if is_https {
        (&url[8..], true, 443u16)
    } else {
        return None;
    };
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

fn host_of(url: &str) -> Option<String> {
    parse_url(url).map(|(h, _, _, _)| h.to_ascii_lowercase())
}

fn same_host(a: &str, b: &str) -> bool {
    match (host_of(a), host_of(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// 令牌只发给 GitHub 自己的主机，避免重定向时泄漏到对象存储 / 第三方
fn github_host(url: &str) -> bool {
    matches!(host_of(url).as_deref(), Some("api.github.com" | "github.com"))
}

/// 拆掉 http(s):// 前缀，返回（剩余部分, 前缀原文）
fn strip_scheme(s: &str) -> Option<(&str, &'static str)> {
    for p in ["https://", "http://"] {
        if s.get(..p.len()).is_some_and(|x| x.eq_ignore_ascii_case(p)) {
            return Some((&s[p.len()..], p));
        }
    }
    None
}

fn valid_slug(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// 识别 GitHub 仓库：`owner/repo`、`https://github.com/owner/repo[.git|/…]`、
/// `https://api.github.com/repos/owner/repo…`，返回 (owner, repo)
fn github_repo(url: &str) -> Option<(String, String)> {
    let raw = url.trim();
    let bare = raw.split(['?', '#']).next().unwrap_or(raw).trim_end_matches('/');
    if bare.is_empty() {
        return None;
    }
    if !bare.contains("://") {
        let mut it = bare.split('/');
        let owner = it.next()?;
        let repo_raw = it.next()?;
        let repo = repo_raw.strip_suffix(".git").unwrap_or(repo_raw);
        if it.next().is_some() || !valid_slug(owner) || !valid_slug(repo) {
            return None;
        }
        return Some((owner.to_string(), repo.to_string()));
    }
    let rest = strip_scheme(bare)?.0;
    let (authority, path) = rest.split_once('/')?;
    let host = authority
        .split(':')
        .next()
        .unwrap_or(authority)
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let (owner, repo) = if host == "github.com" && segs.len() >= 2 {
        (segs[0], segs[1])
    } else if host == "api.github.com" && segs.len() >= 3 && segs[0] == "repos" {
        (segs[1], segs[2])
    } else {
        return None;
    };
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if !valid_slug(owner) || !valid_slug(repo) {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

/// 重定向目标转绝对地址（支持绝对地址、`//host/path`、`/path` 与同目录相对路径）
fn resolve_url(base: &str, location: &str) -> String {
    let loc = location.trim();
    if strip_scheme(loc).is_some() {
        return loc.to_string();
    }
    if let Some(rest) = loc.strip_prefix("//") {
        let scheme = if base.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("https:")) { "https:" } else { "http:" };
        return format!("{scheme}//{rest}");
    }
    let Some((rest, scheme)) = strip_scheme(base) else { return loc.to_string() };
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    if loc.starts_with('/') {
        format!("{scheme}{authority}{loc}")
    } else {
        let dir = &path[..path.rfind('/').map(|i| i + 1).unwrap_or(0)];
        format!("{scheme}{authority}{dir}{loc}")
    }
}

/// 是否为 https:// 开头的地址（忽略大小写）
fn scheme_is_https(url: &str) -> bool {
    url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

/// 是否带显式协议前缀（`scheme:`，RFC 3986 形式）。用于识别 `file:` / `javascript:` 等
/// 非 http(s) 重定向目标——`resolve_url` 只认 http(s)，不识别的话会把它们当相对路径拼到站点后面。
fn has_explicit_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else { return false };
    let scheme = &s[..colon];
    let mut it = scheme.chars();
    it.next().is_some_and(|c| c.is_ascii_alphabetic())
        && it.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// 解析重定向目标并做安全校验：
/// - 目标必须是合法的 http(s) 绝对地址（file: / javascript: 等协议一律拒绝）；
/// - 当前是 HTTPS 而目标是明文 HTTP 时拒绝：防止中间人把 API / 下载降级到明文，令牌与安装包都不该走明文。
fn resolve_redirect(cur: &str, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if strip_scheme(loc).is_none() && has_explicit_scheme(loc) {
        return Err(format!("拒绝非 http(s) 协议的重定向：{loc}"));
    }
    let next = resolve_url(cur, loc);
    let Some((host, _, _, secure)) = parse_url(&next) else {
        return Err(format!("拒绝无效的重定向地址：{next}"));
    };
    if scheme_is_https(cur) && !secure {
        return Err(format!("拒绝从 HTTPS 降级到明文 HTTP 的重定向（{host}）"));
    }
    Ok(next)
}

/// 浏览器可安全打开的外部链接：只允许 http:// / https://
/// （页面链接来自 Release 元数据或自定义更新清单，不能把 file: / 自定义协议交给系统外壳去执行）
pub(super) fn safe_browser_url(url: &str) -> bool {
    parse_url(url).is_some()
}

// ---------------------------------------------------------------- 令牌

fn clean_token(t: &str) -> String {
    t.chars().filter(|c| c.is_ascii_graphic()).collect()
}

/// 配置里的令牌优先；为空时回退环境变量 GITHUB_TOKEN / GH_TOKEN
fn effective_token(cfg_token: &str) -> Option<String> {
    let t = cfg_token.trim();
    if !t.is_empty() {
        return Some(t.to_string());
    }
    for k in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(v) = std::env::var(k) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------- HTTP（WinHTTP）

type RawHandle = *mut core::ffi::c_void;

/// WinHTTP 句柄的 RAII 包装（Drop 时关闭）
struct Handle(RawHandle);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// 一次 GET 往返的结果：`req` 用于继续读响应体；字段声明顺序保证 req 先于 connect / session 关闭
struct Resp {
    req: Handle,
    _connect: Handle,
    _session: Handle,
    status: u32,
    location: Option<String>,
}

unsafe fn read_body_all(req: RawHandle, max: usize) -> Result<Vec<u8>, String> {
    let mut body: Vec<u8> = Vec::new();
    // 缓冲放循环外复用，避免每次读取都在栈上重新清零 8KB
    let mut buf = [0u8; 8192];
    loop {
        let mut read: u32 = 0;
        if let Err(e) = unsafe {
            WinHttpReadData(req, buf.as_mut_ptr() as *mut core::ffi::c_void, buf.len() as u32, &mut read)
        } {
            return Err(format!("读取响应失败：{e}"));
        }
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buf[..read as usize]);
        if body.len() > max {
            return Err("响应内容过大".to_string());
        }
    }
    Ok(body)
}

unsafe fn query_location(req: RawHandle) -> Option<String> {
    unsafe {
        let mut len: u32 = 0;
        let _ = WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            None,
            &mut len,
            std::ptr::null_mut(),
        );
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 2];
        let mut len2 = (buf.len() * 2) as u32;
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            &mut len2,
            std::ptr::null_mut(),
        )
        .ok()?;
        let n = ((len2 as usize) / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        let s = s.trim_matches('\0').trim();
        if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        }
    }
}

unsafe fn query_content_length(req: RawHandle) -> Option<u64> {
    let mut value: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut value as *mut u32 as *mut core::ffi::c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .is_ok()
    };
    if ok && size == size_of::<u32>() as u32 {
        Some(value as u64)
    } else {
        None
    }
}

/// 发一次 GET 并读完响应头（响应体留给调用方决定：get_text 读文本，download 流式写盘）
///
/// 显式关闭 WinHTTP 自动重定向（302 自己处理）：GitHub 私有仓库下载资产会 302 到
/// `objects.githubusercontent.com` 的签名地址，那里不能再带 Authorization 头。
unsafe fn send_get(url: &str, headers: &str, recv_ms: i32) -> Result<Resp, String> {
    let Some((host, port, path, secure)) = parse_url(url) else {
        return Err("更新地址无效（需要 http:// 或 https:// 开头的完整地址）".to_string());
    };
    let agent = format!("Corral/{}", env!("CARGO_PKG_VERSION"));
    let agent_w = to_wide(&agent);
    let session = unsafe {
        WinHttpOpen(
            PCWSTR(agent_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("初始化网络会话失败".to_string());
    }
    let session = Handle(session);
    let _ = unsafe { WinHttpSetTimeouts(session.0, 8000, 8000, 8000, recv_ms) };
    let host_w = to_wide(&host);
    let connect = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0) };
    if connect.is_null() {
        return Err("无法连接更新服务器".to_string());
    }
    let connect = Handle(connect);
    let path_w = to_wide(&path);
    let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
    let verb = to_wide("GET");
    let req = unsafe {
        WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req.is_null() {
        return Err("创建 HTTP 请求失败".to_string());
    }
    let req = Handle(req);
    unsafe {
        let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_le_bytes();
        let _ = WinHttpSetOption(
            Some(req.0 as *const core::ffi::c_void),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&never),
        );
        if !headers.is_empty() {
            let h = to_wide(headers);
            let _ = WinHttpAddRequestHeaders(
                req.0,
                &h[..h.len() - 1],
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            );
        }
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|e| format!("发送请求失败：{e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| format!("读取响应失败：{e}"))?;
    }
    let mut status: u32 = 0;
    let mut len = size_of::<u32>() as u32;
    unsafe {
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut core::ffi::c_void),
            &mut len,
            std::ptr::null_mut(),
        );
    }
    let location = unsafe { query_location(req.0) };
    Ok(Resp { req, _connect: connect, _session: session, status, location })
}

/// GET 文本/JSON：最多跟 5 次重定向；跨主机时丢掉 Authorization 头
fn get_text(url: &str, token: Option<&str>, accept: Option<&str>, max_body: usize) -> Result<(u32, Vec<u8>), String> {
    let mut url = url.trim().to_string();
    let mut token = token.map(|t| t.to_string());
    for _hop in 0..6 {
        let mut headers = format!("User-Agent: Corral/{}\r\n", env!("CARGO_PKG_VERSION"));
        if let Some(a) = accept {
            headers.push_str(&format!("Accept: {a}\r\n"));
            if a == GH_ACCEPT {
                headers.push_str("X-GitHub-Api-Version: 2022-11-28\r\n");
            }
        }
        // 只把令牌发给 GitHub 主机，且必须是 HTTPS：明文 HTTP 下绝不附带 Authorization
        if let Some(t) = token.as_deref()
            && github_host(&url)
            && scheme_is_https(&url) {
                headers.push_str(&format!("Authorization: Bearer {t}\r\n"));
            }
        let resp = unsafe { send_get(&url, &headers, 20000)? };
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp.location.as_deref() else {
                return Ok((resp.status, Vec::new()));
            };
            let next = resolve_redirect(&url, loc)?;
            if !same_host(&url, &next) {
                token = None;
            }
            url = next;
            continue;
        }
        let body = unsafe { read_body_all(resp.req.0, max_body)? };
        return Ok((resp.status, body));
    }
    Err("重定向次数过多".to_string())
}

// ---------------------------------------------------------------- 检查更新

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

fn check(url: &str, token: &str) -> UpdateResult {
    let token = effective_token(token).map(|t| clean_token(&t)).filter(|t| !t.is_empty());
    let raw = url.trim();
    if raw.is_empty() {
        return err_result("请先填写 GitHub 仓库地址或更新清单地址");
    }
    if let Some((owner, repo)) = github_repo(raw) {
        return check_github(&owner, &repo, token.as_deref());
    }
    // 看着像 GitHub 但解析不出 owner/repo：给明确提示，别拿 HTML 当清单解析
    if let Some((rest, _)) = strip_scheme(raw) {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase();
        if matches!(host.as_str(), "github.com" | "www.github.com" | "api.github.com") {
            return err_result("GitHub 仓库地址不完整：应为 https://github.com/<owner>/<repo>");
        }
    }
    check_manifest(raw)
}

fn check_github(owner: &str, repo: &str, token: Option<&str>) -> UpdateResult {
    let url = format!("https://api.github.com/repos/{owner}/{repo}/releases/latest");
    let (status, body) = match get_text(&url, token, Some(GH_ACCEPT), 1024 * 1024) {
        Ok(v) => v,
        Err(e) => return err_result(e),
    };
    match status {
        200 => parse_release(&body, owner, repo),
        404 if token.is_none() => err_result(
            "仓库不存在或为私有仓库（404）：请在「访问令牌」填入 GitHub Token（只需 repo 读取权限）",
        ),
        404 => err_result("仓库或 Release 不存在（404）：确认已发布 Release 且 Token 有读取权限"),
        401 => err_result("访问令牌无效或已过期（401）"),
        403 => err_result("GitHub 拒绝访问（403）：Token 权限不足或触发 API 频率限制"),
        s => err_result(format!("GitHub API 返回 HTTP {s}")),
    }
}

fn pick_asset(assets: &[Asset], version: &str) -> Option<Asset> {
    let lower = |a: &Asset| a.name.to_ascii_lowercase();
    let exact = format!("corral-setup-{}.exe", version.to_ascii_lowercase());
    assets
        .iter()
        .find(|a| lower(a) == exact)
        .or_else(|| {
            assets
                .iter()
                .find(|a| lower(a).starts_with("corral-setup-") && lower(a).ends_with(".exe"))
        })
        .or_else(|| assets.iter().find(|a| lower(a).ends_with(".exe")))
        .or_else(|| assets.iter().find(|a| lower(a).ends_with(".zip")))
        .cloned()
}

fn parse_release(body: &[u8], owner: &str, repo: &str) -> UpdateResult {
    let v: serde_json::Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return err_result(format!("GitHub 返回内容不是有效 JSON：{e}")),
    };
    let version = v
        .get("tag_name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if version.is_empty() {
        return err_result("最新 Release 缺少 tag_name（版本标签）");
    }
    let notes = v.get("body").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let html = v.get("html_url").and_then(|x| x.as_str()).unwrap_or("").trim();
    let page_url = if html.is_empty() {
        format!("https://github.com/{owner}/{repo}/releases")
    } else {
        html.to_string()
    };
    let mut assets: Vec<Asset> = Vec::new();
    if let Some(arr) = v.get("assets").and_then(|x| x.as_array()) {
        for a in arr {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let api_url = a.get("url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let size = a.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
            if !name.is_empty() && api_url.starts_with("https://api.github.com/") {
                assets.push(Asset { name, size, api_url });
            }
        }
    }
    let asset = pick_asset(&assets, &version);
    let newer = version_gt(&version, env!("CARGO_PKG_VERSION"));
    UpdateResult { version, notes, page_url, asset, newer, error: None }
}

fn parse_manifest(body: &[u8]) -> UpdateResult {
    let text = String::from_utf8_lossy(body);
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
    let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let notes = v.get("notes").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let newer = version_gt(&version, env!("CARGO_PKG_VERSION"));
    UpdateResult { version, notes, page_url: url, asset: None, newer, error: None }
}

fn check_manifest(url: &str) -> UpdateResult {
    let (status, body) = match get_text(url, None, None, 512 * 1024) {
        Ok(v) => v,
        Err(e) => return err_result(e),
    };
    if status != 200 {
        return err_result(format!("更新清单服务器返回 HTTP {status}"));
    }
    parse_manifest(&body)
}

// ---------------------------------------------------------------- 下载安装包

fn updates_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Corral").join("updates")
}

/// 资产文件名只保留安全字符，防止路径穿越
fn safe_file_name(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let s = s.trim_matches('.').to_string();
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if s.is_empty() || s.contains("..") || RESERVED_DEVICE_NAMES.contains(&stem.as_str()) {
        "Corral-Setup.exe".to_string()
    } else {
        s
    }
}

/// 从 GitHub 错误响应里取出 `message` 字段（提高可读性）
fn gh_message(body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    let s = v.get("message").and_then(|m| m.as_str()).unwrap_or("").trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn download(
    api_url: &str,
    name: &str,
    expected: u64,
    token: Option<&str>,
    hwnd: isize,
) -> Result<String, String> {
    let dir = updates_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建下载目录失败（{}）：{e}", dir.display()))?;
    let final_path = dir.join(safe_file_name(name));
    if expected > MAX_DOWNLOAD_BYTES {
        return Err(format!("安装包大小超过上限（{} 字节），拒绝下载", expected));
    }
    // 之前已经下载好且大小一致的直接用，不重复下
    if expected > 0 && std::fs::metadata(&final_path).map(|m| m.len() == expected).unwrap_or(false) {
        DL_DONE.store(expected, Ordering::Relaxed);
        DL_TOTAL.store(expected, Ordering::Relaxed);
        return Ok(final_path.to_string_lossy().into_owned());
    }
    let part_path = PathBuf::from(format!("{}.part", final_path.display()));
    DL_DONE.store(0, Ordering::Relaxed);
    DL_TOTAL.store(expected, Ordering::Relaxed);

    let mut url = api_url.to_string();
    let mut token = token.map(|t| t.to_string());
    let mut got: Option<Resp> = None;
    for _hop in 0..6 {
        let mut headers = format!(
            "User-Agent: Corral/{}\r\nAccept: application/octet-stream\r\n",
            env!("CARGO_PKG_VERSION")
        );
        // 只把令牌发给 GitHub 主机，且必须是 HTTPS：明文 HTTP 下绝不附带 Authorization
        if let Some(t) = token.as_deref()
            && github_host(&url)
            && scheme_is_https(&url) {
                headers.push_str(&format!("Authorization: Bearer {t}\r\n"));
            }
        let resp = unsafe { send_get(&url, &headers, 30000)? };
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp.location.as_deref() else {
                return Err(format!("下载重定向缺少 Location（HTTP {}）", resp.status));
            };
            let next = resolve_redirect(&url, loc)?;
            if !same_host(&url, &next) {
                token = None;
            }
            url = next;
            continue;
        }
        if resp.status != 200 {
            let detail = unsafe { read_body_all(resp.req.0, 8192).ok() }.and_then(|b| gh_message(&b));
            let mut msg = format!("下载安装包失败：HTTP {}", resp.status);
            if let Some(d) = detail {
                msg.push_str(&format!("（{d}）"));
            }
            return Err(msg);
        }
        got = Some(resp);
        break;
    }
    let Some(resp) = got else {
        return Err("下载重定向次数过多".to_string());
    };
    let clen = unsafe { query_content_length(resp.req.0) };
    let want = if expected > 0 { expected } else { clen.unwrap_or(0) };
    if want > MAX_DOWNLOAD_BYTES {
        return Err(format!("安装包大小超过上限（{want} 字节），拒绝下载"));
    }
    if want > 0 {
        DL_TOTAL.store(want, Ordering::Relaxed);
    }

    let mut file = std::fs::File::create(&part_path).map_err(|e| format!("创建临时文件失败：{e}"))?;
    // 256KB 堆缓冲循环外复用：块更大、WinHTTP 读取与文件写入调用更少，也不在每轮循环清零
    let mut buf = vec![0u8; 256 * 1024];
    let mut total: u64 = 0;
    let mut last_post = Instant::now();
    loop {
        let mut read: u32 = 0;
        if let Err(e) = unsafe {
            WinHttpReadData(resp.req.0, buf.as_mut_ptr() as *mut core::ffi::c_void, buf.len() as u32, &mut read)
        } {
            drop(file);
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("下载中断：{e}"));
        }
        if read == 0 {
            break;
        }
        if let Err(e) = file.write_all(&buf[..read as usize]) {
            drop(file);
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("写入下载文件失败：{e}"));
        }
        total += read as u64;
        if total > MAX_DOWNLOAD_BYTES {
            drop(file);
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("安装包超过最大允许大小（{MAX_DOWNLOAD_BYTES} 字节），已中止下载"));
        }
        DL_DONE.store(total, Ordering::Relaxed);
        if last_post.elapsed() >= Duration::from_millis(120) {
            last_post = Instant::now();
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd_from(hwnd)),
                    WM_APP_UPDATE_PROGRESS,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
    drop(file);
    drop(resp);
    if want > 0 && total != want {
        let _ = std::fs::remove_file(&part_path);
        return Err(format!("下载文件大小不符（期望 {want} 字节，实际 {total} 字节）"));
    }
    if let Err(e) = std::fs::rename(&part_path, &final_path) {
        let _ = std::fs::remove_file(&part_path);
        return Err(format!("保存安装包失败：{e}"));
    }
    DL_DONE.store(total, Ordering::Relaxed);
    Ok(final_path.to_string_lossy().into_owned())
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

    #[test]
    fn github_repo_forms() {
        let want = Some(("QianLuo-Ly".to_string(), "Corral".to_string()));
        assert_eq!(github_repo("https://github.com/QianLuo-Ly/Corral"), want);
        assert_eq!(github_repo("https://github.com/QianLuo-Ly/Corral.git"), want);
        assert_eq!(github_repo("https://github.com/QianLuo-Ly/Corral/"), want);
        assert_eq!(github_repo("https://github.com/QianLuo-Ly/Corral/releases"), want);
        assert_eq!(github_repo("https://www.github.com/QianLuo-Ly/Corral?tab=x"), want);
        assert_eq!(github_repo("http://github.com/QianLuo-Ly/Corral"), want);
        assert_eq!(
            github_repo("https://api.github.com/repos/QianLuo-Ly/Corral/releases/latest"),
            want
        );
        assert_eq!(github_repo("QianLuo-Ly/Corral"), want);
        assert_eq!(github_repo("QianLuo-Ly/Corral.git"), want);
        // 非仓库地址交给自定义清单逻辑
        assert!(github_repo("https://example.com/update.json").is_none());
        assert!(github_repo("https://github.com/QianLuo-Ly").is_none());
        assert!(github_repo("https://github.com/").is_none());
        assert!(github_repo("a/b/c").is_none());
        assert!(github_repo("").is_none());
    }

    #[test]
    fn redirect_resolve() {
        assert_eq!(
            resolve_url("https://api.github.com/repos/o/r/releases/assets/1", "https://objects.githubusercontent.com/x?sig=1"),
            "https://objects.githubusercontent.com/x?sig=1"
        );
        assert_eq!(resolve_url("https://a.com/x/y", "//b.com/z"), "https://b.com/z");
        assert_eq!(resolve_url("https://a.com/x/y", "/z"), "https://a.com/z");
        assert_eq!(resolve_url("https://a.com/x/y", "z"), "https://a.com/x/z");
    }

    #[test]
    fn release_parse_picks_installer() {
        let body = r#"{
            "tag_name": "v0.4.0",
            "body": "修复与改进",
            "html_url": "https://github.com/QianLuo-Ly/Corral/releases/tag/v0.4.0",
            "assets": [
                {"name": "Corral-0.4.0.zip", "size": 100, "url": "https://api.github.com/repos/QianLuo-Ly/Corral/releases/assets/1"},
                {"name": "Corral-Setup-0.4.0.exe", "size": 12345678, "url": "https://api.github.com/repos/QianLuo-Ly/Corral/releases/assets/2"},
                {"name": "evil", "size": 1, "url": "https://evil.example/x"}
            ]
        }"#;
        let r = parse_release(body.as_bytes(), "QianLuo-Ly", "Corral");
        assert!(r.error.is_none());
        assert_eq!(r.version, "0.4.0");
        assert_eq!(r.notes, "修复与改进");
        assert_eq!(
            r.page_url,
            "https://github.com/QianLuo-Ly/Corral/releases/tag/v0.4.0"
        );
        let asset = r.asset.expect("应挑出安装包资产");
        assert_eq!(asset.name, "Corral-Setup-0.4.0.exe");
        assert_eq!(asset.size, 12345678);
        assert_eq!(asset.api_url, "https://api.github.com/repos/QianLuo-Ly/Corral/releases/assets/2");
        // 非 api.github.com 的地址不收入资产列表
        let a = Asset { name: "a.exe".into(), size: 1, api_url: "https://evil.example/x".into() };
        assert!(pick_asset(&[a], "1.0.0").is_some(), "兜底匹配任意 exe");
    }

    #[test]
    fn file_name_sanitized() {
        assert_eq!(safe_file_name("Corral-Setup-0.3.0.exe"), "Corral-Setup-0.3.0.exe");
        assert_eq!(safe_file_name("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(safe_file_name("a/b\\c:d.exe"), "abcd.exe");
        assert_eq!(safe_file_name("..."), "Corral-Setup.exe");
        assert_eq!(safe_file_name(""), "Corral-Setup.exe");
        // Windows 保留设备名（带不带扩展名都不行）一律回退到安全默认名
        assert_eq!(safe_file_name("CON.exe"), "Corral-Setup.exe");
        assert_eq!(safe_file_name("nul"), "Corral-Setup.exe");
        assert_eq!(safe_file_name("LPT1.bat"), "Corral-Setup.exe");
        assert_eq!(safe_file_name("COM0.exe"), "COM0.exe");
        // 多点 / 中间带点的普通文件名不误伤
        assert_eq!(safe_file_name("Corral-Setup-0.4.0.exe"), "Corral-Setup-0.4.0.exe");
    }

    #[test]
    fn redirects_never_downgrade_to_plain_http_or_foreign_scheme() {
        // HTTPS → HTTP：拒绝（无论是否同一主机）
        assert!(resolve_redirect("https://api.github.com/repos/o/r/releases/latest", "http://api.github.com/x").is_err());
        assert!(resolve_redirect("https://api.github.com/repos/o/r/releases/latest", "http://evil.example/x").is_err());
        // https 下的协议相对地址自动继承 https，放行
        assert_eq!(
            resolve_redirect("https://api.github.com/a/b", "//objects.githubusercontent.com/x").unwrap(),
            "https://objects.githubusercontent.com/x"
        );
        // 相对路径保持 https
        assert_eq!(
            resolve_redirect("https://api.github.com/a/b", "c").unwrap(),
            "https://api.github.com/a/c"
        );
        // 非 http(s) 协议一律拒绝
        assert!(resolve_redirect("https://api.github.com/a", "file:///C:/Windows/System32/calc.exe").is_err());
        assert!(resolve_redirect("https://api.github.com/a", "javascript:alert(1)").is_err());
        assert!(resolve_redirect("https://api.github.com/a", "ftp://evil.example/x").is_err());
        // 从 http 升到 https 允许
        assert_eq!(resolve_redirect("http://example.com/a", "https://example.com/b").unwrap(), "https://example.com/b");
        // 方案校验：只放行 http / https
        assert!(safe_browser_url("https://github.com/o/r/releases"));
        assert!(safe_browser_url("http://example.com/update.json"));
        assert!(!safe_browser_url("file:///C:/evil.exe"));
        assert!(!safe_browser_url("javascript:alert(1)"));
        assert!(!safe_browser_url("ftp://example.com/x"));
        assert!(!safe_browser_url(""));
        // 令牌只发给 https 的 github 主机：明文 http://github.com 不满足 scheme_is_https
        assert!(scheme_is_https("https://api.github.com/x"));
        assert!(!scheme_is_https("http://api.github.com/x"));
        // 两个条件必须同时成立：https 但不是 github 主机 / 是 github 主机但走 http 都不附带令牌
        assert!(!(github_host("https://evil.example/x") && scheme_is_https("https://evil.example/x")));
        assert!(!(github_host("http://api.github.com/x") && scheme_is_https("http://api.github.com/x")));
        assert!(github_host("https://api.github.com/x") && scheme_is_https("https://api.github.com/x"));
    }

    #[test]
    fn version_and_manifest_boundaries() {
        // 段数不同按缺省 0 比较；非法段按 0；前后空白与 v 前缀忽略；相等不算更新
        assert!(!version_gt("1.0", "1.0.0"));
        assert!(version_gt("1.0.0.1", "1.0"));
        assert!(version_gt("  v1.2.3 ", "1.2.2"));
        assert!(!version_gt("1.2.x", "1.2.0"));
        assert!(version_gt("1.2.1", "1.2.x"));
        assert!(!version_gt("", ""));
        // 清单：缺 version 明确报错；正常解析成功并比较是否更新
        let err = parse_manifest(br#"{"url":"https://example.com/x"}"#);
        assert!(err.error.is_some());
        let r = parse_manifest(br#"{"version":"v99.0.0","url":"https://example.com/dl","notes":"notes"}"#);
        assert!(r.error.is_none());
        assert_eq!(r.version, "99.0.0");
        assert_eq!(r.page_url, "https://example.com/dl");
        assert!(r.asset.is_none());
        assert!(r.newer, "99.0.0 应比当前版本新");
        let r = parse_manifest(br#"{"version":"0.0.1"}"#);
        assert!(r.error.is_none() && !r.newer, "0.0.1 不应比当前版本新");
        assert!(parse_manifest(b"not json").error.is_some());
        // 发布页缺少 html_url 时退回仓库 releases 页
        let r = parse_release(br#"{"tag_name":"v0.5.0","assets":[]}"#, "o", "r");
        assert_eq!(r.page_url, "https://github.com/o/r/releases");
        assert!(r.asset.is_none());
        assert!(r.newer);
        // 缺 tag_name 报错
        assert!(parse_release(b"{}", "o", "r").error.is_some());
        // 资产筛选优先级：精确版本 > 其他 setup exe > 任意 exe > zip；无资产返回 None
        let mk = |name: &str| Asset { name: name.into(), size: 1, api_url: "https://api.github.com/x".into() };
        let assets = vec![mk("Corral-0.5.0.zip"), mk("other.exe"), mk("Corral-Setup-0.4.0.exe"), mk("Corral-Setup-0.5.0.EXE")];
        assert_eq!(pick_asset(&assets, "0.5.0").unwrap().name, "Corral-Setup-0.5.0.EXE");
        let assets = vec![mk("Corral-0.5.0.zip"), mk("other.exe"), mk("Corral-Setup-0.4.0.exe")];
        assert_eq!(pick_asset(&assets, "0.5.0").unwrap().name, "Corral-Setup-0.4.0.exe");
        let assets = vec![mk("Corral-0.5.0.zip"), mk("portable.exe")];
        assert_eq!(pick_asset(&assets, "0.5.0").unwrap().name, "portable.exe");
        let assets = vec![mk("Corral-0.5.0.zip")];
        assert_eq!(pick_asset(&assets, "0.5.0").unwrap().name, "Corral-0.5.0.zip");
        assert!(pick_asset(&[], "0.5.0").is_none());
    }

    #[test]
    fn redirect_and_repo_validation_edges() {
        // 相对路径基于上级目录；无路径 base 也能拼出根路径；协议相对保留 https
        assert_eq!(resolve_url("https://a.com/updates/corral.json", "next.json"), "https://a.com/updates/next.json");
        assert_eq!(resolve_url("https://a.com", "x.json"), "https://a.com/x.json");
        assert_eq!(resolve_url("http://a.com/x/y", "//b.com/z"), "http://b.com/z");
        assert_eq!(resolve_url("http://a.com/x", "https://c.com/z"), "https://c.com/z");
        // 非法仓库形态
        assert!(github_repo("https://github.com/o").is_none());
        assert!(github_repo("https://gitlab.com/o/r").is_none());
        assert!(github_repo("https://api.github.com/users/o").is_none());
        assert!(github_repo("o/r/extra").is_none());
        assert!(github_repo("https://github.com/坏/r").is_none());
        assert!(github_repo("owner/").is_none());
    }
}
