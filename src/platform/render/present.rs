//! 挂载态围栏窗口的像素提交（D3D11 交换链）。
//!
//! Windows 11 24H2+「抬升桌面」下，顶层 `Progman` 以 `WS_EX_NOREDIRECTIONBITMAP` 创建，
//! 没有 DWM 重定向表面：挂在它下面的子窗口无论怎么 GDI 自绘都不会被合成到屏幕上。
//! 官方给壁纸/桌面浮层的做法是：自建 `WS_EX_LAYERED` 子窗口、Z 序排在 `SHELLDLL_DefView`
//! 之下（壁纸之上）、`SetLayeredWindowAttributes(alpha=255)`，再用 DXGI 交换链呈现内容
//! （`DwmRegisterThumbnail`/纯 GDI 都看不到未走合成路径的像素）。
//!
//! 这里在 UI 线程上懒建一个进程内共享的 D3D11 设备，为每个围栏窗口建一条
//! `B8G8R8A8_UNORM`、`FLIP_SEQUENTIAL` 交换链；`refresh` 合成好的 CPU 帧（BGRA）经
//! `UpdateSubresource` 拷进后台缓冲后 `Present`。窗口尺寸（卷帘动画的可见高度、缩放）
//! 变化时同步 `ResizeBuffers`。

use super::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::HMODULE;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

struct WindowSwap {
    swap: IDXGISwapChain1,
    w: i32,
    h: i32,
}

#[derive(Default)]
struct Presenters {
    dev: Option<(ID3D11Device, ID3D11DeviceContext)>,
    wins: HashMap<isize, WindowSwap>,
}

// 注意：这里必须用进程级静态存储，不能用 `thread_local!`。D3D11 设备 / 上下文若在线程 TLS
// 析构里释放，主线程退出时会陷入死循环（进程杀不掉、一直占一个核），实测最小探针可复现；
// 放在静态里不跑析构，进程退出由系统统一回收，窗口销毁 / 重启桌面时用 forget_* 主动释放交换链。
fn presenters() -> &'static Mutex<Presenters> {
    static PRESENTERS: OnceLock<Mutex<Presenters>> = OnceLock::new();
    PRESENTERS.get_or_init(|| Mutex::new(Presenters::default()))
}

fn ensure_device(p: &mut Presenters) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    if let Some((d, c)) = &p.dev {
        return Ok((d.clone(), c.clone()));
    }
    let t0 = std::time::Instant::now();
    let mut device: Option<ID3D11Device> = None;
    let mut ctx: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE(std::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
    }
    .map_err(|e| format!("D3D11CreateDevice 失败: {e}"))?;
    let device = device.ok_or_else(|| "D3D11CreateDevice 未返回设备".to_string())?;
    let ctx = ctx.ok_or_else(|| "D3D11CreateDevice 未返回上下文".to_string())?;
    log_info!("D3D11 设备创建耗时 {}ms", t0.elapsed().as_millis());
    p.dev = Some((device.clone(), ctx.clone()));
    Ok((device, ctx))
}

/// 后台线程预热进程内共享的 D3D11 设备：开机冷启动时 `D3D11CreateDevice` 实测 100~280ms，
/// 提前在后台建好（设备/上下文可跨线程使用，之后仍只在主线程 Present），
/// 与配置读取 / 桌面连接等待重叠，不让第一帧围栏窗口干等设备创建。
pub(crate) fn warm_device() {
    if let Ok(mut p) = presenters().lock() {
        let _ = ensure_device(&mut p);
    }
}

/// 设备丢失类错误码（驱动更新 / TDR / 设备移除 / 驱动内部错误）：共享设备与它创建的
/// 全部交换链一起作废，下一帧重新创建即可恢复呈现，而不是永久失败。
fn is_device_lost(code: windows::core::HRESULT) -> bool {
    matches!(
        code.0 as u32,
        0x887A_0005 | 0x887A_0006 | 0x887A_0007 | 0x887A_0020 | 0x8876_0868
    )
}

/// 把一张 w×h 的 BGRA（0xFFRRGGBB 或 0xAARRGGBB 都按不透明像素）整帧提交到围栏窗口的交换链。
/// 窗口隐藏/首次创建失败只返回错误，不 panic；调用方记日志即可。
pub(crate) fn present_frame(hwnd: HWND, w: i32, h: i32, pixels: &[u32]) -> Result<(), String> {
    if w <= 0 || h <= 0 || pixels.len() < (w as usize) * (h as usize) {
        return Ok(());
    }
    let mut p = presenters().lock().map_err(|_| "presenters 锁已中毒".to_string())?;
    match present_locked(&mut p, hwnd, w, h, pixels) {
        Ok(()) => Ok(()),
        Err((msg, lost)) => {
            if lost {
                p.wins.clear();
                p.dev = None;
                crate::log_warn!("D3D11 设备丢失，已重置呈现器：{msg}");
            }
            Err(msg)
        }
    }
}

/// 实际呈现流程；错误携带「是否设备丢失」，由调用方决定是否重置共享设备。
fn present_locked(
    p: &mut Presenters,
    hwnd: HWND,
    w: i32,
    h: i32,
    pixels: &[u32],
) -> std::result::Result<(), (String, bool)> {
    let (device, ctx) = ensure_device(p).map_err(|e| (e, false))?;
    let key = hwnd.0 as isize;
    let cur = p.wins.get(&key).map(|s| (s.w, s.h));
    match cur {
        None => {
            let dxgi_dev: IDXGIDevice =
                device.cast().map_err(|e| (format!("IDXGIDevice: {e}"), is_device_lost(e.code())))?;
            let adapter = unsafe { dxgi_dev.GetAdapter() }
                .map_err(|e| (format!("GetAdapter: {e}"), is_device_lost(e.code())))?;
            let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }
                .map_err(|e| (format!("IDXGIFactory2: {e}"), is_device_lost(e.code())))?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w as u32,
                Height: h as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let t0 = std::time::Instant::now();
            let swap = unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None) }
                .map_err(|e| (format!("CreateSwapChainForHwnd: {e}"), is_device_lost(e.code())))?;
            log_info!("交换链创建耗时 {}ms（{}x{}）", t0.elapsed().as_millis(), w, h);
            p.wins.insert(key, WindowSwap { swap, w, h });
        }
        Some((cw, ch)) if cw != w || ch != h => {
            // 卷帘展开/收起、缩放：可见高度每帧变化，交换链缓冲也要同步尺寸
            let res = match p.wins.get(&key) {
                Some(s) => unsafe {
                    s.swap.ResizeBuffers(2, w as u32, h as u32, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
                },
                None => Ok(()),
            };
            match res {
                Ok(()) => {
                    if let Some(s) = p.wins.get_mut(&key) {
                        s.w = w;
                        s.h = h;
                    }
                }
                Err(e) => {
                    p.wins.remove(&key);
                    return Err((format!("ResizeBuffers: {e}"), is_device_lost(e.code())));
                }
            }
        }
        Some(_) => {}
    }
    let swap = p.wins.get(&key).map(|s| s.swap.clone()).ok_or_else(|| ("交换链缺失".to_string(), false))?;
    let back: ID3D11Texture2D = unsafe { swap.GetBuffer(0) }
        .map_err(|e| (format!("GetBuffer: {e}"), is_device_lost(e.code())))?;
    let res: ID3D11Resource = back.cast()
        .map_err(|e| (format!("ID3D11Resource: {e}"), is_device_lost(e.code())))?;
    unsafe {
        ctx.UpdateSubresource(&res, 0, None, pixels.as_ptr() as *const c_void, (w * 4) as u32, 0);
    }
    drop(res);
    drop(back);
    let hr = unsafe { swap.Present(0, DXGI_PRESENT(0)) };
    if hr.is_err() {
        return Err((format!("Present: {hr}"), is_device_lost(hr)));
    }
    Ok(())
}

/// 窗口销毁（删围栏 / Explorer 重启 / 退出）时释放它名下的交换链与回退 GDI 表面。
pub(crate) fn forget_window(hwnd: HWND) {
    if let Ok(mut p) = presenters().lock() {
        p.wins.remove(&(hwnd.0 as isize));
    }
    forget_fallback_window(hwnd);
}

/// 丢弃全部窗口的交换链与回退 GDI 表面（Explorer 重启 / 从纯窗口模式转为挂载态时旧窗口全部作废）。
pub(crate) fn forget_all() {
    if let Ok(mut p) = presenters().lock() {
        p.wins.clear();
    }
    forget_fallback_all();
}
