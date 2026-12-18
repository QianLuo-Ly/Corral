use super::*;
use crate::config::{SortMode, TitlebarPos};

/// 右键菜单「不透明度」档位（与 Fences 7 一致的五档）
const OPACITY_PRESETS: [(f32, &str); 5] = [
    (1.0, "100%"),
    (0.90, "90%"),
    (0.75, "75%"),
    (0.50, "50%"),
    (0.25, "25%"),
];
/// 右键菜单「调整间距」倍率
const SPACING_PRESETS: [(f32, &str); 6] = [
    (0.8, "0.8x"),
    (0.9, "0.9x"),
    (1.0, "1.0x"),
    (1.1, "1.1x"),
    (1.2, "1.2x"),
    (1.4, "1.4x"),
];
/// 「标题栏位置」子菜单顺序（下标与 CMD_TITLE_POS_BASE + i 对应）
const TITLE_POS_ORDER: [TitlebarPos; 3] = [TitlebarPos::Auto, TitlebarPos::Top, TitlebarPos::Bottom];

/// 勾选前缀：选中画 ✓，未选中留同宽缩进，子菜单里各行左对齐
fn check(on: bool, label: &str) -> String {
    if on {
        format!("✓ {label}")
    } else {
        format!("   {label}")
    }
}

/// 找最接近当前值的档位下标（用于给不透明度 / 间距子菜单打勾），永远返回一个合法下标
fn closest_idx(val: f32, items: &[f32]) -> usize {
    let mut best = 0usize;
    let mut best_d = f32::INFINITY;
    for (i, &v) in items.iter().enumerate() {
        let d = (val - v).abs();
        if d.is_finite() && d < best_d {
            best_d = d;
            best = i;
        }
    }
    best
}

/// 追加一条菜单项：文本按需转成 UTF-16（含结尾 0）
unsafe fn add_item(menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, label: &str) {
    unsafe {
        let wl = to_wide(label);
        let _ = AppendMenuW(menu, flags, id, PCWSTR(wl.as_ptr()));
    }
}

pub(crate) unsafe fn show_create_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, CMD_CREATE_HERE, w!("在此创建围栏"));
        let _ = SetMenuDefaultItem(menu, CMD_CREATE_HERE as u32, 0);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_CANCEL_CREATE, w!("取消"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        app::app().borrow_mut().menu_open = true;
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        )
        .0 as usize;
        app::app().borrow_mut().menu_open = false;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if cmd == CMD_CREATE_HERE {
            finish_pending_fence();
        } else if let Ok(mut g) = PENDING_RECT.lock() {
            *g = None;
        }
    }
}

/// 确认创建：按矩形建围栏窗口、归入框内图标、立即弹出命名框
pub(crate) unsafe fn finish_pending_fence() {
    unsafe {
        let rect = PENDING_RECT.lock().ok().and_then(|mut g| g.take());
        if let Ok(mut g) = DRAFT_SNAP.lock() {
            *g = None;
        }
        let Some((x, y, w, h)) = rect else {
            return;
        };
        let new_id = {
            let mut a = app::app().borrow_mut();
            let id = a.create_fence_in_rect(x, y, w, h);
            // 新建的围栏默认未锁定：同步全局锁标志（全部锁定 → 存在未锁围栏）
            refresh_locked_flag(&a.cfg.fences);
            a.save();
            id
        };
        let fence = { app::app().borrow().fence(new_id).cloned() };
        if let Some(f) = fence {
            match create_fence_window(&f) {
                Ok(h) => {
                    app::app().borrow_mut().hwnds.insert(new_id, h.0 as isize);
                }
                Err(e) => log_error!("创建围栏窗口失败: {e:#}"),
            }
        }
        sync_and_redraw(false, None);
        refresh_by_id(new_id);
        // 创建后直接进入命名，用户自己起名字
        show_rename(new_id, 0);
    }
}

/// 悬停/拖拽缩放边角时切系统缩放光标，返回光标句柄供定时器持续维持

pub(crate) unsafe fn show_menu(hwnd: HWND, fence_id: u32) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        // fence_id == 0 表示桌面空白处菜单
        let desktop_mode = fence_id == 0;
        let icons_hidden = { app::app().borrow().icons_hidden };
        // 桌面页列表（默认页 + 自定义页）与当前页：菜单构建前一次性取好，不在 TrackPopupMenu 期间持有借用
        let (pages, active_page) = {
            let a = app::app().borrow();
            (a.page_list(), a.cfg.active_page)
        };

        if !desktop_mode {
            // 先克隆一份围栏配置做快照：菜单构建期间不持有 App 借用（TrackPopupMenu 会泵消息）
            let Some(f) = ({ app::app().borrow().fence(fence_id).cloned() }) else {
                let _ = DestroyMenu(menu);
                return;
            };

            // 重命名：锁定围栏不可改名（灰显）
            let rename_flags = if f.locked { MF_STRING | MF_GRAYED } else { MF_STRING };
            add_item(menu, rename_flags, CMD_RENAME, "重命名…");
            add_item(menu, MF_STRING, CMD_RULE, "自动归类规则…");
            add_item(menu, MF_SEPARATOR, 0, "");

            // 视图 > 卷起（非贴顶围栏也可手动卷起；贴顶围栏仍由悬停自动卷起）
            if let Ok(sub) = CreatePopupMenu() {
                add_item(sub, MF_STRING, CMD_VIEW_ROLLUP, &check(f.collapsed, "卷起"));
                add_item(menu, MF_POPUP, sub.0 as usize, "视图");
            }
            // 从“速隐”排除（顶层快捷开关 + 隐私子菜单里的同项，对标 Fences 7）
            add_item(menu, MF_STRING, CMD_EXCLUDE_QUICK_HIDE, &check(f.exclude_quick_hide, "从“速隐”排除"));
            if let Ok(sub) = CreatePopupMenu() {
                add_item(sub, MF_STRING, CMD_EXCLUDE_QUICK_HIDE, &check(f.exclude_quick_hide, "从“速隐”排除"));
                add_item(menu, MF_POPUP, sub.0 as usize, "隐私");
            }

            // 不透明度：五档预设（勾选最接近当前档）+ 更不透明 / 更透明
            if let Ok(sub) = CreatePopupMenu() {
                let vals = [OPACITY_PRESETS[0].0, OPACITY_PRESETS[1].0, OPACITY_PRESETS[2].0, OPACITY_PRESETS[3].0, OPACITY_PRESETS[4].0];
                let best = closest_idx(f.opacity, &vals);
                for (i, (_, label)) in OPACITY_PRESETS.iter().enumerate() {
                    add_item(sub, MF_STRING, CMD_OPACITY_BASE + i, &check(i == best, label));
                }
                add_item(sub, MF_SEPARATOR, 0, "");
                add_item(sub, MF_STRING, CMD_OPACITY_UP, "更不透明 (+8%)");
                add_item(sub, MF_STRING, CMD_OPACITY_DOWN, "更透明 (-8%)");
                add_item(menu, MF_POPUP, sub.0 as usize, "不透明度");
            }

            // 标题栏位置：自动 / 顶部 / 底部
            if let Ok(sub) = CreatePopupMenu() {
                for (i, pos) in TITLE_POS_ORDER.iter().enumerate() {
                    add_item(sub, MF_STRING, CMD_TITLE_POS_BASE + i, &check(*pos == f.title_pos, pos.label()));
                }
                add_item(menu, MF_POPUP, sub.0 as usize, "标题栏位置");
            }

            // 调整间距：图标格子步进倍率（勾选最接近当前档）
            if let Ok(sub) = CreatePopupMenu() {
                let vals = [SPACING_PRESETS[0].0, SPACING_PRESETS[1].0, SPACING_PRESETS[2].0, SPACING_PRESETS[3].0, SPACING_PRESETS[4].0, SPACING_PRESETS[5].0];
                let best = closest_idx(f.spacing_scale, &vals);
                for (i, (_, label)) in SPACING_PRESETS.iter().enumerate() {
                    add_item(sub, MF_STRING, CMD_SPACING_BASE + i, &check(i == best, label));
                }
                add_item(menu, MF_POPUP, sub.0 as usize, "调整间距");
            }

            add_item(menu, MF_SEPARATOR, 0, "");

            // 颜色：复制 / 粘贴（仅剪贴板有值时出现）/ 编辑 / 预设背景色
            add_item(menu, MF_STRING, CMD_COPY_COLOR, "复制颜色");
            let has_clip = COLOR_CLIP.lock().map(|g| g.is_some()).unwrap_or(false);
            if has_clip {
                add_item(menu, MF_STRING, CMD_PASTE_COLOR, "粘贴颜色");
            }
            add_item(menu, MF_STRING, CMD_EDIT_COLOR, "编辑颜色…");
            if let Ok(sub) = CreatePopupMenu() {
                for (i, (name, _)) in PALETTE.iter().enumerate() {
                    add_item(sub, MF_STRING, CMD_COLOR_BASE + i, &check(i == f.color, name));
                }
                add_item(menu, MF_POPUP, sub.0 as usize, "背景颜色");
            }

            add_item(menu, MF_SEPARATOR, 0, "");

            // 排序方式：9 种（✓ 当前 sort_mode）
            if let Ok(sub) = CreatePopupMenu() {
                for (i, mode) in SortMode::ALL.iter().enumerate() {
                    add_item(sub, MF_STRING, CMD_SORT_BASE + i, &check(*mode == f.sort_mode, mode.label()));
                }
                add_item(menu, MF_POPUP, sub.0 as usize, "排序方式");
            }

            // 移动到页面：把该围栏分配到其它桌面页（✓ 当前所在页）；移到非当前页后围栏立即隐藏
            if let Ok(sub) = CreatePopupMenu() {
                for (i, (pid, name)) in pages.iter().enumerate().take(16) {
                    add_item(sub, MF_STRING, CMD_MOVE_PAGE_BASE + i, &check(f.page == *pid, name));
                }
                add_item(menu, MF_POPUP, sub.0 as usize, "移动到页面");
            }
            // Tab 组：当前围栏属于标签组时提供「取消标签组」（拆组，成员恢复独立围栏）
            if f.tab_group != 0 {
                add_item(menu, MF_STRING, CMD_UNGROUP_TABS, "取消标签组");
            }

            add_item(menu, MF_SEPARATOR, 0, "");

            // 锁定：当前围栏 toggle + 批量锁定 / 解锁
            add_item(menu, MF_STRING, CMD_TOGGLE_FENCE_LOCK, &check(f.locked, "锁定围栏"));
            add_item(menu, MF_STRING, CMD_LOCK_ALL, "锁定所有围栏");
            add_item(menu, MF_STRING, CMD_UNLOCK_ALL, "解锁所有围栏");

            add_item(menu, MF_SEPARATOR, 0, "");

            add_item(menu, MF_STRING, CMD_CONFIG_CORRAL, "配置 Corral…");
            add_item(menu, MF_SEPARATOR, 0, "");
            // Folder Portal：未绑定显示「绑定文件夹…」，已绑定显示门户子菜单 + 解除
            if crate::platform::has_portal(fence_id) {
                add_item(menu, MF_STRING, CMD_PORTAL_MENU, "Folder Portal 菜单…");
                add_item(menu, MF_STRING, CMD_PORTAL_UNBIND, "解除 Folder Portal");
            } else {
                add_item(menu, MF_STRING, CMD_PORTAL_BIND, "绑定文件夹…");
            }
            add_item(menu, MF_SEPARATOR, 0, "");
            let del_flags = if f.locked { MF_STRING | MF_GRAYED } else { MF_STRING };
            add_item(menu, del_flags, CMD_DELETE, "删除此围栏");
        } else {
            // 桌面空白处菜单：保留原项；「锁定围栏」为全局批量锁（所有围栏一起锁定 / 解锁）
            let _ = AppendMenuW(menu, MF_STRING, CMD_NEW, w!("新建围栏"));
            let lock_label = if LOCKED.load(Ordering::Relaxed) {
                w!("✓ 锁定围栏")
            } else {
                w!("锁定围栏")
            };
            let _ = AppendMenuW(menu, MF_STRING, CMD_LOCK, lock_label);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_ARRANGE, w!("整理桌面图标"));
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_TOGGLE_ICONS,
                if icons_hidden { w!("退出快速隐藏") } else { w!("快速隐藏桌面") },
            );
            let _ = AppendMenuW(menu, MF_STRING, CMD_RESTORE, w!("还原桌面图标位置"));
            // 桌面页：列出所有页并 ✓ 当前页，点击切换（切换流程见 platform::switch_active_page）
            if let Ok(sub) = CreatePopupMenu() {
                for (i, (pid, name)) in pages.iter().enumerate().take(16) {
                    add_item(sub, MF_STRING, CMD_PAGE_BASE + i, &check(*pid == active_page, name));
                }
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("桌面页"));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, w!("设置…"));
            let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("退出 Corral"));
        }

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        app::app().borrow_mut().menu_open = true;
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        )
        .0 as usize;
        app::app().borrow_mut().menu_open = false;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        if cmd != 0 {
            let anchor = if desktop_mode { Some((pt.x, pt.y)) } else { None };
            exec_cmd(hwnd, fence_id, cmd, anchor);
        }
    }
}

// ---------------------------------------------------------------- 托盘图标 / 开机自启

/// 用系统取色对话框挑选自定义背景色并写入该围栏（hwnd 作为对话框宿主）
unsafe fn pick_fence_color(hwnd: HWND, fence_id: u32) {
    unsafe {
    use windows::Win32::UI::Controls::Dialogs::{
        CC_ANYCOLOR, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, CHOOSECOLOR_FLAGS, ChooseColorW,
    };
    let initial = {
        let a = app::app().borrow();
        match a.fence(fence_id) {
            Some(f) => f.custom_color.unwrap_or_else(|| crate::app::appearance::effective_base(f)),
            None => return,
        }
    };
    let mut custom = [COLORREF(0); 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: COLORREF(initial[0] as u32 | ((initial[1] as u32) << 8) | ((initial[2] as u32) << 16)),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CHOOSECOLOR_FLAGS(CC_RGBINIT.0 | CC_FULLOPEN.0 | CC_ANYCOLOR.0),
        ..Default::default()
    };
    if !ChooseColorW(&mut cc).as_bool() {
        return;
    }
    let c = cc.rgbResult.0;
    let rgb = [(c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8];
    {
        let mut a = app::app().borrow_mut();
        if let Some(f) = a.fence_mut(fence_id) {
            f.custom_color = Some(rgb);
        }
        a.save();
    }
    refresh_by_id(fence_id);
    crate::dock::flush();
    }
}

pub(crate) unsafe fn exec_cmd(hwnd: HWND, fence_id: u32, cmd: usize, anchor: Option<(i32, i32)>) {
    unsafe {
        match cmd {
            CMD_NEW => {
                let new_id = {
                    let mut a = app::app().borrow_mut();
                    let id = match anchor {
                        Some((ax, ay)) => a.add_fence_at(ax, ay, screen_size()),
                        None => a.add_fence(),
                    };
                    refresh_locked_flag(&a.cfg.fences);
                    a.save();
                    id
                };
                let fence = { app::app().borrow().fence(new_id).cloned() };
                if let Some(f) = fence {
                    match create_fence_window(&f) {
                        Ok(h) => {
                            app::app().borrow_mut().hwnds.insert(new_id, h.0 as isize);
                        }
                        Err(e) => log_error!("创建围栏窗口失败: {e:#}"),
                    }
                }
                sync_and_redraw(false, None);
                refresh_by_id(new_id);
                show_rename(new_id, 0);
            }
            CMD_TOGGLE => {
                // 兼容旧消息：不再手动翻转折叠，统一按贴顶悬停规则重算
                let changed = {
                    let mut a = app::app().borrow_mut();
                    a.refresh_rollup(ROLLUP_OPEN.load(Ordering::Relaxed))
                };
                sync_and_redraw(false, None);
                if !changed.is_empty() {
                    ensure_rollup_timer();
                }
                for (id, _) in changed {
                    refresh_by_id(id);
                }
            }
            CMD_LOCK => {
                // 桌面菜单的全局锁：批量写所有围栏的 locked 并同步 LOCKED
                let now = !LOCKED.load(Ordering::Relaxed);
                {
                    let mut a = app::app().borrow_mut();
                    for f in &mut a.cfg.fences {
                        f.locked = now;
                    }
                    if a.cfg.fences.is_empty() {
                        // 还没有围栏时也允许切换全局锁（之后新建的围栏仍可单独解锁）
                        LOCKED.store(now, Ordering::Relaxed);
                    } else {
                        refresh_locked_flag(&a.cfg.fences);
                    }
                    a.save();
                }
                if now {
                    HOVER_TITLE.store(0, Ordering::Relaxed);
                }
            }
            CMD_TOGGLE_FENCE_LOCK => {
                let now = {
                    let mut a = app::app().borrow_mut();
                    let Some(f) = a.fence_mut(fence_id) else { return };
                    f.locked = !f.locked;
                    let now = f.locked;
                    refresh_locked_flag(&a.cfg.fences);
                    a.save();
                    now
                };
                let _ = now;
                // 锁定态变化可能影响悬停控件显示（全锁时 HOVER_TITLE 会被清零），重绘一次该围栏
                refresh_by_id(fence_id);
            }
            CMD_LOCK_ALL | CMD_UNLOCK_ALL => {
                let lock = cmd == CMD_LOCK_ALL;
                {
                    let mut a = app::app().borrow_mut();
                    for f in &mut a.cfg.fences {
                        f.locked = lock;
                    }
                    refresh_locked_flag(&a.cfg.fences);
                    a.save();
                }
                if lock {
                    HOVER_TITLE.store(0, Ordering::Relaxed);
                }
            }
            CMD_VIEW_ROLLUP => {
                // 视图 > 卷起：toggle 当前围栏的 collapsed（非贴顶围栏手动卷起 / 展开；
                // 贴顶围栏下一次悬停判定会按鼠标位置重新落定，这里立即生效一次）
                {
                    let mut a = app::app().borrow_mut();
                    let Some(f) = a.fence_mut(fence_id) else { return };
                    f.collapsed = !f.collapsed;
                    // 标签组成员共享折叠态：同步给组内全部成员
                    a.sync_tab_group_geometry(fence_id);
                    a.save();
                }
                update_icon_clipping();
                refresh_by_id(fence_id);
                crate::dock::flush();
            }
            CMD_EXCLUDE_QUICK_HIDE => {
                let mut a = app::app().borrow_mut();
                if let Some(f) = a.fence_mut(fence_id) {
                    f.exclude_quick_hide = !f.exclude_quick_hide;
                }
                a.save();
            }
            CMD_RENAME => {
                // 锁定围栏不可改名（show_rename 内部还会再拦一次）
                let locked = app::app().borrow().fence(fence_id).map(|f| f.locked).unwrap_or(true);
                if !locked {
                    show_rename(fence_id, 0);
                }
            }
            CMD_RULE => {
                show_rename(fence_id, 1);
            }
            CMD_COPY_COLOR => {
                let snap = app::app().borrow().fence(fence_id).map(|f| ClipColor {
                    color: f.color,
                    custom_color: f.custom_color,
                    hue_shift: f.hue_shift,
                    saturation: f.saturation,
                    brightness: f.brightness,
                    opacity: f.opacity,
                });
                if let Some(c) = snap {
                    if let Ok(mut g) = COLOR_CLIP.lock() {
                        *g = Some(c);
                    }
                }
            }
            CMD_PASTE_COLOR => {
                let clip = COLOR_CLIP.lock().ok().and_then(|g| *g);
                if let Some(c) = clip {
                    {
                        let mut a = app::app().borrow_mut();
                        if let Some(f) = a.fence_mut(fence_id) {
                            f.color = c.color.min(PALETTE.len() - 1);
                            f.custom_color = c.custom_color;
                            f.hue_shift = c.hue_shift;
                            f.saturation = c.saturation;
                            f.brightness = c.brightness;
                            f.opacity = c.opacity.clamp(0.25, 1.0);
                        }
                        a.save();
                    }
                    refresh_by_id(fence_id);
                    crate::dock::flush();
                }
            }
            CMD_EDIT_COLOR => {
                pick_fence_color(hwnd, fence_id);
            }
            c if c >= CMD_TITLE_POS_BASE && c < CMD_TITLE_POS_BASE + TITLE_POS_ORDER.len() => {
                let pos = TITLE_POS_ORDER[c - CMD_TITLE_POS_BASE];
                {
                    let mut a = app::app().borrow_mut();
                    if let Some(f) = a.fence_mut(fence_id) {
                        f.title_pos = pos;
                    }
                    a.save();
                }
                // 标题栏换边后内容区起点跟着变：裁剪区与面板帧一起刷新
                update_icon_clipping();
                refresh_by_id(fence_id);
                crate::dock::flush();
            }
            c if c >= CMD_OPACITY_BASE && c < CMD_OPACITY_BASE + OPACITY_PRESETS.len() => {
                let opacity = OPACITY_PRESETS[c - CMD_OPACITY_BASE].0;
                {
                    let mut a = app::app().borrow_mut();
                    if let Some(f) = a.fence_mut(fence_id) {
                        f.opacity = opacity;
                    }
                    a.save();
                }
                refresh_by_id(fence_id);
                crate::dock::flush();
            }
            CMD_OPACITY_UP | CMD_OPACITY_DOWN => {
                let delta = if cmd == CMD_OPACITY_UP { 0.08 } else { -0.08 };
                {
                    let mut a = app::app().borrow_mut();
                    if let Some(f) = a.fence_mut(fence_id) {
                        f.opacity = (f.opacity + delta).clamp(0.25, 1.0);
                    }
                    a.save();
                }
                refresh_by_id(fence_id);
                crate::dock::flush();
            }
            c if c >= CMD_SPACING_BASE && c < CMD_SPACING_BASE + SPACING_PRESETS.len() => {
                let scale = SPACING_PRESETS[c - CMD_SPACING_BASE].0;
                {
                    let mut a = app::app().borrow_mut();
                    if let Some(f) = a.fence_mut(fence_id) {
                        f.spacing_scale = scale;
                    }
                    a.save();
                }
                // 格子步进变化 → 图标要按新格子重新落位，面板也要按新步进重绘
                sync_and_redraw(false, None);
                update_icon_clipping();
                refresh_by_id(fence_id);
                crate::dock::flush();
            }
            c if c >= CMD_SORT_BASE && c < CMD_SORT_BASE + SortMode::ALL.len() => {
                let mode = SortMode::ALL[c - CMD_SORT_BASE];
                {
                    let mut a = app::app().borrow_mut();
                    // set_sort_mode 立即按新方式重排 icons（元数据取不到的系统图标排最后）
                    let _ = a.set_sort_mode(fence_id, mode);
                    a.save();
                }
                sync_and_redraw(false, None);
                refresh_by_id(fence_id);
                crate::dock::flush();
            }
            c if c >= CMD_COLOR_BASE && c < CMD_COLOR_BASE + PALETTE.len() => {
                let idx = c - CMD_COLOR_BASE;
                {
                    let mut a = app::app().borrow_mut();
                    if let Some(f) = a.fence_mut(fence_id) {
                        f.color = idx;
                    }
                    a.save();
                }
                refresh_by_id(fence_id);
            }
            CMD_AUTOSTART => {
                let now = autostart_enabled();
                match set_autostart(!now) {
                    Ok(()) => log_info!(
                        "开机自启已{}",
                        if now { "关闭" } else { "开启" }
                    ),
                    Err(e) => log_error!("设置开机自启失败: {e:#}"),
                }
            }
            CMD_TOGGLE_ICONS => {
                toggle_icons();
            }
            CMD_ARRANGE => {
                sync_and_redraw(false, None);
            }
            CMD_RESTORE => {
                {
                    let mut a = app::app().borrow_mut();
                    a.restore_desktop();
                }
                log_info!("已还原桌面图标到接管前的位置");
                // 归属清空后图标裁剪 / 归属集合立刻重算并重绘，否则面板还会把刚还原的图标盖一阵子
                update_icon_clipping();
                let ids: Vec<u32> = { app::app().borrow().cfg.fences.iter().map(|f| f.id).collect() };
                for id in ids {
                    refresh_by_id(id);
                }
                crate::dock::flush();
            }
            CMD_DELETE => {
                // 锁定围栏不可删除（菜单项已灰显，这里再兜底）
                let locked = app::app().borrow().fence(fence_id).map(|f| f.locked).unwrap_or(false);
                if locked {
                    return;
                }
                // 删除标签组成员后：若组内只剩 1 个（或 0 个）则整组拆掉；其余成员需要刷新
                // （激活成员被删时激活回退到首个成员；原非激活成员可能需恢复显示）
                let leftover: Vec<u32> = {
                    let mut a = app::app().borrow_mut();
                    let group = a.fence(fence_id).map(|f| f.tab_group).unwrap_or(0);
                    a.cfg.fences.retain(|f| f.id != fence_id);
                    a.hwnds.remove(&fence_id);
                    a.frames.remove(&fence_id);
                    a.rollup_anims.remove(&fence_id);
                    a.reflows.remove(&fence_id);
                    let rem: Vec<u32> = if group != 0 {
                        a.cfg.fences.iter().filter(|f| f.tab_group == group).map(|f| f.id).collect()
                    } else {
                        Vec::new()
                    };
                    if group != 0 && rem.len() < 2 {
                        for f in &mut a.cfg.fences {
                            if f.tab_group == group {
                                f.tab_group = 0;
                            }
                        }
                        a.tab_active.remove(&group);
                    }
                    a.prune_tab_active();
                    refresh_locked_flag(&a.cfg.fences);
                    a.save();
                    rem
                };
                let _ = DestroyWindow(hwnd);
                // 撤掉这个围栏的面板帧 / 合成帧 / 底图缓存，避免删围栏持续占内存
                crate::platform::forget_fence(fence_id);
                // 撤掉这个围栏的面板绘制，并重算裁剪区，避免那块桌面留下残影 / 图标被永久挖掉
                crate::dock::remove_panel(fence_id);
                update_icon_clipping();
                if !leftover.is_empty() {
                    for id in &leftover {
                        refresh_by_id(*id);
                    }
                    ensure_mounted_zorder();
                    // 拆组后恢复独立显示的成员需要把图标从屏幕外摆回 / 新激活成员图标归位
                    sync_and_redraw(false, None);
                }
                crate::dock::flush();
                // 删除最后一个围栏后继续运行（托盘 + 钩子还在，可继续右键拖框新建）
            }
            CMD_UNGROUP_TABS => {
                // 取消标签组：整组退回普通围栏（tab_group = 0、清激活记录、几何保留）
                let members = {
                    let mut a = app::app().borrow_mut();
                    a.ungroup_tabs(fence_id)
                };
                if members.is_empty() {
                    return;
                }
                for id in &members {
                    refresh_by_id(*id);
                }
                ensure_mounted_zorder();
                update_icon_clipping();
                // 原非激活成员的图标从屏幕外摆回各自围栏格子
                sync_and_redraw(false, None);
                crate::dock::flush();
            }
            CMD_CONFIG_CORRAL | CMD_SETTINGS => {
                open_settings();
            }
            CMD_PORTAL_BIND => {
                let _ = crate::platform::bind_dialog(fence_id);
            }
            CMD_PORTAL_MENU => {
                crate::platform::portal_context_menu(fence_id);
            }
            CMD_PORTAL_UNBIND => {
                crate::platform::unbind(fence_id);
            }
            c if c >= CMD_PAGE_BASE && c < CMD_PAGE_BASE + 16 => {
                // 桌面页切换（托盘 / 桌面菜单）
                let idx = c - CMD_PAGE_BASE;
                let pid = app::app().try_borrow().ok().and_then(|a| a.page_list().get(idx).map(|(id, _)| *id));
                if let Some(pid) = pid {
                    switch_active_page(pid);
                }
            }
            c if c >= CMD_MOVE_PAGE_BASE && c < CMD_MOVE_PAGE_BASE + 16 => {
                // 围栏右键「移动到页面」：改归属页并立即刷新显隐 / 裁剪
                let idx = c - CMD_MOVE_PAGE_BASE;
                let pid = app::app().try_borrow().ok().and_then(|a| a.page_list().get(idx).map(|(id, _)| *id));
                let Some(pid) = pid else { return };
                // 记录迁移前同组成员：若移页导致拆组，原非激活成员也要恢复显示并搬回图标
                let (moved, affected): (bool, Vec<u32>) = {
                    let mut a = app::app().borrow_mut();
                    let group = a.fence(fence_id).map(|f| f.tab_group).unwrap_or(0);
                    let former: Vec<u32> = if group != 0 {
                        a.cfg
                            .fences
                            .iter()
                            .filter(|f| f.tab_group == group || f.id == fence_id)
                            .map(|f| f.id)
                            .collect()
                    } else {
                        vec![fence_id]
                    };
                    let moved = a.assign_fence_page(fence_id, pid);
                    (moved, former)
                };
                if moved {
                    for id in &affected {
                        if app::app().borrow().fence(*id).is_some() {
                            refresh_by_id(*id);
                        }
                    }
                    ensure_mounted_zorder();
                    update_icon_clipping();
                    // 可能发生拆组（同组跨页）：原非激活成员图标从屏幕外摆回各自围栏格子
                    let split = affected.len() > 1;
                    let still_grouped = app::app()
                        .borrow()
                        .fence(fence_id)
                        .map(|f| f.tab_group != 0)
                        .unwrap_or(false);
                    if split && !still_grouped {
                        sync_and_redraw(false, None);
                    }
                    crate::dock::flush();
                    crate::platform::sync_portals();
                }
            }
            CMD_EXIT => {
                exit_app();
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- 窗口自身的鼠标处理（无桌面连接时的回退路径）
