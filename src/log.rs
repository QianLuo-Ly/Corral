//! 全局运行日志与异常记录。
//!
//! 日志按天写在 `%LOCALAPPDATA%\Corral\logs\corral-YYYY-MM-DD.log`（可用 `CORRAL_LOG_DIR` 覆盖，
//! 保留 14 天），每行带本地时间、级别、进程号。排查问题时直接看这个目录即可。
//!
//! 记录来源：
//! - **panic**：`std::panic::set_hook` 捕获（包括跨 FFI 前就被 abort 的），记线程、位置、消息、回溯；
//! - **未处理的 Windows 异常**（访问冲突 / 栈溢出等 native 崩溃）：`SetUnhandledExceptionFilter`
//!   记录异常码、出错地址与所属模块，随后交还系统走默认崩溃流程；
//! - **程序主动报的错**：`log_error!` / `log_warn!` 写文件并照旧输出到 stderr；`log_info!` 只写文件；
//! - **进程入口错误**：`main` 里 `run_main()` 返回的 `Err` 统一记一条 ERROR。
//!
//! 所有写入都是 append + flush，日志量很小不会成为瓶颈；写文件失败时静默忽略，绝不影响主流程。

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
#[cfg(not(test))]
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::{HMODULE, SYSTEMTIME};
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::PCWSTR;

/// 日志保留天数，超期的 `corral-*.log` 在下次启动时清掉
const LOG_RETENTION_DAYS: u64 = 14;
const FILE_PREFIX: &str = "corral-";
const FILE_SUFFIX: &str = ".log";

static INIT: Once = Once::new();
#[cfg(not(test))]
static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();
/// panic hook 重入保护
static IN_PANIC_HOOK: AtomicBool = AtomicBool::new(false);
/// 异常过滤器重入保护
static IN_CRASH_FILTER: AtomicBool = AtomicBool::new(false);

/// 日志级别：ERROR / WARN 同时输出到 stderr，INFO 只写文件
#[derive(Clone, Copy)]
pub enum Level {
    Error,
    Warn,
    Info,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
        }
    }
}

/// 写一条 ERROR（同时输出到 stderr）
#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::log::record($crate::log::Level::Error, format_args!($($arg)*))
    };
}

/// 写一条 WARN（同时输出到 stderr）
#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::log::record($crate::log::Level::Warn, format_args!($($arg)*))
    };
}

/// 写一条 INFO（只进日志文件，不刷 stderr）
#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::log::record($crate::log::Level::Info, format_args!($($arg)*))
    };
}

/// 日志目录（默认 `%LOCALAPPDATA%\Corral\logs`，不存在会创建）
pub fn log_dir() -> PathBuf {
    log_dir_path()
}

fn resolve_log_dir() -> PathBuf {
    let dir = std::env::var_os("CORRAL_LOG_DIR")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| {
            let base = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(std::env::temp_dir);
            base.join("Corral").join("logs")
        });
    let _ = fs::create_dir_all(&dir);
    dir
}

fn log_dir_path() -> PathBuf {
    #[cfg(not(test))]
    {
        LOG_DIR.get_or_init(resolve_log_dir).clone()
    }
    // 测试并行且可能临时改 CORRAL_LOG_DIR：不把首次解析结果缓存成全局，避免用例互相踩
    #[cfg(test)]
    {
        resolve_log_dir()
    }
}

/// 当前这一天的日志文件路径
pub fn current_log_path() -> PathBuf {
    let now = unsafe { GetLocalTime() };
    log_dir().join(file_name(&now))
}

/// 安装日志初始化：清理过期日志、挂 panic hook 与 native 异常过滤器。
/// 必须在 `main` 最开始调用一次（幂等）。
pub fn init() {
    INIT.call_once(|| {
        prune_old_logs(&log_dir());
        install_panic_hook();
        install_crash_filter();
    });
}

/// 写入一条日志（宏 `log_error!` / `log_warn!` / `log_info!` 的底层入口）
pub fn record(level: Level, args: fmt::Arguments<'_>) {
    let msg = args.to_string();
    if matches!(level, Level::Error | Level::Warn) {
        // 保留原来的控制台输出习惯，方便命令行 / 调试器里看
        eprintln!("[corral] {msg}");
    }
    emit(level.tag(), &msg);
}

fn file_name(st: &SYSTEMTIME) -> String {
    format!(
        "{FILE_PREFIX}{:04}-{:02}-{:02}{FILE_SUFFIX}",
        st.wYear, st.wMonth, st.wDay
    )
}

fn stamp_of(st: &SYSTEMTIME) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

/// 拼一行日志：首行带时间戳 / 级别，多行消息（如 panic 回溯）后续行缩进
pub fn format_line(stamp: &str, tag: &str, pid: u32, msg: &str) -> String {
    let head = format!("[{stamp}] [{tag}] [pid {pid}] ");
    let mut out = String::with_capacity(head.len() + msg.len() + 16);
    for (i, l) in msg.split('\n').enumerate() {
        if i == 0 {
            out.push_str(&head);
        } else {
            out.push_str("\n    ");
        }
        out.push_str(l);
    }
    out.push('\n');
    out
}

/// 追加写文件（一行 / 一次 emit 一把锁，写完立刻 flush，崩溃也不丢已写内容）
#[cfg(test)]
fn append(dir: &Path, name: &str, text: &str) -> bool {
    append_cached(dir, name, text)
}

/// 复用打开着的日志文件句柄，跨天（路径变化）/ 写失败时自动重开；每行仍立刻 flush 保证崩溃不丢
struct Sink {
    path: PathBuf,
    file: File,
}
static SINK: Mutex<Option<Sink>> = Mutex::new(None);

fn append_cached(dir: &Path, name: &str, text: &str) -> bool {
    let path = dir.join(name);
    let mut sink = match SINK.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if !matches!(sink.as_ref(), Some(s) if s.path == path) {
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(file) => *sink = Some(Sink { path, file }),
            Err(_) => return false,
        }
    }
    let Some(s) = sink.as_mut() else { return false };
    if s.file.write_all(text.as_bytes()).is_err() || s.file.flush().is_err() {
        *sink = None;
        return false;
    }
    true
}

/// 写一条带级别标签的记录到当天的日志文件（不碰 stderr）
fn emit(tag: &str, msg: &str) {
    let dir = log_dir_path();
    let now = unsafe { GetLocalTime() };
    let name = file_name(&now);
    let line = format_line(&stamp_of(&now), tag, std::process::id(), msg);
    if !append_cached(&dir, &name, &line) {
        // 目录被外部清掉了：重建一次再试
        let _ = fs::create_dir_all(&dir);
        let _ = append_cached(&dir, &name, &line);
    }
}

/// panic 钩子：记录线程 / 位置 / 载荷 / 回溯，然后照旧交给默认钩子（stderr 输出、abort/退出行为不变）
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !IN_PANIC_HOOK.swap(true, Ordering::SeqCst) {
            let payload = info.payload();
            let what = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "（非字符串 panic 载荷）".to_string()
            };
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "未知位置".to_string());
            let thread = std::thread::current();
            let tname = thread.name().unwrap_or("<unnamed>").to_string();
            let bt = std::backtrace::Backtrace::force_capture();
            emit("PANIC", &format!("线程 {tname} panic @ {loc}: {what}\n{bt}"));
            IN_PANIC_HOOK.store(false, Ordering::SeqCst);
        }
        default_hook(info);
    }));
}

fn exception_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "访问冲突 ACCESS_VIOLATION",
        0xC000_0006 => "页错误 IN_PAGE_ERROR",
        0xC000_0008 => "无效句柄 INVALID_HANDLE",
        0xC000_001D => "非法指令 ILLEGAL_INSTRUCTION",
        0xC000_0025 => "浮点除零 FLT_DIVIDE_BY_ZERO",
        0xC000_008C => "浮点栈下溢 FLT_STACK_CHECK",
        0xC000_0094 => "整数除零 INT_DIVIDE_BY_ZERO",
        0xC000_0095 => "整数溢出 INT_OVERFLOW",
        0xC000_0096 => "特权指令 PRIVILEGED_INSTRUCTION",
        0xC000_00FD => "栈溢出 STACK_OVERFLOW",
        0xC000_0374 => "堆损坏 HEAP_CORRUPTION",
        0xC000_0409 => "栈缓冲区溢出 / 快速失败 STACK_BUFFER_OVERRUN",
        0xC000_041D => "回调期间未处理异常",
        0x8000_0003 => "断点 BREAKPOINT",
        0x8000_0004 => "单步执行 SINGLE_STEP",
        0xE06D_7363 => "C++ 异常 (MSVC EH)",
        _ => "未知异常码",
    }
}

/// 把出错地址解析成 `模块路径+偏移`
unsafe fn module_of(addr: usize) -> String {
    unsafe {
        let mut hmod = HMODULE(std::ptr::null_mut());
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, PCWSTR(addr as *const u16), &mut hmod).is_ok() {
            let mut buf = [0u16; 512];
            let n = GetModuleFileNameW(Some(hmod), &mut buf) as usize;
            let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
            let off = addr.wrapping_sub(hmod.0 as usize);
            format!("{path}+{off:#x}")
        } else {
            "未知模块（地址不在任何已加载模块中）".to_string()
        }
    }
}

/// 未处理的 Win32 SEH 异常（native 崩溃）：只记录现场，随后返回 CONTINUE_SEARCH 让系统照常收尾
unsafe extern "system" fn crash_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    unsafe {
        if info.is_null() || IN_CRASH_FILTER.swap(true, Ordering::SeqCst) {
            return 0;
        }
        let ptrs = &*info;
        if !ptrs.ExceptionRecord.is_null() {
            let rec = &*ptrs.ExceptionRecord;
            let code = rec.ExceptionCode.0 as u32;
            let addr = rec.ExceptionAddress as usize;
            let mut text = format!(
                "未处理的系统异常 {code:#010X}（{}）@ {addr:#x}，所在模块 {}",
                exception_name(code),
                module_of(addr)
            );
            if matches!(code, 0xC000_0005 | 0xC000_0006) && rec.NumberParameters >= 2 {
                let kind = match rec.ExceptionInformation[0] {
                    0 => "读取",
                    1 => "写入",
                    8 => "执行",
                    _ => "访问",
                };
                text.push_str(&format!(
                    "；{}地址 {:#x}",
                    kind, rec.ExceptionInformation[1]
                ));
            }
            emit("CRASH", &text);
        }
        IN_CRASH_FILTER.store(false, Ordering::SeqCst);
        0 // EXCEPTION_CONTINUE_SEARCH
    }
}

fn install_crash_filter() {
    unsafe {
        SetUnhandledExceptionFilter(Some(crash_filter));
    }
}

/// 清掉超过保留期的旧日志（只碰本程序命名规则的 `corral-*.log`）
fn prune_old_logs(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    let keep = Duration::from_secs(LOG_RETENTION_DAYS * 24 * 3600);
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(FILE_PREFIX) || !name.ends_with(FILE_SUFFIX) {
            continue;
        }
        let Ok(meta) = ent.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let Ok(mtime) = meta.modified() else { continue };
        if now.duration_since(mtime).is_ok_and(|age| age > keep) {
            let _ = fs::remove_file(ent.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("corral-log-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn log_file_name_is_padded() {
        let st = SYSTEMTIME {
            wYear: 2026,
            wMonth: 1,
            wDay: 5,
            ..Default::default()
        };
        assert_eq!(file_name(&st), "corral-2026-01-05.log");
        let st = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDay: 16,
            ..Default::default()
        };
        assert_eq!(file_name(&st), "corral-2026-12-16.log");
    }

    #[test]
    fn format_line_puts_header_once_and_indents_continuation() {
        let line = format_line("2026-12-16 17:20:30.001", "PANIC", 4321, "boom\nframe 1\nframe 2");
        assert_eq!(
            line,
            "[2026-12-16 17:20:30.001] [PANIC] [pid 4321] boom\n    frame 1\n    frame 2\n"
        );
    }

    #[test]
    fn append_creates_and_appends() {
        let dir = temp_dir("append");
        let name = "corral-2026-12-16.log";
        assert!(append(&dir, name, "line1\n"));
        assert!(append(&dir, name, "line2\n"));
        let content = fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(content, "line1\nline2\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_hook_writes_panic_entry() {
        let dir = temp_dir("panic");
        // SAFETY: 本测试是唯一读写 CORRAL_LOG_DIR 的用例，且先于其他用例调用 log_dir
        unsafe { std::env::set_var("CORRAL_LOG_DIR", &dir) };
        init();
        let r = std::panic::catch_unwind(|| panic!("日志钩子自检"));
        assert!(r.is_err());
        let files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(files.len(), 1, "应写出当天的日志文件: {files:?}");
        let content = fs::read_to_string(&files[0]).unwrap();
        assert!(content.contains("[PANIC]"), "缺少 PANIC 标记: {content}");
        assert!(content.contains("日志钩子自检"), "缺少 panic 载荷: {content}");
        assert!(content.contains("log.rs"), "缺少 panic 位置: {content}");
        let _ = fs::remove_dir_all(&dir);
    }
}
