//! 诊断与兼容性检测：命令行调试入口（悬停 / 拖动模拟、共享内存现场打印）、
//! 预览图渲染，以及启动时对其他桌面分区软件的冲突检测。
//!
//! 与主启动流程分离，避免 `main.rs` 被这些"非关键路径"代码淹没。

use crate::config::{Config, SHADOW_PAD};
use anyhow::{Context, Result};
use std::path::PathBuf;

pub(crate) const WM_APP_DEBUG_HOVER: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 16;
pub(crate) const WM_APP_DEBUG_NUDGE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 17;
pub(crate) const WM_APP_DEBUG_HOVER_TITLE: u32 =
    windows::Win32::UI::WindowsAndMessaging::WM_APP + 26;

pub(crate) fn debug_info() -> Result<()> {
    // 共享内存由运行中的 Corral 创建；这里只读打开看一眼
    unsafe {
        use windows::Win32::System::Memory::{MapViewOfFile, FILE_MAP_READ, OpenFileMappingW};
        let Some(nm) = crate::dock::names() else { return Ok(()) };
        if let Ok(h) = OpenFileMappingW(FILE_MAP_READ.0, false, windows::core::PCWSTR(corral_dock_protocol::wide(&nm.shared).as_ptr())) {
            let p = MapViewOfFile(h, FILE_MAP_READ, 0, 0, 0);
            if !p.Value.is_null() {
                let s = &*(p.Value as *const corral_dock_protocol::SharedState);
                let now = windows::Win32::System::SystemInformation::GetTickCount64();
                println!(
                    "version={} hidden_count={} pin_count={} painted_version={} \
                     last_msg={}ms ago last_clip={}ms ago dirty_count={} dirty_full={}",
                    s.version,
                    s.hidden_count,
                    s.pin_count,
                    s.painted_version,
                    now.saturating_sub(s.last_msg_tick),
                    now.saturating_sub(s.last_clip_tick),
                    s.dirty_count,
                    s.dirty_full
                );
                println!("hidden[0..count]={:?}", &s.hidden[..(s.hidden_count as usize).min(4)]);
                println!("last_passthrough={}ms ago", now.saturating_sub(s.last_passthrough_tick));
                println!(
                    "drive_mode={} drive_failed={} drive_seq={} drive_done={} drive_count={}",
                    s.drive_mode, s.drive_failed, s.drive_seq, s.drive_done_seq, s.drive_count
                );
                println!("pins[0..4]={:?} alive={}", &s.pins[..(s.pin_count as usize).min(4)], crate::dock::alive());
            }
        } else {
            println!("共享内存不存在（Corral 未运行或未初始化钩子）");
        }
    }
    Ok(())
}

pub(crate) fn debug_post(msg: u32, wparam: usize, lparam: isize) -> Result<()> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
    use windows::core::w;
    unsafe {
        match FindWindowW(w!("CorralTrayWindow"), None) {
            Ok(h) => {
                let _ = PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam));
                println!("已投递调试消息");
            }
            Err(_) => println!("当前没有正在运行的 Corral"),
        }
    }
    Ok(())
}

/// 检测是否有其他桌面分区软件正在接管桌面图标：两者都会接管图标位置，同时运行必然互相打架。
///
/// 这类软件不靠独立进程干活：它把 DLL 注入 explorer.exe，在 explorer 进程内部管理图标位置
/// （还会拦截其它程序的写入并立刻改回去）。所以只查同名进程不够，必须同时检查
/// explorer.exe 已加载的模块。
pub(crate) fn warn_if_conflict_app_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, PROCESSENTRY32W,
        Process32FirstW, Process32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
    };
    // 仅用于兼容性检测的第三方软件进程 / 模块 / 注册表标识（发现冲突时提示用户退出即可）
    let mut fg_process = false;
    let mut injected = false;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut explorers = Vec::new();
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case("Fences.exe") {
                    fg_process = true;
                } else if name.eq_ignore_ascii_case("explorer.exe") {
                    explorers.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);

        for pid in explorers {
            let Ok(msnap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) else {
                continue;
            };
            let mut me = MODULEENTRY32W {
                dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
                ..Default::default()
            };
            if Module32FirstW(msnap, &mut me).is_ok() {
                loop {
                    let len = me.szModule.iter().position(|&c| c == 0).unwrap_or(0);
                    let mname = String::from_utf16_lossy(&me.szModule[..len]).to_ascii_lowercase();
                    if mname.contains("fences") || mname.starts_with("desktopdock") {
                        injected = true;
                        break;
                    }
                    if Module32NextW(msnap, &mut me).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(msnap);
            if injected {
                break;
            }
        }
    }
    // 已被用户禁用时（其注册表开关写 Disabled=1）：
    // 这时它的 DLL 仍可能作为 shell 扩展留在 explorer 里，但不再接管桌面，不算冲突。
    if conflict_app_disabled() {
        return false;
    }
    if injected || fg_process {
        log_warn!(
            "检测到其他桌面分区软件正在接管桌面图标（{}）。两者不能同时生效，请先关闭或禁用该软件再使用 Corral。",
            if injected { "已注入 explorer.exe" } else { "桌面分区软件进程在运行" }
        );
    }
    injected || fg_process
}

/// 检查冲突软件是否处于停用状态（其注册表 Disabled 值 == 1）
fn conflict_app_disabled() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    unsafe {
        let mut v: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Stardock\\Fences"),
            w!("Disabled"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        );
        ok.is_ok() && v == 1
    }
}

/// 把配置里的所有围栏合成到一张带渐变背景的画布上，用于验证渲染效果
pub(crate) fn render_shot(cfg: &Config, out: &PathBuf) -> Result<()> {
    let mut cw: usize = 860;
    let mut ch: usize = 560;
    for f in &cfg.fences {
        cw = cw.max((f.x + f.w + SHADOW_PAD + 40).max(0) as usize);
        ch = ch.max((f.y + f.display_h() + SHADOW_PAD + 40).max(0) as usize);
    }

    // 模拟桌面壁纸：深蓝 → 灰蓝 的斜向渐变
    let mut canvas = vec![0u32; cw * ch];
    for y in 0..ch {
        for x in 0..cw {
            let t = ((x as f32 / cw as f32) * 0.35 + (y as f32 / ch as f32) * 0.65).clamp(0.0, 1.0);
            let r = (22.0 + (60.0 - 22.0) * t) as u32;
            let g = (30.0 + (84.0 - 30.0) * t) as u32;
            let b = (48.0 + (116.0 - 48.0) * t) as u32;
            canvas[y * cw + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }

    for f in &cfg.fences {
        let frame = crate::paint::render_fence(f, &cfg.settings);
        crate::paint::blit_over(
            &mut canvas,
            cw,
            ch,
            &frame.data,
            frame.w,
            frame.h,
            f.x - SHADOW_PAD,
            f.y - SHADOW_PAD,
        );
    }

    let mut rgb = Vec::with_capacity(cw * ch * 3);
    for px in &canvas {
        rgb.push(((px >> 16) & 0xFF) as u8);
        rgb.push(((px >> 8) & 0xFF) as u8);
        rgb.push((px & 0xFF) as u8);
    }
    image::save_buffer(
        out,
        &rgb,
        cw as u32,
        ch as u32,
        image::ExtendedColorType::Rgb8,
    )
    .with_context(|| format!("保存预览图失败: {}", out.display()))?;
    Ok(())
}
