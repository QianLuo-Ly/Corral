//! Folder Portal 交互：点击 / 双击 / 悬停 / 滚轮 / 键盘 / 右键菜单 / 文件夹选择。

use super::*;

// ---------------------------------------------------------------- 交互

pub(super) fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    (rc.right - rc.left, rc.bottom - rc.top)
}

pub(super) fn cell_sizes() -> (i32, i32) {
    app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .map(|a| (a.fence_cell_w.max(64), a.fence_cell_h.max(64)))
        .unwrap_or((91, 91))
}

pub(super) fn fence_of_hwnd(hwnd: HWND) -> Option<u32> {
    let g = lock_mgr();
    g.portals.iter().find(|(_, p)| p.hwnd == hwnd.0 as isize).map(|(id, _)| *id)
}

pub(super) fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let v = lparam.0;
    let x = (v & 0xFFFF) as u16 as i16 as i32;
    let y = ((v >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

pub(super) fn open_path(target: &Path, workdir: &str) {
    unsafe {
        let file = to_wide(&target.to_string_lossy());
        let dir = to_wide(workdir);
        let r = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file.as_ptr()),
            None,
            PCWSTR(dir.as_ptr()),
            SW_SHOWNORMAL,
        );
        if (r.0 as usize) <= 32 {
            log_warn!("打开失败: {}", target.display());
        }
    }
}

pub(super) fn open_entry(fid: u32, idx: usize) {
    let info = {
        let g = lock_mgr();
        g.portals.get(&fid).and_then(|p| {
            p.entries.get(idx).map(|e| (p.path.clone(), e.name.clone()))
        })
    };
    if let Some((dir, name)) = info {
        let target = Path::new(&dir).join(&name);
        open_path(&target, &dir);
    }
}

pub(super) fn open_selected(fid: u32) {
    let info = {
        let g = lock_mgr();
        g.portals.get(&fid).and_then(|p| {
            p.selected
                .and_then(|i| p.entries.get(i).map(|e| (p.path.clone(), e.name.clone())))
        })
    };
    if let Some((dir, name)) = info {
        let target = Path::new(&dir).join(&name);
        open_path(&target, &dir);
    }
}

pub(super) fn on_lbutton(hwnd: HWND, lparam: LPARAM, dbl: bool) {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let (x, y) = lparam_xy(lparam);
        let mut open_idx = None;
        {
            let mut g = lock_mgr();
            let Some(p) = g.portals.get_mut(&fid) else { return };
            let idx = hit_item(&layout, p.entries.len(), p.scroll, x, y);
            if dbl {
                if let Some(i) = idx {
                    open_idx = Some(i);
                    if p.selected != Some(i) {
                        p.selected = Some(i);
                        invalidate_portal(p);
                    }
                }
            } else if p.selected != idx || p.hover != idx {
                p.selected = idx;
                p.hover = idx;
                invalidate_portal(p);
            }
        }
        if let Some(i) = open_idx {
            open_entry(fid, i);
        }

}

pub(super) unsafe fn on_mousemove(hwnd: HWND, lparam: LPARAM) {
    unsafe {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let (x, y) = lparam_xy(lparam);
        let mut g = lock_mgr();
        let Some(p) = g.portals.get_mut(&fid) else { return };
        if !p.tracking {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            if TrackMouseEvent(&mut tme).is_ok() {
                p.tracking = true;
            }
        }
        let hv = hit_item(&layout, p.entries.len(), p.scroll, x, y);
        if p.hover != hv {
            p.hover = hv;
            invalidate_portal(p);
        }
    }
}

pub(super) fn on_mouseleave(hwnd: HWND) {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let mut g = lock_mgr();
        let Some(p) = g.portals.get_mut(&fid) else { return };
        p.tracking = false;
        if p.hover.take().is_some() {
            invalidate_portal(p);
        }

}

pub(super) fn on_wheel(hwnd: HWND, wparam: WPARAM) {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        if delta == 0 {
            return;
        }
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let mut g = lock_mgr();
        let Some(p) = g.portals.get_mut(&fid) else { return };
        let total = layout.total_rows(p.entries.len());
        let ns = scroll_for_wheel(p.scroll, delta, total, layout.vis_rows);
        if ns != p.scroll {
            p.scroll = ns;
            p.hover = None;
            invalidate_portal(p);
        }

}

pub(super) unsafe fn on_rbutton(hwnd: HWND, lparam: LPARAM) {
    unsafe {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let (x, y) = lparam_xy(lparam);
        let has_sel = {
            let mut g = lock_mgr();
            let Some(p) = g.portals.get_mut(&fid) else { return };
            let idx = hit_item(&layout, p.entries.len(), p.scroll, x, y);
            if let Some(i) = idx {
                p.selected = Some(i);
                p.hover = Some(i);
                invalidate_portal(p);
            }
            p.selected.map(|i| i < p.entries.len()).unwrap_or(false)
        };
        show_portal_menu(hwnd, fid, true, has_sel);
    }
}

pub(super) fn on_key(hwnd: HWND, vk: u32) {
        let Some(fid) = fence_of_hwnd(hwnd) else { return };
        let (w, h) = client_size(hwnd);
        let (cw, ch) = cell_sizes();
        let layout = grid_layout(w, h, cw, ch);
        let mut open_idx = None;
        let mut refresh = false;
        {
            let mut g = lock_mgr();
            let Some(p) = g.portals.get_mut(&fid) else { return };
            let n = p.entries.len();
            if n == 0 {
                return;
            }
            let cur = p.selected.unwrap_or(0) as i32;
            let total = layout.total_rows(n);
            let next = if vk == VK_RETURN.0 as u32 {
                open_idx = p.selected.filter(|i| *i < n);
                cur
            } else if vk == VK_F5.0 as u32 {
                refresh = true;
                cur
            } else if vk == VK_LEFT.0 as u32 {
                (cur - 1).max(0)
            } else if vk == VK_RIGHT.0 as u32 {
                (cur + 1).min(n as i32 - 1)
            } else if vk == VK_UP.0 as u32 {
                (cur - layout.cols).max(0)
            } else if vk == VK_DOWN.0 as u32 {
                (cur + layout.cols).min(n as i32 - 1)
            } else if vk == VK_HOME.0 as u32 {
                0
            } else if vk == VK_END.0 as u32 {
                n as i32 - 1
            } else {
                cur
            };
            if p.selected != Some(next as usize) {
                p.selected = Some(next as usize);
                let row = next / layout.cols.max(1);
                if row < p.scroll {
                    p.scroll = row;
                } else if row >= p.scroll + layout.vis_rows {
                    p.scroll = row - layout.vis_rows + 1;
                }
                p.scroll = clamp_scroll_row(p.scroll, total, layout.vis_rows);
                invalidate_portal(p);
            }
        }
        if refresh {
            force_refresh(fid);
        }
        if let Some(i) = open_idx {
            open_entry(fid, i);
        }

}

pub(super) unsafe fn restore_portal_z(owner: HWND) {
    unsafe {
        if !IsWindow(Some(owner)).as_bool() || fence_of_hwnd(owner).is_none() {
            return;
        }
        if let Some(anchor) = desktop_anchor() {
            if IsWindow(Some(anchor)).as_bool() {
                let _ = SetWindowPos(
                    owner,
                    Some(anchor),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
    }
}

/// 弹出 Folder Portal 菜单。`with_open_entry` = true 用于门户内右键（「打开」针对选中条目），
/// false 用于围栏标题菜单（「打开文件夹」针对绑定文件夹本身）。owner 需是顶层/可作菜单宿主的窗口。
pub(super) unsafe fn show_portal_menu(owner: HWND, fid: u32, with_open_entry: bool, has_sel: bool) {
    unsafe {
        let Some(path) = portal_path(fid) else { return };
        let Ok(menu) = CreatePopupMenu() else { return };
        if with_open_entry {
            let flags = if has_sel { MF_STRING } else { MF_STRING | MF_GRAYED };
            let _ = AppendMenuW(menu, flags, CMD_OPEN_ENTRY, w!("打开"));
            let _ = SetMenuDefaultItem(menu, CMD_OPEN_ENTRY as u32, 0);
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_FOLDER, w!("打开文件夹"));
        if !with_open_entry {
            let _ = SetMenuDefaultItem(menu, CMD_OPEN_FOLDER as u32, 0);
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_EXPLORER, w!("在资源管理器中打开"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, w!("刷新"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_UNBIND, w!("解除 Folder Portal"));

        let portal_owner = fence_of_hwnd(owner).is_some();
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        if !owner.0.is_null() {
            let _ = SetForegroundWindow(owner);
        }
        if let Some(c) = app::try_app() {
            if let Ok(mut a) = c.try_borrow_mut() {
                a.menu_open = true;
            }
        }
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, owner, None).0
            as usize;
        if let Some(c) = app::try_app() {
            if let Ok(mut a) = c.try_borrow_mut() {
                a.menu_open = false;
            }
        }
        if !owner.0.is_null() {
            let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        }
        let _ = DestroyMenu(menu);
        // SetForegroundWindow 可能把门户提到普通窗口之上：还原「紧贴桌面上方」
        if portal_owner {
            restore_portal_z(owner);
        }
        match cmd {
            CMD_OPEN_ENTRY => open_selected(fid),
            CMD_OPEN_FOLDER | CMD_OPEN_EXPLORER => open_path(Path::new(&path), &path),
            CMD_REFRESH => force_refresh(fid),
            CMD_UNBIND => unbind(fid),
            _ => {}
        }
    }
}

/// 「选择文件夹」对话框（IFileDialog，现代样式）：返回所选文件夹路径，取消或失败返回 None
pub(super) unsafe fn pick_folder(initial: Option<&str>) -> Option<String> {
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        if let Ok(opts) = dialog.GetOptions() {
            let _ = dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        }
        let _ = dialog.SetTitle(w!("选择要绑定为 Folder Portal 的文件夹"));
        let _ = dialog.SetOkButtonLabel(w!("绑定此文件夹"));
        if let Some(dir) = initial {
            let wide = to_wide(dir);
            if let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&item);
            }
        }
        if dialog.Show(None).is_err() {
            return None; // 用户取消
        }
        let item = dialog.GetResult().ok()?;
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pw.to_string().ok()?;
        CoTaskMemFree(Some(pw.0 as *const c_void));
        let s = s.trim().to_string();
        if s.is_empty() || !Path::new(&s).is_dir() {
            return None;
        }
        Some(s)
    }
}
