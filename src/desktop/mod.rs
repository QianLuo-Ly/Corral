//! 桌面图标层：定位 Explorer 的桌面 ListView（Progman/WorkerW -> SHELLDLL_DefView -> SysListView32），
//! 通过跨进程内存读取图标显示名；图标位置则走 Shell 官方接口（IFolderView / IFolderView2）。
//!
//! 为什么位置不用 LVM_SETITEMPOSITION：Win10 1809 之后 Shell 自己维护图标位置，
//! 直接给 ListView 发消息改位置会被 Shell 内部状态忽略（表现为改了坐标但画面不刷新、
//! 部分图标"消失"，刷新/重启后又被还原或错乱）。官方支持的路径是
//! IFolderView::GetItemPosition / IFolderView::SelectAndPositionItems（Raymond Chen 示例同款）。
//!
//! 注意：部分同类桌面分区软件会向 explorer.exe 注入 DLL，在 explorer 内部接管图标位置，
//! 会把这里写入的坐标在 200ms 内改回去。检测见 main.rs。

use anyhow::{Result, anyhow};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IServiceProvider,
};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IFolderView2, ILFree, IShellBrowser, IShellView2, IShellWindows, SID_STopLevelBrowser,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, SVSI_POSITIONITEM, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetParent, GetWindowThreadProcessId, IsWindow, PostMessageW,
    SendMessageTimeoutW, SMTO_ABORTIFHUNG,
};
use windows::core::{IUnknown, Interface, w};

const LVM_GETITEMCOUNT: u32 = 0x1004;
const LVM_SETITEMPOSITION: u32 = 0x100F;
const LVM_GETITEMPOSITION: u32 = 0x1010;
const LVM_HITTEST: u32 = 0x1012;
const LVM_GETITEMSPACING: u32 = 0x1033;
const LVM_GETITEMTEXTW: u32 = 0x1073;
const LVM_GETSELECTEDCOUNT: u32 = 0x1032;
const LVM_GETNEXTITEM: u32 = 0x100C;
const LVM_GETEDITCONTROL: u32 = 0x103F;
const LVNI_SELECTED: isize = 0x0002;

/// IFolderView2 的浏览视图标志里和图标位置相关的两位：
/// - FWF_AUTOARRANGE（自动排列图标）：开着时 Explorer 会把所有图标强行排列，
///   程序写入的坐标被无视，表现就是「图标拖不进围栏 / 放进去又弹出来」。
/// - FWF_SNAPTOGRID（对齐到网格）：实测即使只开着它，`SelectAndPositionItems` 写入的
///   非网格坐标也会被 Explorer 弹回最近网格（比如写到 977,10 被弹到 1002,2），
///   所以围栏接管期间两位都必须清掉；用户拖出围栏后落到桌面的网格对齐由 Corral
///   自己按 `spacing` 计算（见 app/icons.rs 的 `snap_dropped_to_grid`）。
const FWF_AUTOARRANGE_BIT: u32 = 0x1;
const FWF_SNAPTOGRID_BIT: u32 = 0x4;
const POSITION_FLAG_MASK: u32 = FWF_AUTOARRANGE_BIT | FWF_SNAPTOGRID_BIT;

const LVIF_TEXT: u32 = 0x1;

/// 与 Win64 的 LVITEMW 布局一致（用 LVM_GETITEMTEXTW 读显示名）
#[repr(C)]
struct LvItemW {
    mask: u32,
    i_item: i32,
    i_sub_item: i32,
    state: u32,
    state_mask: u32,
    psz_text: *mut u16,
    cch_text_max: i32,
    i_image: i32,
    l_param: isize,
    i_indent: i32,
    i_group_id: i32,
    c_groups: u32,
    psz_columns: *const u16,
    c_columns: i32,
    pu_columns: *const i32,
    pi_col_fmt: *const i32,
    i_group: i32,
}

/// Win64 的 LVHITTESTINFO：判断某屏幕点是否落在桌面图标上（区分「图标右键」和「桌面空白右键」）
#[repr(C)]
#[derive(Default)]
struct LvHitTestInfo {
    pt: POINT,
    flags: u32,
    i_item: i32,
    i_sub_item: i32,
    i_group: i32,
}

#[derive(Debug, Clone)]
pub struct IconInfo {
    /// ListView 项索引（LVM 消息用）
    pub index: i32,
    pub name: String,
    /// ListView 客户区坐标
    pub x: i32,
    pub y: i32,
    /// 仅对照模式（`--dump-icons`）才读取的 ListView 坐标（LVM_GETITEMPOSITION）。
    /// 常规同步走 Shell 视图接口时不再逐图标多查一次，省一次跨进程 SendMessageTimeout。
    pub lvm: Option<(i32, i32)>,
}

/// 远程进程缓冲区布局：0..256 LVITEMW，512..1032 文本，1024 会冲突——分开定义
const REMOTE_SIZE: usize = 4096;
const OFF_ITEM: usize = 0;
const OFF_TEXT: usize = 512;
const OFF_POINT: usize = 1536;

/// Shell 桌面视图（官方图标定位接口）。每个方法都在主线程（STA）调用。
struct ShellView {
    folder: IFolderView2,
    /// 单条移动接口（KB5032190 之后的替代路径），保留备用
    #[allow(dead_code)]
    view2: IShellView2,
}

impl ShellView {
    unsafe fn open() -> Result<ShellView> {
        unsafe {
            let windows: IShellWindows =
                CoCreateInstance(&ShellWindows, None::<&IUnknown>, CLSCTX_LOCAL_SERVER)?;
            let empty: VARIANT = std::mem::zeroed();
            let mut hwnd = 0i32;
            let disp = windows.FindWindowSW(&empty, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
            let provider: IServiceProvider = disp.cast()?;
            let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser)?;
            let view = browser.QueryActiveShellView()?;
            let folder: IFolderView2 = view.cast()?;
            let view2: IShellView2 = view.cast()?;
            Ok(ShellView { folder, view2 })
        }
    }

    /// 读取第 index 个图标的视图坐标（ListView 客户区坐标）
    unsafe fn position(&self, index: i32) -> Option<(i32, i32)> {
        unsafe {
            let pidl = self.folder.Item(index).ok()?;
            if pidl.is_null() {
                return None;
            }
            let r = self.folder.GetItemPosition(pidl).ok();
            ILFree(Some(pidl as *const ITEMIDLIST));
            r.map(|p| (p.x, p.y))
        }
    }

    /// 批量设置图标位置（视图坐标）。官方接口：一次 SelectAndPositionItems 提交整批，
    /// flags 用 SVSI_POSITIONITEM | SVSI_NOSTATECHANGE（不改变选中态）。
    unsafe fn apply(&self, moves: &[(i32, i32, i32)]) {
        unsafe {
            // pidl 与坐标必须一一对应。之前先过滤 pidl、却不过滤坐标，
            // 某个 Item() 失败时后面的图标会拿到别人的坐标（深海迷航被挪到 318,0 就是这么来的）。
            let placed: Vec<(*mut ITEMIDLIST, POINT)> = moves
                .iter()
                .filter_map(|&(index, x, y)| {
                    let p = self.folder.Item(index).ok()?;
                    if p.is_null() {
                        return None;
                    }
                    Some((p, POINT { x, y }))
                })
                .collect();
            let pidls: Vec<*mut ITEMIDLIST> = placed.iter().map(|(p, _)| *p).collect();
            let pts: Vec<POINT> = placed.iter().map(|(_, pt)| *pt).collect();
            let apidl: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const ITEMIDLIST).collect();
            let flags = SVSI_POSITIONITEM.0 as u32 | 0x8000_0000; // SVSI_NOSTATECHANGE
            let _r = self.folder.SelectAndPositionItems(
                apidl.len() as u32,
                apidl.as_ptr(),
                Some(pts.as_ptr()),
                flags,
            );
            for p in &pidls {
                ILFree(Some(*p as *const ITEMIDLIST));
            }
        }
    }

    /// 关掉桌面的「自动排列图标 / 对齐到网格」并返回 (原始标志, 是否成功)。
    unsafe fn ensure_free_positioning(&self, saved: u32) -> (u32, bool) {
        unsafe {
            let Ok(flags) = self.folder.GetCurrentFolderFlags() else {
                return (saved, false);
            };
            let want = flags & !POSITION_FLAG_MASK;
            if flags == want {
                return (saved, true);
            }
            // 已经有持久化原值就沿用（崩溃重启时当前 flags 可能已经是被我们清掉的状态）
            let orig = if saved & POSITION_FLAG_MASK != 0 { saved } else { flags };
            let r = self.folder.SetCurrentFolderFlags(POSITION_FLAG_MASK, want & POSITION_FLAG_MASK);
            if r.is_ok() { (orig, true) } else { (saved, false) }
        }
    }
}

pub struct Desktop {
    /// 承载桌面的宿主窗口（Progman 或 WorkerW），围栏窗口会挂到它下面
    pub host: HWND,
    /// 图标视图容器（分层窗口，围栏窗口要插到它正下方）
    pub defview: HWND,
    /// 壁纸层（24H2+ raised desktop 下是 host 的子窗口；没有则为 None）
    #[allow(dead_code)]
    pub workerw: Option<HWND>,
    pub lv: HWND,
    proc_handle: HANDLE,
    remote: *mut c_void,
    /// host 客户区原点对应的屏幕坐标
    pub host_origin: (i32, i32),
    /// ListView 客户区原点对应的屏幕坐标
    pub lv_origin: (i32, i32),
    /// 桌面图标格步进 (cx, cy)
    pub spacing: (i32, i32),
    /// Shell 视图接口（拿不到时退回 LVM 消息，功能降级）
    view: Option<ShellView>,
}

/// 跨进程 SendMessage 超时（毫秒）：explorer 正忙 / 未响应时，主线程（钩子、动画定时器）
/// 不能被无超时的 SendMessageW 永久卡住；超时即按调用失败处理，调用方跳过本轮或降级。
const SEND_TIMEOUT_MS: u32 = 250;
/// 轮询探针超时（图标数量预检）：explorer 一忙就立刻放弃本轮——主线程同时挂着低层鼠标钩子，
/// 250ms 的等待足够吃掉一次点击/双击，宁可这拍不同步也不能卡输入。
const PROBE_TIMEOUT_MS: u32 = 60;
/// 只读同步（轮询全量读图标名/位置）的超时：超时同样整轮作废，下一拍再试
const READ_TIMEOUT_MS: u32 = 100;

/// 带超时的跨进程 SendMessage（失败/超时返回 None）
fn send_timeout(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<usize> {
    send_timeout_for(hwnd, msg, wp, lp, SEND_TIMEOUT_MS)
}

fn send_timeout_for(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, ms: u32) -> Option<usize> {
    let mut result = 0usize;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            msg,
            wp,
            lp,
            SMTO_ABORTIFHUNG,
            ms,
            Some(&mut result as *mut usize),
        )
    };
    (ok.0 != 0).then_some(result)
}

unsafe fn client_origin(h: HWND) -> (i32, i32) {
    unsafe {
        let mut p = POINT { x: 0, y: 0 };
        let _ = ClientToScreen(h, &mut p);
        (p.x, p.y)
    }
}

fn find_listview() -> Option<(HWND, HWND)> {
    unsafe {
        if let Ok(pm) = FindWindowW(w!("Progman"), None)
            && let Ok(dv) = FindWindowExW(Some(pm), None, w!("SHELLDLL_DefView"), None)
                && let Ok(lv) = FindWindowExW(Some(dv), None, w!("SysListView32"), None) {
                    return Some((dv, lv));
                }
        // Win10/11 某些情况（壁纸轮播等）DefView 在顶层 WorkerW 下
        let mut prev: Option<HWND> = None;
        while let Ok(ww) = FindWindowExW(None, prev, w!("WorkerW"), None) {
            if let Ok(dv) = FindWindowExW(Some(ww), None, w!("SHELLDLL_DefView"), None)
                && let Ok(lv) = FindWindowExW(Some(dv), None, w!("SysListView32"), None) {
                    return Some((dv, lv));
                }
            prev = Some(ww);
        }
        None
    }
}

impl Desktop {
    /// 完整连接：同时建立主线程 STA 上的 Shell 视图接口（IFolderView2）。
    /// 只用于命令行工具（`--arrange` / `--restore` / `--dump-icons`）等允许阻塞的路径。
    pub fn open() -> Result<Desktop> {
        Self::open_inner(true)
    }

    /// 启动快路径：只接管窗口句柄 / 坐标，不在主线程创建 Shell 视图接口。
    /// 开机登录早期 explorer 的 UI 线程很忙，`CoCreateInstance(ShellWindows)` 可能被卡十几秒；
    /// 运行期的视图接口由后台 desk-io 线程在它自己的 STA 里建立（`IoConn::open`），
    /// 主线程的桌面连接不碰 COM 激活，启动不再被 explorer 拖住。
    pub fn open_lazy() -> Result<Desktop> {
        Self::open_inner(false)
    }

    fn open_inner(want_view: bool) -> Result<Desktop> {
        unsafe {
            let t_all = std::time::Instant::now();
            let (defview, lv) = find_listview().ok_or_else(|| anyhow!("未找到桌面图标视图(SysListView32)"))?;
            let ms_find = t_all.elapsed().as_millis();
            let host = GetParent(defview).unwrap_or_else(|_| {
                FindWindowW(w!("Progman"), None).unwrap_or_default()
            });
            if host.0.is_null() {
                return Err(anyhow!("未找到桌面宿主窗口"));
            }
            // Win11 24H2+（raised desktop）：Progman 带 WS_EX_NOREDIRECTIONBITMAP 不自绘任何 GDI 内容，
            // 必须先发 0x052C(wParam=0xD,lParam=1) 让 shell 升起桌面并创建负责画壁纸的 WorkerW 子窗口，
            // 之后围栏窗口才能作为分层子窗口插在 DefView 之下、WorkerW 之上显示出来。
            let t_lift = std::time::Instant::now();
            let _ = SendMessageTimeoutW(host, 0x052C, WPARAM(0xD), LPARAM(0x1), SMTO_ABORTIFHUNG, 1000, None);
            let ms_lift = t_lift.elapsed().as_millis();
            let workerw = FindWindowExW(Some(host), None, w!("WorkerW"), None).ok();
            let mut pid = 0u32;
            GetWindowThreadProcessId(lv, Some(&mut pid));
            let proc_handle = OpenProcess(
                PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_QUERY_INFORMATION,
                false,
                pid,
            )?;
            let remote = VirtualAllocEx(
                proc_handle,
                None,
                REMOTE_SIZE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if remote.is_null() {
                let _ = CloseHandle(proc_handle);
                return Err(anyhow!("VirtualAllocEx 失败"));
            }

            let host_origin = client_origin(host);
            let lv_origin = client_origin(lv);
            let ms_misc = t_all.elapsed().as_millis();

            let t_sp = std::time::Instant::now();
            let sp = send_timeout(lv, LVM_GETITEMSPACING, WPARAM(0), LPARAM(0)).unwrap_or(0) as u32;
            let ms_sp = t_sp.elapsed().as_millis();
            let mut spacing = ((sp & 0xFFFF) as i32, ((sp >> 16) & 0xFFFF) as i32);
            if spacing.0 < 40 || spacing.1 < 40 || spacing.0 > 400 || spacing.1 > 400 {
                spacing = (75, 103);
            }
            let ms_total = t_all.elapsed().as_millis();
            // 启动时这个函数在主线程上，开机 explorer 正忙时 0x052C 的跨进程消息与
            // LVM_GETITEMSPACING 都可能各卡几百毫秒；>40ms 拆出来打一行方便定位
            if ms_total >= 40 {
                log_info!(
                    "桌面连接细分：查找 {}ms / 抬升桌面(0x052C) {}ms / 间距(LVM_GETITEMSPACING) {}ms / 其余 {}ms（共 {}ms）",
                    ms_find, ms_lift, ms_sp, ms_misc.saturating_sub(ms_find + ms_lift), ms_total
                );
            }

            // 开机刚登录 / explorer 正忙 OLE 拖放时 Shell 视图接口会短暂不可用。
            // 启动快路径（want_view=false）根本不在这里碰 COM，交给后台 desk-io 线程；
            // 只有命令行同步路径才在这里拿接口，拿不到先退回 LVM 位置。
            let mut view = None;
            let mut last_err: Option<String> = None;
            if want_view {
                for attempt in 0..2 {
                    match ShellView::open() {
                        Ok(v) => {
                            view = Some(v);
                            last_err = None;
                            break;
                        }
                        Err(e) => {
                            let msg = format!("{e:#}");
                            // windows crate 对「返回失败但 GetLastError 为 0」的接口会给出 0x00000000，
                            // 这种文案对用户毫无意义，换成可读的说明
                            last_err = Some(if msg.contains("0x00000000") {
                                "explorer 桌面视图尚未就绪".to_string()
                            } else {
                                msg
                            });
                            if attempt == 0 {
                                std::thread::sleep(std::time::Duration::from_millis(200));
                            }
                        }
                    }
                }
                if view.is_none() {
                    let e = last_err.unwrap_or_default();
                    log_warn!("Shell 视图接口暂不可用（{e}），先退回 LVM 位置并在后台自动补齐");
                }
            }

            Ok(Desktop {
                host,
                defview,
                workerw,
                lv,
                proc_handle,
                remote,
                host_origin,
                lv_origin,
                spacing,
                view,
            })
        }
    }

    /// Shell 视图接口（IFolderView2 / IShellView2）是否已拿到；没有时退回 LVM 消息（功能降级）
    pub fn has_view(&self) -> bool {
        self.view.is_some()
    }

    /// Explorer 重启 / 刚登录时 Shell 视图接口可能晚于桌面窗口就绪：补拿一次接口。
    /// 返回 true 表示刚补齐（调用方需要重新应用「关闭自动排列 / 对齐网格」等标志）。
    pub fn ensure_view(&mut self) -> bool {
        if self.view.is_some() {
            return true;
        }
        match unsafe { ShellView::open() } {
            Ok(v) => {
                self.view = Some(v);
                log_info!("Shell 视图接口已就绪（延迟补齐）");
                true
            }
            Err(_) => false,
        }
    }

    /// 关掉桌面的「自动排列图标 / 对齐到网格」，让图标可以停在任意围栏格子里。
    ///
    /// `saved` 是之前持久化的原始标志（0 = 尚未记录）。返回最新的原始标志（可能为 0）：
    /// 调用方在返回值与传入值不同时写回配置并落盘，这样即便 Corral 之后被强杀/崩溃，
    /// 下次启动仍知道桌面原本的「自动排列 / 对齐网格」状态并在退出时还原。
    /// 返回 `(orig, ok)`：ok=false 表示视图不可用或设置标志失败。
    pub fn ensure_free_positioning(&self, saved: u32) -> (u32, bool) {
        let Some(view) = self.view.as_ref() else {
            return (saved, false);
        };
        unsafe { view.ensure_free_positioning(saved) }
    }

    /// 把桌面原有的自动排列 / 对齐网格标志还回去。成功返回 true（调用方可清掉持久化的原值）。
    pub fn restore_folder_flags(&self, saved: u32) -> bool {
        let Some(view) = self.view.as_ref() else { return false };
        let orig = saved & POSITION_FLAG_MASK;
        if orig == 0 {
            return true;
        }
        unsafe { view.folder.SetCurrentFolderFlags(POSITION_FLAG_MASK, orig).is_ok() }
    }

    /// 退出时把桌面图标按名称重新整齐排列（从左列起纵向排满，再换下一列）：
    /// 直接由 Corral 算好网格坐标后用官方接口 `SelectAndPositionItems` 写入，
    /// **不切换**桌面的「自动排列图标 / 对齐到网格」标志——改标志会让 Explorer 按它自己的
    /// 内部排序重排全部图标（还会连带重置刷新状态），属于干涉原生桌面状态。
    /// 用户原本就开着「自动排列」时（此时标志已是开着的），Explorer 自己会排好，这里直接返回成功。
    pub fn arrange_icons(&self) -> bool {
        let Some(view) = self.view.as_ref() else { return false };
        unsafe {
            let Ok(flags) = view.folder.GetCurrentFolderFlags() else { return false };
            if flags & FWF_AUTOARRANGE_BIT != 0 {
                return true;
            }
        }
        let Some(icons) = self.read_icons() else { return false };
        if icons.is_empty() {
            return true;
        }
        let (cw, ch) = (self.spacing.0.max(1), self.spacing.1.max(1));
        let (lvx, lvy) = self.lv_origin;
        // 排序：系统图标最前，其余与 Explorer「按名称」一致（StrCmpLogicalW 自然序/区域排序）
        let mut ordered: Vec<&IconInfo> = icons.iter().collect();
        ordered.sort_by(|a, b| crate::app::free_icon_cmp(&a.name, &b.name));

        // 原生桌面网格原点（ListView 客户端坐标）：
        // 横向按格子中心 - 图标中心偏移（100% DPI 下 76/2 - 24 = 14）；
        // 纵向取现有图标 y 对步进取余的众数（100% DPI 下是 2），取不到用 2。
        let vw = crate::app::appearance::icon_visual_w(cw);
        let ax = cw / 2 - crate::app::appearance::icon_center_offset(vw);
        let mut y_modes: std::collections::HashMap<i32, usize> = std::collections::HashMap::new();
        for ic in &icons {
            *y_modes.entry(ic.y.rem_euclid(ch)).or_insert(0) += 1;
        }
        let ay = y_modes
            .into_iter()
            .max_by_key(|&(r, c)| (c, std::cmp::Reverse(r)))
            .map(|(r, _)| r)
            .unwrap_or(2);

        // 虚拟屏与显示器工作区（屏幕坐标）：逐格判断是否落在某块显示器工作区内，
        // 跳过任务栏与多显示器之间的缝隙
        let env = crate::platform::capture_screen_env();
        let (vx, vy, vw_s, vh_s) = if env.monitors.is_empty() {
            (0, 0, env.screen.0, env.screen.1)
        } else {
            crate::monitors::virtual_screen_of(&env.monitors)
        };
        let ax_s = vx + ax;
        let ay_s = vy + ay;
        let cols = ((vw_s - ax).max(1) + cw - 1) / cw;
        let mut slots: Vec<(i32, i32)> = Vec::with_capacity(ordered.len());
        for col in 0..cols {
            let x = ax_s + col * cw;
            let mut y = ay_s;
            while y + ch <= vy + vh_s {
                let (wl, wt, wr, wb) = crate::monitors::work_for_rect(
                    &env.monitors,
                    (x, y, x + cw, y + ch),
                    env.work_area,
                );
                if x >= wl && y >= wt && x + cw <= wr && y + ch <= wb {
                    slots.push((x, y));
                    if slots.len() >= ordered.len() {
                        break;
                    }
                }
                y += ch;
            }
            if slots.len() >= ordered.len() {
                break;
            }
        }
        let mut moves: Vec<(i32, i32, i32)> = Vec::new();
        for (ic, &(sx, sy)) in ordered.iter().zip(slots.iter()) {
            let (cx, cy) = (sx - lvx, sy - lvy);
            if (ic.x - cx).abs() > 2 || (ic.y - cy).abs() > 2 {
                moves.push((ic.index, sx, sy));
            }
        }
        self.apply_moves(&moves);
        true
    }

    /// 当前桌面中被选中的图标名（用于多选拖动整组处理）。
    /// 拖动多选图标 / 某个已选图标时，Explorer 拖动的是整组选中项，归属要一起处理。
    pub fn selected_icon_names(&self) -> Vec<String> {
        let Some(count) = send_timeout(self.lv, LVM_GETSELECTEDCOUNT, WPARAM(0), LPARAM(0)) else {
            return Vec::new();
        };
        if count == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut idx = match send_timeout(
            self.lv,
            LVM_GETNEXTITEM,
            WPARAM(usize::MAX),
            LPARAM(LVNI_SELECTED),
        ) {
            Some(v) => v as i32,
            None => return out,
        };
        while idx >= 0 && out.len() < 64 {
            if let Some(name) = self.item_text(idx)
                && !out.contains(&name) {
                    out.push(name);
                }
            let next = match send_timeout(
                self.lv,
                LVM_GETNEXTITEM,
                WPARAM(idx as usize),
                LPARAM(LVNI_SELECTED),
            ) {
                Some(v) => v as i32,
                None => break,
            };
            if next == idx {
                break;
            }
            idx = next;
        }
        out
    }

    /// 当前桌面图标数量（单次轻量跨进程查询）：1500ms 轮询先用它判断要不要全量同步。
    /// 用短超时探针：Explorer 忙时快速放弃这一拍，绝不把挂鼠标钩子的主线程卡住。
    pub fn icon_count(&self) -> Option<usize> {
        send_timeout_for(self.lv, LVM_GETITEMCOUNT, WPARAM(0), LPARAM(0), PROBE_TIMEOUT_MS)
    }

    /// 全量读取桌面图标（名称 + 位置）。跨进程查询超时 / 失败返回 None（调用方跳过本轮，
    /// 绝不能把读失败当成「桌面没有图标」去清空围栏归属）。
    ///
    /// 位置优先走 Shell 视图接口；拿得到时不再为每个图标额外发一次
    /// `LVM_GETITEMPOSITION` + `ReadProcessMemory`（几十个图标就是几十次多余的跨进程调用）。
    pub fn read_icons(&self) -> Option<Vec<IconInfo>> {
        self.read_icons_impl(false)
    }

    /// 同 `read_icons`，同时读出 ListView 位置供 `--dump-icons` 与 Shell 视图位置对照。
    pub fn read_icons_with_lvm(&self) -> Option<Vec<IconInfo>> {
        self.read_icons_impl(true)
    }

    fn read_icons_impl(&self, with_lvm: bool) -> Option<Vec<IconInfo>> {
        unsafe {
            let count = send_timeout_for(
                self.lv,
                LVM_GETITEMCOUNT,
                WPARAM(0),
                LPARAM(0),
                READ_TIMEOUT_MS,
            )? as i32;
            let item_ptr = (self.remote as *mut u8).add(OFF_ITEM);
            let text_ptr = (self.remote as *mut u8).add(OFF_TEXT);
            let mut out = Vec::with_capacity(count.max(0) as usize);

            for i in 0..count {
                let item = LvItemW {
                    mask: LVIF_TEXT,
                    i_item: i,
                    i_sub_item: 0,
                    state: 0,
                    state_mask: 0,
                    psz_text: text_ptr as *mut u16,
                    cch_text_max: 260,
                    i_image: 0,
                    l_param: 0,
                    i_indent: 0,
                    i_group_id: 0,
                    c_groups: 0,
                    psz_columns: std::ptr::null(),
                    c_columns: 0,
                    pu_columns: std::ptr::null(),
                    pi_col_fmt: std::ptr::null(),
                    i_group: 0,
                };
                if WriteProcessMemory(
                    self.proc_handle,
                    item_ptr as *const c_void,
                    &item as *const LvItemW as *const c_void,
                    size_of::<LvItemW>(),
                    None,
                )
                .is_err()
                {
                    // 单项读写失败说明这拍数据残缺，整轮作废（返回 None 让调用方跳过同步），
                    // 不能拿残缺列表继续比对归属
                    return None;
                }
                send_timeout_for(
                    self.lv,
                    LVM_GETITEMTEXTW,
                    WPARAM(i as usize),
                    LPARAM(item_ptr as isize),
                    READ_TIMEOUT_MS,
                )?;
                let mut buf = [0u16; 260];
                if ReadProcessMemory(
                    self.proc_handle,
                    text_ptr as *const c_void,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() * 2,
                    None,
                )
                .is_err()
                {
                    return None;
                }
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                let name = String::from_utf16_lossy(&buf[..len]);
                if name.is_empty() {
                    return None;
                }

                // 位置优先从 Shell 视图读（与写位置用同一套坐标）；读不到再用 ListView 的
                // 只有在需要对照（--dump-icons）或没有 Shell 视图时才查 LVM 坐标
                let lvm = if with_lvm || self.view.is_none() {
                    Some(self.lvm_position(i)?)
                } else {
                    None
                };
                let (px, py) = match self.view.as_ref().and_then(|v| v.position(i)) {
                    Some(p) => p,
                    None => match lvm {
                        Some(p) => p,
                        None => self.lvm_position(i)?,
                    },
                };
                out.push(IconInfo {
                    index: i,
                    name,
                    x: px,
                    y: py,
                    lvm,
                });
            }
            Some(out)
        }
    }

    /// ListView 客户区坐标（LVM_GETITEMPOSITION），跨进程未找到/失败返回 None
    unsafe fn lvm_position(&self, index: i32) -> Option<(i32, i32)> {
        unsafe {
            let pt_ptr = (self.remote as *mut u8).add(OFF_POINT);
            let ok = send_timeout(
                self.lv,
                LVM_GETITEMPOSITION,
                WPARAM(index as usize),
                LPARAM(pt_ptr as isize),
            )?;
            if ok == 0 {
                return None;
            }
            let mut pt = POINT::default();
            ReadProcessMemory(
                self.proc_handle,
                pt_ptr as *const c_void,
                &mut pt as *mut POINT as *mut c_void,
                size_of::<POINT>(),
                None,
            )
            .ok()?;
            Some((pt.x, pt.y))
        }
    }

    /// LVM_HITTEST 拿到屏幕点下的 ListView 项索引
    fn hit_index(&self, sx: i32, sy: i32) -> Option<i32> {
        unsafe {
            let info = LvHitTestInfo {
                pt: POINT {
                    x: sx - self.lv_origin.0,
                    y: sy - self.lv_origin.1,
                },
                ..Default::default()
            };
            let ptr = (self.remote as *mut u8).add(OFF_POINT);
            if WriteProcessMemory(
                self.proc_handle,
                ptr as *const c_void,
                &info as *const LvHitTestInfo as *const c_void,
                size_of::<LvHitTestInfo>(),
                None,
            )
            .is_err()
            {
                return None;
            }
            let r = send_timeout(self.lv, LVM_HITTEST, WPARAM(0), LPARAM(ptr as isize))? as i32;
            (r >= 0).then_some(r)
        }
    }

    /// 只读单个图标的屏幕坐标（不读名字 / 文字，用于落位复核；失败返回 None）
    pub fn icon_position(&self, index: i32) -> Option<(i32, i32)> {
        if let Some(v) = self.view.as_ref()
            && let Some((x, y)) = unsafe { v.position(index) } {
                return Some((x + self.lv_origin.0, y + self.lv_origin.1));
            }
        let (x, y) = unsafe { self.lvm_position(index)? };
        Some((x + self.lv_origin.0, y + self.lv_origin.1))
    }

    /// 读单个 ListView 项的显示名（只跨进程读写一次）
    fn item_text(&self, index: i32) -> Option<String> {
        unsafe {
            let item_ptr = (self.remote as *mut u8).add(OFF_ITEM);
            let text_ptr = (self.remote as *mut u8).add(OFF_TEXT);
            let item = LvItemW {
                mask: LVIF_TEXT,
                i_item: index,
                i_sub_item: 0,
                state: 0,
                state_mask: 0,
                psz_text: text_ptr as *mut u16,
                cch_text_max: 260,
                i_image: 0,
                l_param: 0,
                i_indent: 0,
                i_group_id: 0,
                c_groups: 0,
                psz_columns: std::ptr::null(),
                c_columns: 0,
                pu_columns: std::ptr::null(),
                pi_col_fmt: std::ptr::null(),
                i_group: 0,
            };
            if WriteProcessMemory(
                self.proc_handle,
                item_ptr as *const c_void,
                &item as *const LvItemW as *const c_void,
                size_of::<LvItemW>(),
                None,
            )
            .is_err()
            {
                return None;
            }
            send_timeout(
                self.lv,
                LVM_GETITEMTEXTW,
                WPARAM(index as usize),
                LPARAM(item_ptr as isize),
            )?;
            let mut buf = [0u16; 260];
            if ReadProcessMemory(
                self.proc_handle,
                text_ptr as *const c_void,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() * 2,
                None,
            )
            .is_err()
            {
                return None;
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let name = String::from_utf16_lossy(&buf[..len]);
            (!name.is_empty()).then_some(name)
        }
    }

    /// 按下时就锁定被拖的是哪颗桌面图标。
    /// 松手归属按这个名字处理，不再靠「松手点反推图标坐标」——Explorer 常在松手后
    /// 才把图标写到最终位置，反推会漏判，表现为「放进去又不见了」。
    pub fn icon_name_at(&self, sx: i32, sy: i32) -> Option<String> {
        let idx = self.hit_index(sx, sy)?;
        self.item_text(idx)
    }

    /// 把一批图标移到屏幕坐标（ListView 项索引, 屏幕 x, 屏幕 y）。
    /// 走 Shell 官方接口 IFolderView2::SelectAndPositionItems；拿不到 Shell 视图时才退回 LVM 消息。
    pub fn apply_moves(&self, moves: &[(i32, i32, i32)]) {
        if moves.is_empty() {
            return;
        }
        if let Some(v) = self.view.as_ref() {
            let local: Vec<(i32, i32, i32)> = moves
                .iter()
                .map(|&(idx, sx, sy)| (idx, sx - self.lv_origin.0, sy - self.lv_origin.1))
                .collect();
            unsafe { v.apply(&local) };
            return;
        }
        for &(index, sx, sy) in moves {
            self.set_lvm_pos(index, sx, sy);
        }
    }

    fn set_lvm_pos(&self, index: i32, sx: i32, sy: i32) {
        let lx = sx - self.lv_origin.0;
        let ly = sy - self.lv_origin.1;
        let lparam = ((ly as u16 as isize) << 16) | (lx as u16 as isize);
        let _ = send_timeout(
            self.lv,
            LVM_SETITEMPOSITION,
            WPARAM(index as usize),
            LPARAM(lparam),
        );
    }

    /// 卷帘只裁剪桌面 ListView 的绘制区域，
    /// **图标位置完全不动**。被挖掉的区域不再绘制图标、鼠标也穿透到下面的围栏面板，
    /// 于是图标的出现/消失与面板动画每一帧严格同步，不受 Explorer 图标移动补间影响。
    ///
    /// `hidden` 为屏幕坐标下需要挖掉的矩形 (x, y, w, h)；region 用窗口客户区坐标，
    /// 因此内部统一减去 `lv_origin`。传空数组 = 清除 region，图标全部恢复可见/可交互。
    ///
    /// 写入走后台 region 线程（[`region`]）：跨进程 `SetWindowRgn` 在 explorer 开机 /
    /// 重启忙时会阻塞调用线程数秒，主线程（低层钩子 + 动画）绝不能被它拖住。
    pub fn set_icon_clip(&self, hidden: &[(i32, i32, i32, i32)]) {
        region::apply_async(self.lv.0 as isize, self.lv_origin, hidden);
    }

    /// 清除 region（异步，后台排队）：退出、启动清理崩溃残留、全展开时调用
    pub fn clear_icon_clip(&self) {
        region::clear_async(self.lv.0 as isize);
    }

    /// 退出路径专用：作废排队中的裁剪任务并同步清掉 region，
    /// 保证进程退出后桌面图标不被残留 region 永久挖掉。
    pub fn cancel_icon_clip(&self) {
        region::cancel_and_clear(self.lv.0 as isize);
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFreeEx(self.proc_handle, self.remote, 0, MEM_RELEASE);
            let _ = CloseHandle(self.proc_handle);
        }
    }
}

mod io;
pub(crate) use io::*;
mod region;

/// 当前是否已有 explorer.exe 进程在跑（不看它是否已建出窗口 / 桌面视图）。
/// 开机时 Corral 可能比 explorer 早一两秒被拉起：桌面视图还没建不代表桌面不会来，
/// 启动等待用它判断该继续等桌面挂载，还是该退回独立窗口兜底。
pub fn explorer_process_running() -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&e.szExeFile[..len]);
                if name.eq_ignore_ascii_case("explorer.exe") {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}
