//! 布局管理动作：保存 / 删除 / 应用 / 导出 / 导入。

use super::*;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 配置目录（导出对话框的默认目录）
fn config_dir() -> std::path::PathBuf {
    app::app()
        .try_borrow()
        .ok()
        .and_then(|a| a.path.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// 保存当前全部围栏为一份布局（自动命名「布局 N」）并落盘
pub(in crate::platform::settings) fn layout_save() {
    let mut a = app::app().borrow_mut();
    crate::app::profiles::save_current_layout(&mut a.cfg, unix_now());
    a.save();
}

/// 删除指定下标的布局
pub(in crate::platform::settings) fn layout_delete(idx: usize) {
    let mut a = app::app().borrow_mut();
    if crate::app::profiles::delete_layout(&mut a.cfg, idx) {
        a.save();
    }
}

/// 应用一条布局：
/// 1. 纯数据层：先自动备份当前布局（「应用前备份」仅保留最新 1 条），再把快照写回 cfg.fences 并 sanitize；
/// 2. 平台层：销毁布局里已不存在的旧窗口、为新增围栏建窗口、更新 hwnds 与运行时缓存；
/// 3. 同步图标归属落位、重算裁剪区并重绘全部围栏。
///
/// 注意：应用期间不持有 App 借用来跨平台调用（create_fence_window / refresh 内部会再借 App）。
pub(in crate::platform::settings) fn layout_apply(_hwnd: HWND, idx: usize) {
    let Some(profile) = app::app().try_borrow().ok().and_then(|a| a.cfg.layouts.get(idx).cloned()) else {
        return;
    };
    let (removed, ids) = {
        let mut a = app::app().borrow_mut();
        crate::app::profiles::backup_before_apply(&mut a.cfg, unix_now());
        crate::app::profiles::apply_layout_data(&mut a.cfg, &profile);
        // 布局里的围栏 id 可能远大于当前计数器：同步 next_id 避免以后新建围栏撞号；
        // 运行时激活的标签页对旧围栏已无意义，清空让新布局回到默认激活成员
        a.resync_next_id();
        a.tab_active.clear();
        let keep: Vec<u32> = a.cfg.fences.iter().map(|f| f.id).collect();
        // 旧窗口里布局已不存在的：取走 hwnd 供随后销毁，并清掉运行时状态
        let mut removed: Vec<(u32, isize)> = Vec::new();
        let stale: Vec<u32> = a.hwnds.keys().copied().filter(|id| !keep.contains(id)).collect();
        for id in stale {
            if let Some(h) = a.hwnds.remove(&id) {
                removed.push((id, h));
            }
            a.rollup_anims.remove(&id);
            a.reflows.remove(&id);
        }
        // 应用布局会整体替换 locked 状态：同步全局锁标志
        refresh_locked_flag(&a.cfg.fences);
        a.save();
        (removed, keep)
    };
    unsafe {
        for (id, h) in &removed {
            let _ = DestroyWindow(hwnd_from(*h));
            crate::platform::forget_fence(*id);
            crate::dock::remove_panel(*id);
        }
        // 补齐布局里新增的围栏（旧 id 复用原窗口）
        let new_ids: Vec<u32> = {
            let a = app::app().borrow();
            ids.iter().copied().filter(|id| !a.hwnds.contains_key(id)).collect()
        };
        for id in new_ids {
            let fence = { app::app().try_borrow().ok().and_then(|a| a.fence(id).cloned()) };
            if let Some(f) = fence {
                match create_fence_window(&f) {
                    Ok(h) => {
                        app::app().borrow_mut().hwnds.insert(id, h.0 as isize);
                    }
                    Err(e) => log_error!("创建围栏窗口失败 ({}): {e:#}", f.title),
                }
            }
        }
        // 图标归属 / 排序 / 间距都可能变了：重新落位 + 重算裁剪 + 全部重绘
        sync_and_redraw(false, None);
        update_icon_clipping();
        for id in &ids {
            refresh_by_id(*id);
        }
        crate::dock::flush();
    }
}

/// 通用文件对话框（保存 / 打开 JSON 布局文件）；取消返回 None
unsafe fn layout_file_dialog(hwnd: HWND, save: bool, title: &str, default: &std::path::Path) -> Option<std::path::PathBuf> {
    unsafe {
        use windows::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
            OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };
        use windows::core::PWSTR;
        let mut buf = [0u16; 1024];
        if !default.as_os_str().is_empty() {
            let d = to_wide(&default.to_string_lossy());
            let n = d.len().saturating_sub(1).min(buf.len() - 1);
            buf[..n].copy_from_slice(&d[..n]);
        }
        // 过滤器：双 0 结尾；每对是 [显示文本, 通配符]
        let filter: Vec<u16> = "布局文件 (*.json)\0*.json\0所有文件 (*.*)\0*.*\0\0".encode_utf16().collect();
        let title_w = to_wide(title);
        let ext_w = to_wide("json");
        let flags = if save {
            OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY
        } else {
            OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY
        };
        let mut ofn = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: hwnd,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            lpstrFile: PWSTR(buf.as_mut_ptr()),
            nMaxFile: buf.len() as u32,
            lpstrTitle: PCWSTR(title_w.as_ptr()),
            lpstrDefExt: PCWSTR(ext_w.as_ptr()),
            Flags: flags,
            ..Default::default()
        };
        let ok = if save {
            GetSaveFileNameW(&mut ofn).as_bool()
        } else {
            GetOpenFileNameW(&mut ofn).as_bool()
        };
        if !ok {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        Some(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

/// 导出全部布局为 JSON（数组），默认文件名 `<配置目录>/corral-layouts.json`
pub(in crate::platform::settings) fn layout_export(hwnd: HWND) {
    let layouts = match app::app().try_borrow() {
        Ok(a) => a.cfg.layouts.clone(),
        Err(_) => return,
    };
    let text = match serde_json::to_string_pretty(&layouts) {
        Ok(t) => t,
        Err(e) => {
            log_error!("导出布局失败: {e}");
            return;
        }
    };
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let default = dir.join("corral-layouts.json");
    let Some(path) = (unsafe { layout_file_dialog(hwnd, true, "导出布局", &default) }) else {
        return;
    };
    match std::fs::write(&path, text) {
        Ok(()) => log_info!("已导出 {} 条布局到 {}", layouts.len(), path.display()),
        Err(e) => log_error!("导出布局失败: {e}"),
    }
}

/// 从 JSON 文件导入布局：同名覆盖、不同名追加，最多 32 条
pub(in crate::platform::settings) fn layout_import(hwnd: HWND) {
    let dir = config_dir();
    let default = dir.join("corral-layouts.json");
    let Some(path) = (unsafe { layout_file_dialog(hwnd, false, "导入布局", &default) }) else {
        return;
    };
    // 导入文件大小设上限：避免误选超大文件 / 恶意构造文件把进程读爆
    const MAX_IMPORT_BYTES: u64 = 8 * 1024 * 1024;
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_IMPORT_BYTES) {
        log_error!("布局文件过大（超过 {MAX_IMPORT_BYTES} 字节），拒绝导入: {}", path.display());
        return;
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            log_error!("读取布局文件失败: {e}");
            return;
        }
    };
    match crate::app::profiles::parse_imported_layouts(&text) {
        Ok(list) => {
            let mut a = app::app().borrow_mut();
            let n = crate::app::profiles::merge_imported_layouts(&mut a.cfg, list);
            if n > 0 {
                a.save();
            }
            log_info!("已从 {} 导入 {n} 条布局", path.display());
        }
        Err(e) => log_error!("导入布局失败: {e}"),
    }
}
