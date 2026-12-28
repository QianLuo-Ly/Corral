//! corral-dock —— 由 Corral 注入 explorer.exe 的桌面图标绘制钩子。
//!
//! 做法（`DrawHooks` 挂在桌面 `SysListView32` 的绘制上，按 `rcIconClipped` / `rcIconArea`
//! 逐项裁剪图标）：
//!
//! - 桌面图标始终是 Explorer 的真实列表项，位置由 Corral 通过 `IFolderView2` 摆放；
//! - Corral 每推进一帧面板动画，就把「当前应该隐藏的屏幕矩形」写进共享内存并通知本 DLL；
//! - 本 DLL 在图标的同一次绘制里（`NM_CUSTOMDRAW`）把每个图标的绘制区与隐藏区求交裁剪，
//!   露出来的部分照常画、被面板盖住的部分不画 —— 图标与面板逐帧同步，不需要搬动图标，
//!   也不依赖跨进程 `SetWindowRgn` 那两三百毫秒的重绘延迟。
//!
//! 同步协议（共享内存 `SharedState`，seqlock：version 奇数 = Corral 正在写，偶数 = 稳定）：
//! - Corral 每次改动（hidden / pins / 待重绘脏区）都 `version += 2`；
//! - `PostMessage(msg, 0)`：请 DLL 按最新的脏区重绘；DLL 画完把「实际画完的版本」回执给托盘窗口；
//! - `PostMessage(msg, 1)`：心跳（只刷新时间戳，Corral 崩溃后 DLL 超时自动忽略裁剪 / 钉子）；
//! - `PostMessage(msg, 2)`：状态已更新，稍后会有带脏区的重绘请求（这里只刷新时间戳）。
//!
//! 进程内只做三件事：
//! 1. 一个消息窗口（接收 Corral 的通知，触发列表视图重绘并回执）；
//! 2. 子类化 `SHELLDLL_DefView`，拦截列表视图的 `NM_CUSTOMDRAW`；
//! 3. 子类化 `SysListView32`，隐藏区域的点击 / 命中穿透给下层窗口。
//!
//! DLL 一旦注入永不卸载（卸载时 explorer 的窗口过程还指向本 DLL 的代码，会直接崩溃）。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BitBlt, ClientToScreen, CombineRgn, CreateCompatibleDC,
    CreateDIBSection, CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetClipBox, GetDC, GetViewportOrgEx, HDC, InvalidateRgn, HGDIOBJ, HRGN, RGN_DIFF, RGN_OR, RDW_ALLCHILDREN, RDW_ERASE,
    RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, ReleaseDC, RestoreDC,
    SRCCOPY, SaveDC, ScreenToClient, SelectClipRgn, SelectObject, SetRectRgn, SetViewportOrgEx, StretchDIBits, UpdateWindow,
};

// 共享协议（共享内存布局 / 命名约定 / 容量常量）统一定义在独立 crate，主程序与 DLL 共用同一份 ABI 定义
pub use corral_dock_protocol::*;
/// 32bpp 顶向下（biHeight 为负）DIB 描述
fn bmi_32bpp(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// 预乘 alpha 的分层窗口混合参数（`AC_SRC_OVER` + `AC_SRC_ALPHA`）
fn blend_premul_alpha() -> windows::Win32::Graphics::Gdi::BLENDFUNCTION {
    windows::Win32::Graphics::Gdi::BLENDFUNCTION {
        BlendOp: windows::Win32::Graphics::Gdi::AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: windows::Win32::Graphics::Gdi::AC_SRC_ALPHA as u8,
    }
}


use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DefWindowProcW, FindWindowExW, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterWindowMessageW, SendMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HWND_MESSAGE, MSG, PM_REMOVE,
    WH_GETMESSAGE, WM_NULL,
};

use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_POSTPAINT, CDDS_PREPAINT, CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT,
    CDRF_SKIPDEFAULT, NMLVCUSTOMDRAW, NM_CUSTOMDRAW,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindow, IsWindowVisible, KillTimer, SetTimer, ShowWindow,
    SW_HIDE, WM_NCHITTEST, WM_NOTIFY, WM_TIMER,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{GetCurrentProcessId, Sleep};

use windows::Win32::System::Memory::{OpenFileMappingW, FILE_MAP_ALL_ACCESS};

use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetMessageW, RegisterClassExW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WNDCLASSEXW,
};

use windows::Win32::System::Threading::{CreateThread, THREAD_CREATION_FLAGS};

mod arrows;
mod ghost;
mod hook;
mod paint;
mod redraw;
mod state;
mod unload;

pub(crate) use arrows::*;
pub(crate) use ghost::*;
pub(crate) use hook::*;
pub(crate) use paint::*;
pub(crate) use redraw::*;
pub(crate) use state::*;
pub(crate) use unload::*;

/// 常驻线程：建消息窗口、子类化 shell UI 线程上的 DefView，然后跑消息循环
unsafe extern "system" fn dock_thread(_p: *mut c_void) -> u32 {
    unsafe {
        open_shared();
        MSG_ID.store(RegisterWindowMessageW(PCWSTR(names().msg.as_ptr())), Ordering::Release);
        ACK_MSG_ID.store(RegisterWindowMessageW(PCWSTR(names().ack.as_ptr())), Ordering::Release);
        let hinst = HINSTANCE(HINST.load(Ordering::Acquire) as *mut c_void);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(msg_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(names().wnd.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        {
            let nm = names();
            let base = &nm.wnd;
            let stem = String::from_utf16_lossy(&base[..base.len().saturating_sub(1)]);
            let ghost_name = wide(&format!("{stem}-Ghost"));
            let wc2 = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(ghost_wnd_proc),
                hInstance: hinst,
                lpszClassName: PCWSTR(ghost_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc2);
            let _ = GHOST_CLASS.set(ghost_name);
        }
        let dock = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(names().wnd.as_ptr()),
            w!("CorralDock"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst),
            None,
        );
        if let Ok(h) = dock {
            DOCK_WND.store(h.0 as isize, Ordering::Release);
        }
        hide_foreign_ghosts();
        install_on_ui_thread();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // 卸载请求（PostQuitMessage）之后退出消息循环：清理并把自己从 explorer 里卸载
        unload_from_explorer()
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    // 不能在 loader lock 里建窗口 / 子类化：只记下模块句柄并起一个线程，剩下的都在线程里做
    // DLL_PROCESS_ATTACH == 1
    if reason == 1 {
        HINST.store(hinst.0 as isize, Ordering::Release);
        unsafe {
            if let Ok(h) = CreateThread(None, 0, Some(dock_thread), None, THREAD_CREATION_FLAGS(0), None) {
                let _ = CloseHandle(h);
            }
        }
    }
    BOOL(1)
}
