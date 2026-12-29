//! 卸载程序请求的「自我卸载」：还原子类化、清共享状态、销毁窗口、释放共享内存，
//! 然后把自己从 explorer 里卸载，让 `corral_dock_*.dll` 文件立刻可以删除。
//!
//! explorer 加载过的 DLL 默认会一直锁着文件直到 explorer 重启；卸载 Corral 时如果不先
//! 卸掉它，`data\dock\corral_dock_<hash>.dll` / 旧版 `%LOCALAPPDATA%\Corral\dock` 就删不掉，
//! 安装目录也会跟着残留。卸载器给消息窗口发 `WM_CORRAL_UNLOAD`，钩子线程退出消息循环后
//! 走这里清理干净再 `FreeLibraryAndExitThread`。老版本 DLL 不认识这条消息，卸载器另有
//! 重启后延迟删除兜底。

use crate::*;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::LibraryLoader::FreeLibraryAndExitThread;
use windows::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
use windows::Win32::UI::Shell::RemoveWindowSubclass;
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetParent};

/// 卸载器发来的卸载请求（与 installer 的 `WM_CORRAL_UNLOAD` 保持一致）
pub(crate) const WM_CORRAL_UNLOAD: u32 = 0x8000 + 0x0D;

/// 清理并卸载本 DLL（在钩子线程里调用；不返回）
pub(crate) unsafe fn unload_from_explorer() -> ! {
    unsafe {
        // 停掉所有定时器 / 定格浮窗 / 缓存
        go_dormant();
        // 把共享状态里的裁剪、钉子、面板、心跳整体清掉：随后整面重绘时不再画面板 / 挖图标
        let p = shared_ptr();
        if !p.is_null() {
            let v = std::ptr::read_volatile(std::ptr::addr_of!((*p).version));
            let nv = (v & !1).wrapping_add(2);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).version), nv.wrapping_add(1));
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).owner_pid), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).last_msg_tick), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).hidden_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).pin_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).keep_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).panel_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).dirty_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).dirty_full), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).hide_arrows), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).drive_mode), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).drive_count), 0);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).version), nv);
        }
        // 摘掉 DefView / ListView 的子类化，再用原生方式整面重绘一次：
        // 擦掉上一帧画在 ListView 表面上的面板像素、恢复快捷方式箭头
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw != 0 {
            let lv = HWND(lv_raw as *mut c_void);
            if IsWindow(Some(lv)).as_bool() {
                if let Ok(dv) = GetParent(lv) {
                    let _ = RemoveWindowSubclass(dv, Some(defview_subclass), 1);
                }
                let _ = RemoveWindowSubclass(lv, Some(listview_subclass), 2);
                let _ = RedrawWindow(
                    Some(lv),
                    None,
                    None,
                    RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW | RDW_ALLCHILDREN,
                );
            }
        }
        INSTALLED.store(false, Ordering::Release);
        LV.store(0, Ordering::Release);
        clear_install_hook();
        // 销毁消息窗口
        let dock = DOCK_WND.swap(0, Ordering::AcqRel);
        if dock != 0 {
            let _ = DestroyWindow(HWND(dock as *mut c_void));
        }
        // 释放共享内存视图与句柄
        let sh = SHARED.swap(0, Ordering::AcqRel);
        if sh != 0 {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: sh as *mut c_void,
            });
        }
        let h = SHARED_HANDLE.swap(0, Ordering::AcqRel);
        if h != 0 {
            let _ = CloseHandle(HANDLE(h as *mut c_void));
        }
        let hinst = HINSTANCE(HINST.load(Ordering::Acquire) as *mut c_void);
        FreeLibraryAndExitThread(HMODULE(hinst.0), 0)
    }
}
