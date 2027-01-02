//! 跨进程访问 explorer 桌面 ListView 的底层通道：进程句柄 + 远程缓冲 + LVM 基础原语。
//!
//! 主线程的 [`Desktop`]（同步路径 / 命令行 / 退出还原）与后台 desk-io 线程的 `IoConn`
//! 各持一份 [`LvmChannel`]，读写逻辑只在这里实现一次，两套路径不再各维护一份副本。
//! 坐标约定：除 `to_screen` 外，这里所有坐标都是 ListView 客户区坐标，加 `lv_origin` 才是屏幕坐标。

use super::*;

/// 跨进程 LVM 通道；析构时释放远程缓冲与进程句柄
pub(super) struct LvmChannel {
    lv: HWND,
    proc_handle: HANDLE,
    remote: *mut c_void,
    lv_origin: (i32, i32),
}

impl Drop for LvmChannel {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFreeEx(self.proc_handle, self.remote, 0, MEM_RELEASE);
            let _ = CloseHandle(self.proc_handle);
        }
    }
}

impl LvmChannel {
    /// 打开到 `lv` 所在 explorer 进程的跨进程读写通道（独立进程句柄 + 远程缓冲）。
    /// 未找到进程 / 远程分配失败返回 None（调用方退回降级路径）。
    pub(super) fn open(lv: HWND, lv_origin: (i32, i32)) -> Option<LvmChannel> {
        unsafe {
            if lv.0.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(lv, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            let proc_handle = OpenProcess(
                PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_QUERY_INFORMATION,
                false,
                pid,
            )
            .ok()?;
            let remote = VirtualAllocEx(
                proc_handle,
                None,
                REMOTE_SIZE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if remote.is_null() {
                let _ = CloseHandle(proc_handle);
                return None;
            }
            Some(LvmChannel { lv, proc_handle, remote, lv_origin })
        }
    }

    pub(super) fn hwnd(&self) -> HWND {
        self.lv
    }

    /// ListView 客户区坐标 → 屏幕坐标
    pub(super) fn to_screen(&self, p: (i32, i32)) -> (i32, i32) {
        (p.0 + self.lv_origin.0, p.1 + self.lv_origin.1)
    }

    /// 桌面图标数量（单次轻量跨进程查询）
    pub(super) fn icon_count(&self, timeout_ms: u32) -> Option<usize> {
        send_timeout_for(self.lv, LVM_GETITEMCOUNT, WPARAM(0), LPARAM(0), timeout_ms)
    }

    /// 桌面图标是否正处于内联重命名编辑（新建文件夹 / F2）：`LVM_GETEDITCONTROL` 在非编辑态
    /// 可能返回一个并非窗口的句柄，所以必须用 `IsWindow` 确认编辑框真实存在。
    pub(super) fn is_editing(&self) -> bool {
        match send_timeout_for(self.lv, LVM_GETEDITCONTROL, WPARAM(0), LPARAM(0), PROBE_TIMEOUT_MS) {
            Some(h) if h != 0 => unsafe { IsWindow(Some(HWND(h as *mut c_void))).as_bool() },
            _ => false,
        }
    }

    /// 单个图标的 ListView 客户区坐标（`LVM_GETITEMPOSITION`）
    pub(super) unsafe fn lvm_position(&self, index: i32, timeout_ms: u32) -> Option<(i32, i32)> {
        unsafe {
            let pt_ptr = (self.remote as *mut u8).add(OFF_POINT);
            let ok = send_timeout_for(
                self.lv,
                LVM_GETITEMPOSITION,
                WPARAM(index as usize),
                LPARAM(pt_ptr as isize),
                timeout_ms,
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

    /// 读单个 ListView 项的显示名（只跨进程读写一次）
    pub(super) unsafe fn item_text(&self, index: i32, timeout_ms: u32) -> Option<String> {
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
            send_timeout_for(
                self.lv,
                LVM_GETITEMTEXTW,
                WPARAM(index as usize),
                LPARAM(item_ptr as isize),
                timeout_ms,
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

    /// 全量读取图标（名称 + 位置）。
    ///
    /// - `view` 为 Some 时位置优先走 Shell 视图接口（与写位置同一套坐标），拿不到再退回 LVM；
    /// - `with_lvm` 强制同时读出 ListView 坐标（`--dump-icons` 对照用）；
    /// - 任一项读写失败 / 名称为空都返回 None：这拍数据残缺，调用方整轮作废，不能拿残缺列表比对归属。
    pub(super) unsafe fn read_icons(
        &self,
        with_lvm: bool,
        timeout_ms: u32,
        view: Option<&ShellView>,
    ) -> Option<Vec<IconInfo>> {
        unsafe {
            let count = self.icon_count(timeout_ms)? as i32;
            let mut out = Vec::with_capacity(count.max(0) as usize);
            for i in 0..count {
                let name = self.item_text(i, timeout_ms)?;
                // 位置优先从 Shell 视图读；读不到再用 ListView 的。
                // 只在需要对照或没有 Shell 视图时才查 LVM 坐标
                let lvm = if with_lvm || view.is_none() {
                    Some(self.lvm_position(i, timeout_ms)?)
                } else {
                    None
                };
                let from_view = match view {
                    Some(v) => v.position(i),
                    None => None,
                };
                let (px, py) = match from_view {
                    Some(p) => p,
                    None => match lvm {
                        Some(p) => p,
                        None => self.lvm_position(i, timeout_ms)?,
                    },
                };
                out.push(IconInfo { index: i, name, x: px, y: py, lvm });
            }
            Some(out)
        }
    }

    /// LVM_HITTEST 拿到屏幕点下的 ListView 项索引
    pub(super) unsafe fn hit_index(&self, sx: i32, sy: i32, timeout_ms: u32) -> Option<i32> {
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
            let r = send_timeout_for(self.lv, LVM_HITTEST, WPARAM(0), LPARAM(ptr as isize), timeout_ms)?
                as i32;
            (r >= 0).then_some(r)
        }
    }

    /// 屏幕点下的图标显示名
    pub(super) unsafe fn icon_name_at(&self, sx: i32, sy: i32) -> Option<String> {
        unsafe {
            let idx = self.hit_index(sx, sy, SEND_TIMEOUT_MS)?;
            self.item_text(idx, SEND_TIMEOUT_MS)
        }
    }

    /// 当前桌面中被选中的图标名（用于多选拖动整组处理）
    pub(super) unsafe fn selected_icon_names(&self) -> Vec<String> {
        unsafe {
            let Some(count) = send_timeout_for(
                self.lv,
                LVM_GETSELECTEDCOUNT,
                WPARAM(0),
                LPARAM(0),
                SEND_TIMEOUT_MS,
            ) else {
                return Vec::new();
            };
            if count == 0 {
                return Vec::new();
            }
            let mut out = Vec::new();
            let mut idx = match send_timeout_for(
                self.lv,
                LVM_GETNEXTITEM,
                WPARAM(usize::MAX),
                LPARAM(LVNI_SELECTED),
                SEND_TIMEOUT_MS,
            ) {
                Some(v) => v as i32,
                None => return out,
            };
            while idx >= 0 && out.len() < 64 {
                if let Some(name) = self.item_text(idx, SEND_TIMEOUT_MS)
                    && !out.contains(&name)
                {
                    out.push(name);
                }
                let next = match send_timeout_for(
                    self.lv,
                    LVM_GETNEXTITEM,
                    WPARAM(idx as usize),
                    LPARAM(LVNI_SELECTED),
                    SEND_TIMEOUT_MS,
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
    }

    /// 把一批图标移到屏幕坐标（ListView 项索引, 屏幕 x, 屏幕 y）。
    /// 有 Shell 视图走官方 `SelectAndPositionItems`；没有时退回 LVM_SETITEMPOSITION。
    pub(super) unsafe fn apply_moves(&self, moves: &[(i32, i32, i32)], view: Option<&ShellView>) {
        if moves.is_empty() {
            return;
        }
        if let Some(v) = view {
            let local: Vec<(i32, i32, i32)> = moves
                .iter()
                .map(|&(idx, sx, sy)| (idx, sx - self.lv_origin.0, sy - self.lv_origin.1))
                .collect();
            unsafe { v.apply(&local) };
            return;
        }
        for &(index, sx, sy) in moves {
            let lx = sx - self.lv_origin.0;
            let ly = sy - self.lv_origin.1;
            let lparam = ((ly as u16 as isize) << 16) | (lx as u16 as isize);
            let _ = send_timeout_for(
                self.lv,
                LVM_SETITEMPOSITION,
                WPARAM(index as usize),
                LPARAM(lparam),
                SEND_TIMEOUT_MS,
            );
        }
    }
}
