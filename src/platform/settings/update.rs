//! 检查更新与下载安装包（后台线程 + WinHTTP，结果 PostMessage 回设置窗口）：
//! - GitHub 仓库：读 `releases/latest` 的 tag / 说明 / 资产。仓库为私有时需要访问令牌（PAT），
//!   来自设置页输入并存入本地配置，留空时回退环境变量 `GITHUB_TOKEN` / `GH_TOKEN`。
//! - 兼容旧的自定义更新清单 JSON：`{"version":"x.y.z","url":"https://…","notes":"…"}`。
//! - 下载安装包：GitHub 资产先经 API（带令牌）返回 302，跳到带签名的对象存储地址后**不再带令牌**，
//!   流式写入数据目录下的 `updates\`（默认 `<程序目录>\data\updates`），过程中原子变量记进度并通知设置窗口重绘。

use super::*;
use crate::net::update::*;
pub(crate) use crate::net::update::{Asset, UpdateResult};
pub(super) use crate::net::update::safe_browser_url;

pub(super) struct DownloadResult {
    pub version: String,
    pub path: String,
    pub error: Option<String>,
}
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
/// 下载进度（字节）：paint 每帧读取，供当前页画进度条
static DL_DONE: AtomicU64 = AtomicU64::new(0);
static DL_TOTAL: AtomicU64 = AtomicU64::new(0);

pub(super) fn download_progress() -> (u64, u64) {
    (DL_DONE.load(Ordering::Relaxed), DL_TOTAL.load(Ordering::Relaxed))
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
    let agent = format!("Corral/{}", env!("CORRAL_VERSION"));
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
        let mut headers = format!("User-Agent: Corral/{}\r\n", env!("CORRAL_VERSION"));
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
    crate::paths::updates_dir()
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
            env!("CORRAL_VERSION")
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
