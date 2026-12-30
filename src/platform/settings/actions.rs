//! 设置窗口交互动作：颜色 / 不透明度 / 卷折 / 行为开关 / 规则增删 / 打开配置目录。
//! 所有修改立即落盘并刷新受影响的桌面围栏。

use super::*;
use crate::config::{Rule, PALETTE};
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 以管理员身份启动安装包：安装包清单声明 requireAdministrator，普通权限进程必须用
/// ShellExecute 的 `runas` 动词打开，由系统弹一次 UAC（标题显示 Corral Setup、发布者为签名证书）。
/// 用户取消授权或系统拒绝启动时返回错误。
fn shell_runas(path: &str, params: Option<&str>, show: i32) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD;
    use windows::core::PCWSTR;
    let file = to_wide(path);
    let verb = to_wide("runas");
    let params_w = params.map(to_wide);
    let h = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            params_w
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            None,
            SHOW_WINDOW_CMD(show),
        )
    };
    if (h.0 as usize) <= 32 {
        Err(format!(
            "管理员授权未完成或安装程序无法启动（错误码 {}）",
            h.0 as usize
        ))
    } else {
        Ok(())
    }
}

/// 拉起下载好的安装包做静默安装（`--silent`）：安装器会先优雅退出 Corral、替换文件、
/// 恢复快捷方式与自启动，再自动启动新版本（见 installer/src/main.rs 静默分支）。
pub(super) fn launch_silent_installer(path: &str) -> Result<(), String> {
    shell_runas(path, Some("--silent"), windows::Win32::UI::WindowsAndMessaging::SW_HIDE.0)
}

fn refresh_list(ids: &[u32]) {
    for id in ids {
        unsafe { refresh_by_id(*id) };
    }
}

fn refresh_all() {
    let ids: Vec<u32> = match app::app().try_borrow() {
        Ok(a) => a.cfg.fences.iter().map(|f| f.id).collect(),
        Err(_) => return,
    };
    refresh_list(&ids);
}

/// 校验当前外观目标是否仍存在；返回 None 表示「全部围栏」
fn valid_target(st: &SettingsState) -> Option<u32> {
    let target = st.personal_target?;
    match app::app().try_borrow() {
        Ok(a) if a.fence(target).is_some() => Some(target),
        _ => None,
    }
}

pub(super) fn apply_color(st: &mut SettingsState, idx: usize) {
    let idx = idx.min(PALETTE.len() - 1);
    let target = valid_target(st);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id) {
                    f.color = idx;
                    // 点选预设色块 = 回到预设颜色，清掉自定义色覆盖
                    f.custom_color = None;
                    refresh.push(id);
                }
            }
            None => {
                st.personal_target = None;
                a.cfg.settings.default_color = idx;
                for f in &mut a.cfg.fences {
                    f.color = idx;
                    f.custom_color = None;
                    refresh.push(f.id);
                }
            }
        }
        a.save();
    }
    refresh_list(&refresh);
}

/// 外观 HSV 调整字段
#[derive(Clone, Copy, PartialEq, Eq)]
enum HsvField {
    Hue,
    Saturation,
    Brightness,
}

/// 把色相 / 饱和度 / 亮度写到目标围栏（全部围栏时逐个写），仅在值变化时刷新，
/// 与不透明度滑杆一样：拖动过程只改内存，松手由设置窗口统一落盘。
fn apply_hsv(st: &mut SettingsState, field: HsvField, value: f32) {
    let target = valid_target(st);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        let set_one = |f: &mut crate::config::FenceConfig, refresh: &mut Vec<u32>| {
            let changed = match field {
                HsvField::Hue => {
                    let v = value.clamp(-180.0, 180.0);
                    if (f.hue_shift - v).abs() > 1e-4 {
                        f.hue_shift = v;
                        true
                    } else {
                        false
                    }
                }
                HsvField::Saturation => {
                    // 配置 sanitize 会把 <= 0 的饱和度重置为 1：下限留 0.001（视觉仍是灰阶）
                    let v = value.clamp(0.001, 2.0);
                    if (f.saturation - v).abs() > 1e-4 {
                        f.saturation = v;
                        true
                    } else {
                        false
                    }
                }
                HsvField::Brightness => {
                    let v = value.clamp(0.001, 2.0);
                    if (f.brightness - v).abs() > 1e-4 {
                        f.brightness = v;
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                refresh.push(f.id);
            }
        };
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id) {
                    set_one(f, &mut refresh);
                }
            }
            None => {
                st.personal_target = None;
                for f in &mut a.cfg.fences {
                    set_one(f, &mut refresh);
                }
            }
        }
    }
    if refresh.is_empty() {
        return;
    }
    refresh_list(&refresh);
}

pub(super) fn apply_hue(st: &mut SettingsState, deg: i32) {
    apply_hsv(st, HsvField::Hue, deg.clamp(-180, 180) as f32);
}

pub(super) fn apply_saturation_pct(st: &mut SettingsState, pct: i32) {
    apply_hsv(st, HsvField::Saturation, pct.clamp(0, 200) as f32 / 100.0);
}

pub(super) fn apply_brightness_pct(st: &mut SettingsState, pct: i32) {
    apply_hsv(st, HsvField::Brightness, pct.clamp(0, 200) as f32 / 100.0);
}

/// 写入自定义背景色（全部围栏时逐个写；配置没有默认 custom_color 字段）
pub(super) fn apply_custom_color(st: &mut SettingsState, rgb: [u8; 3]) {
    let target = valid_target(st);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id) {
                    f.custom_color = Some(rgb);
                    refresh.push(id);
                }
            }
            None => {
                st.personal_target = None;
                for f in &mut a.cfg.fences {
                    f.custom_color = Some(rgb);
                    refresh.push(f.id);
                }
            }
        }
        a.save();
    }
    refresh_list(&refresh);
}

/// 清除自定义颜色，恢复预设调色板颜色
pub(super) fn reset_custom_color(st: &mut SettingsState) {
    let target = valid_target(st);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id)
                    && f.custom_color.take().is_some() {
                        refresh.push(id);
                    }
            }
            None => {
                st.personal_target = None;
                for f in &mut a.cfg.fences {
                    if f.custom_color.take().is_some() {
                        refresh.push(f.id);
                    }
                }
            }
        }
        a.save();
    }
    refresh_list(&refresh);
}

/// 弹出 Win32 系统取色对话框（ChooseColorW），选中后写入目标围栏的 custom_color
fn pick_custom_color(hwnd: HWND, st: &mut SettingsState) {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::Controls::Dialogs::{
        CC_ANYCOLOR, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, CHOOSECOLOR_FLAGS, ChooseColorW,
    };
    // 初始颜色 = 当前目标围栏的有效底色（没有围栏时用默认色）
    let initial = match valid_target(st) {
        Some(id) => app::app()
            .try_borrow()
            .ok()
            .and_then(|a| a.fence(id).map(crate::app::appearance::effective_base))
            .unwrap_or(PALETTE[0].1),
        None => app::app()
            .try_borrow()
            .ok()
            .and_then(|a| a.cfg.fences.first().map(crate::app::appearance::effective_base))
            .unwrap_or(PALETTE[0].1),
    };
    let mut custom = [COLORREF(0); 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: COLORREF(
            initial[0] as u32 | ((initial[1] as u32) << 8) | ((initial[2] as u32) << 16),
        ),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CHOOSECOLOR_FLAGS(CC_RGBINIT.0 | CC_FULLOPEN.0 | CC_ANYCOLOR.0),
        ..Default::default()
    };
    let ok = unsafe { ChooseColorW(&mut cc).as_bool() };
    if !ok {
        return;
    }
    let c = cc.rgbResult.0;
    let rgb = [(c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8];
    apply_custom_color(st, rgb);
}

pub(super) fn apply_opacity_pct(st: &mut SettingsState, pct: i32) {
    let target = valid_target(st);
    let opacity = (pct.clamp(25, 100) as f32 / 100.0).clamp(0.25, 1.0);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id) {
                    // 鼠标在同一档位内小幅移动会重复算出一样的值：没变化就别重刷面板
                    if (f.opacity - opacity).abs() > 1e-6 {
                        f.opacity = opacity;
                        refresh.push(id);
                    }
                }
            }
            None => {
                st.personal_target = None;
                if (a.cfg.settings.default_opacity - opacity).abs() > 1e-6 {
                    a.cfg.settings.default_opacity = opacity;
                }
                for f in &mut a.cfg.fences {
                    if (f.opacity - opacity).abs() > 1e-6 {
                        f.opacity = opacity;
                        refresh.push(f.id);
                    }
                }
            }
        }
        // 拖滑杆期间每个鼠标移动都会调到这里：只改内存不落盘，松手时由设置窗口统一保存，
        // 避免一次拖动写出几十次完整 JSON + 临时文件改名
    }
    if refresh.is_empty() {
        return;
    }
    refresh_list(&refresh);
}

pub(super) fn apply_theme(hwnd: HWND, st: &mut SettingsState, mode: crate::config::ThemeMode) {
    {
        let mut a = app::app().borrow_mut();
        if a.cfg.settings.theme != mode {
            a.cfg.settings.theme = mode;
            a.save();
        }
    }
    st.theme = paint::resolve_theme();
    unsafe { apply_window_theme(hwnd) };
}

pub(super) fn apply_hover_pad(_st: &mut SettingsState, pad: i32) {
    let pad = pad.clamp(0, 40);
    let mut a = app::app().borrow_mut();
    if a.cfg.settings.rollup_hover_pad != pad {
        // 同上：拖动过程只改内存，松手时统一落盘
        a.cfg.settings.rollup_hover_pad = pad;
    }
}

pub(super) fn toggle_setting(_hwnd: HWND, st: &mut SettingsState, id: ToggleId) {
    let _ = st;
    match id {
        ToggleId::RollupEnabled => {
            let now = {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.rollup_enabled = !a.cfg.settings.rollup_enabled;
                a.save();
                a.cfg.settings.rollup_enabled
            };
            let changed = {
                let mut a = app::app().borrow_mut();
                let hovered = if now { ROLLUP_OPEN.load(Ordering::Relaxed) } else { 0 };
                a.refresh_rollup(hovered)
            };
            unsafe { update_icon_clipping() };
            if !changed.is_empty() {
                unsafe { ensure_rollup_timer() };
            }
            for (fid, _) in &changed {
                unsafe { refresh_by_id(*fid) };
            }
            crate::dock::flush();
        }
        ToggleId::SnapEnabled => {
            let mut a = app::app().borrow_mut();
            a.cfg.settings.snap_enabled = !a.cfg.settings.snap_enabled;
            a.save();
        }
        ToggleId::DblclickHide => {
            let mut a = app::app().borrow_mut();
            a.cfg.settings.dblclick_hide_icons = !a.cfg.settings.dblclick_hide_icons;
            a.save();
        }
        ToggleId::PeekEnabled => {
            let now = {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.peek_enabled = !a.cfg.settings.peek_enabled;
                a.save();
                a.cfg.settings.peek_enabled
            };
            // 关闭 Peek 时立即收起正在显示的浮空预览（不等下一次鼠标移动自愈）
            if !now {
                unsafe { crate::platform::peek::set_peek_showing(false) };
            }
        }
        ToggleId::Autostart => {
            // 开机自启写当前用户的登录时计划任务（与托盘菜单同一套 API）
            let want = !autostart_enabled();
            match set_autostart(want) {
                Ok(()) => log_info!("开机自启动已{}", if want { "开启" } else { "关闭" }),
                Err(e) => log_error!("设置开机自启动失败: {e}"),
            }
        }
        ToggleId::RestoreOnExit => {
            let mut a = app::app().borrow_mut();
            a.cfg.restore_on_exit = !a.cfg.restore_on_exit;
            a.save();
        }
        ToggleId::IconTinting => {
            {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.icon_tinting = !a.cfg.settings.icon_tinting;
                a.save();
            }
            // 着色底板画在面板主体里：立即刷新所有围栏让新缓存键生效
            refresh_all();
        }
        ToggleId::Chameleon => {
            {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.chameleon = !a.cfg.settings.chameleon;
                a.save();
            }
            refresh_all();
        }
        ToggleId::Mica => {
            {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.mica = !a.cfg.settings.mica;
                a.save();
            }
            refresh_all();
        }
        ToggleId::HideShortcutArrows => {
            let now = {
                let mut a = app::app().borrow_mut();
                a.cfg.settings.hide_shortcut_arrows = !a.cfg.settings.hide_shortcut_arrows;
                a.save();
                a.cfg.settings.hide_shortcut_arrows
            };
            // 钩子立刻按新开关过滤 / 放行图标通知里的箭头 overlay 位，再整面重画一遍让图标更新
            crate::dock::set_hide_arrows(now);
            let _ = crate::dock::request_redraw(crate::dock::Dirty::Full);
        }
    }
}

pub(super) fn delete_rule(_st: &mut SettingsState, idx: usize) {
    let mut a = app::app().borrow_mut();
    if idx < a.cfg.rules.len() {
        a.cfg.rules.remove(idx);
        a.save();
    }
}

pub(super) fn add_rule_from_edit(hwnd: HWND, st: &mut SettingsState) {
    if st.rule_edit == 0 {
        return;
    }
    let text = unsafe { read_edit_text(hwnd_from(st.rule_edit)) };
    add_rule(hwnd, st, &text);
}

pub(super) fn add_rule(hwnd: HWND, st: &mut SettingsState, pattern: &str) {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return;
    }
    let Some(fence_id) = st.rule_fence.or_else(|| app::app().try_borrow().ok().and_then(|a| a.cfg.fences.first().map(|f| f.id))) else {
        return;
    };
    let mut added = false;
    {
        let mut a = app::app().borrow_mut();
        if a.fence(fence_id).is_none() {
            return;
        }
        let exists = a
            .cfg
            .rules
            .iter()
            .any(|r| r.fence_id == fence_id && r.pattern.eq_ignore_ascii_case(pattern));
        if !exists {
            a.cfg.rules.push(Rule { fence_id, pattern: pattern.to_string() });
            added = true;
        }
        // 立即把当前未归属、且命中规则的图标归入对应围栏（整批复用同一个 RuleCtx，桌面元数据只扫一次）
        let names: Vec<String> = a.icon_screen.iter().map(|(n, _, _)| n.clone()).collect();
        let mut ctx = crate::app::rules::RuleCtx::new();
        let mut assignments: Vec<(usize, String)> = Vec::new();
        for name in names {
            let owned = a.cfg.fences.iter().any(|f| f.icons.iter().any(|n| n == &name));
            if owned {
                continue;
            }
            if let Some(idx) = a.rule_target_ctx(&name, &mut ctx) {
                assignments.push((idx, name));
            }
        }
        let mut changed = added;
        for (idx, name) in assignments {
            if let Some(f) = a.cfg.fences.get_mut(idx)
                && !f.icons.iter().any(|n| n == &name) {
                    f.icons.push(name);
                    changed = true;
                }
        }
        if changed {
            a.save();
        }
    }
    if st.rule_edit != 0 {
        unsafe { write_edit_text(hwnd_from(st.rule_edit), "") };
    }
    unsafe {
        sync_and_redraw(false, None);
        refresh_all();
        let _ = SetFocus(Some(hwnd_from(st.rule_edit)));
        let _ = hwnd;
    }
}

fn open_dir(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer.exe")
        .arg(path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn open_url(url: &str) {
    let url = url.trim();
    // 链接来自 Release 元数据或自定义更新清单：只允许 http(s)，禁止 file: / 自定义协议进系统外壳
    if !update::safe_browser_url(url) {
        log_warn!("拒绝打开非 http(s) 链接: {url}");
        return;
    }
    let _ = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub(super) fn press_button(hwnd: HWND, st: &mut SettingsState, b: ButtonId) {
    match b {
        ButtonId::AddRule => {
            if st.rule_edit != 0 {
                let text = unsafe { read_edit_text(hwnd_from(st.rule_edit)) };
                add_rule(hwnd, st, &text);
            }
        }
        ButtonId::CheckUpdate => {
            if matches!(st.update, UpdateStatus::Checking | UpdateStatus::Downloading { .. }) {
                return;
            }
            unsafe { persist_update_fields(st) };
            let (url, token) = app::app()
                .try_borrow()
                .map(|a| (a.cfg.settings.update_url.clone(), a.cfg.settings.github_token.clone()))
                .unwrap_or_default();
            if url.trim().is_empty() {
                st.update = UpdateStatus::Failed("更新源地址为空，请在「高级设置」中重新填写。".to_string());
                return;
            }
            st.update = UpdateStatus::Checking;
            update::spawn_check(hwnd, url, token);
        }
        ButtonId::ToggleUpdateAdvanced => {
            unsafe { persist_update_fields(st) };
            st.update_advanced = !st.update_advanced;
            unsafe {
                layout_edits(hwnd, st);
            }
        }
        ButtonId::UpdateNow | ButtonId::DownloadUpdate => {
            let auto = b == ButtonId::UpdateNow;
            let token = app::app()
                .try_borrow()
                .map(|a| a.cfg.settings.github_token.clone())
                .unwrap_or_default();
            let Some(update::Asset { name, size, api_url }) = (match &st.update {
                UpdateStatus::Available { asset: Some(a), .. } => Some(a.clone()),
                _ => None,
            }) else {
                return;
            };
            let version = match &st.update {
                UpdateStatus::Available { version, .. } => version.clone(),
                _ => String::new(),
            };
            st.update = UpdateStatus::Downloading { version: version.clone(), auto };
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            update::spawn_download(hwnd, api_url, name, size, token, version);
        }
        ButtonId::InstallNow => {
            let (version, path) = match &st.update {
                UpdateStatus::Downloaded { version, path } => (version.clone(), path.clone()),
                _ => return,
            };
            match launch_silent_installer(&path) {
                Ok(()) => {
                    log_info!("已启动静默安装程序：{path}");
                    st.update = UpdateStatus::Installing { version };
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                }
                Err(e) => {
                    st.update = UpdateStatus::Failed(format!("启动静默安装失败：{e}"));
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                }
            }
        }
        ButtonId::RunInstaller => {
            let path = match &st.update {
                UpdateStatus::Downloaded { path, .. } => path.clone(),
                _ => return,
            };
            match shell_runas(
                &path,
                None,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL.0,
            ) {
                Ok(()) => log_info!("已启动安装向导：{path}"),
                Err(e) => {
                    st.update = UpdateStatus::Failed(format!("启动安装程序失败：{e}"));
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                }
            }
        }
        ButtonId::OpenDownload => {
            let page_url = match &st.update {
                UpdateStatus::Available { page_url, .. } => page_url.clone(),
                _ => String::new(),
            };
            if page_url.trim().is_empty() {
                st.update = UpdateStatus::Failed("没有可打开的下载页地址（仓库未提供 Release 页面或清单 url 字段为空）。".to_string());
            } else {
                open_url(page_url.trim());
            }
        }
        ButtonId::OpenConfigDir => {
            let dir = app::app()
                .try_borrow()
                .ok()
                .and_then(|a| a.path.parent().map(|p| p.to_path_buf()));
            if let Some(d) = dir {
                let _ = std::fs::create_dir_all(&d);
                open_dir(&d);
            }
        }
        ButtonId::PickCustomColor => pick_custom_color(hwnd, st),
        ButtonId::ResetColor => reset_custom_color(st),
        ButtonId::NewFence => {
            // 复用托盘 / 桌面菜单的「新建围栏」流程：新建空围栏、建窗口、重绘并弹出标题命名框
            unsafe { exec_cmd(hwnd, 0, CMD_NEW, None) };
        }
        ButtonId::ToggleIcons => {
            // 与托盘菜单「隐藏 / 显示桌面图标」同一入口，进入 / 退出速隐
            unsafe { toggle_icons() };
        }
        ButtonId::ResetQuickHideHint => {
            let mut a = app::app().borrow_mut();
            if a.cfg.settings.quick_hide_hint_done {
                a.cfg.settings.quick_hide_hint_done = false;
                a.save();
            }
        }
    }
}

// ---------------------------------------------------------------- 门户 / 隐私（速隐排除）

/// Folder Portal：弹出文件夹选择对话框并绑定到指定围栏；完成后刷新设置窗口
pub(super) fn portal_bind(hwnd: HWND, fence_id: u32) {
    // bind_dialog 内部自行借 App 并弹模态文件夹对话框，调用期间不能持有任何 App 借用
    let bound = crate::platform::bind_dialog(fence_id);
    if bound {
        log_info!("已为围栏 #{fence_id} 绑定 Folder Portal");
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// Folder Portal：解除指定围栏的文件夹绑定
pub(super) fn portal_unbind(hwnd: HWND, fence_id: u32) {
    crate::platform::unbind(fence_id);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// 切换某围栏的「从速隐排除」：写 `exclude_quick_hide` 并落盘；
/// 若当前正处于速隐遮盖态（非 Peek 预览），立即走统一入口重算显隐。
pub(super) fn toggle_quick_hide_exclude(hwnd: HWND, fence_id: u32) {
    let covering = {
        let mut a = app::app().borrow_mut();
        let Some(f) = a.fence_mut(fence_id) else { return };
        f.exclude_quick_hide = !f.exclude_quick_hide;
        a.save();
        a.quick_hide_covering()
    };
    if covering {
        unsafe { apply_quick_hide_display() };
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

// ---------------------------------------------------------------- 布局管理（保存 / 应用 / 删除 / 导出导入）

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
pub(super) fn layout_save() {
    let mut a = app::app().borrow_mut();
    crate::app::profiles::save_current_layout(&mut a.cfg, unix_now());
    a.save();
}

/// 删除指定下标的布局
pub(super) fn layout_delete(idx: usize) {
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
pub(super) fn layout_apply(_hwnd: HWND, idx: usize) {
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
            a.frames.remove(&id);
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
        // 过滤器：双 0 结尾；每对是「显示文本 通配符 」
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
pub(super) fn layout_export(hwnd: HWND) {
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

// ---------------------------------------------------------------- 桌面页（切换 / 新建 / 删除 / 重命名）

/// 切换到指定页：走平台层完整切页流程（收尾交互、刷新窗口 / 面板 / 裁剪 / 门户），
/// 设置窗口保持打开并把编辑框内容刷新为新当前页的名称。
pub(super) fn page_switch(hwnd: HWND, st: &mut SettingsState, id: u32) {
    let ok = unsafe { switch_active_page(id) };
    if ok {
        st.page_edit_for = None;
        st.hover = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

/// 新建桌面页并立即切换过去（页数达上限时无操作）
pub(super) fn page_add(hwnd: HWND, st: &mut SettingsState) {
    let id = {
        let mut a = app::app().borrow_mut();
        a.add_page()
    };
    if id != 0 {
        unsafe {
            switch_active_page(id);
        }
        st.page_edit_for = None;
        st.hover = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

/// 删除当前页（默认页不可删）：该页围栏迁回默认页，并切回默认页刷新桌面
pub(super) fn page_delete(hwnd: HWND, st: &mut SettingsState) {
    let active = app::app().try_borrow().ok().map(|a| a.cfg.active_page).unwrap_or(0);
    let deleted = {
        let mut a = app::app().borrow_mut();
        a.delete_page(active)
    };
    if deleted {
        unsafe {
            switch_active_page(0);
        }
        st.page_edit_for = None;
        st.hover = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

/// 把编辑框里的名称应用到当前页
pub(super) fn page_rename(st: &mut SettingsState) {
    if st.page_edit == 0 {
        return;
    }
    let name = unsafe { read_edit_text(hwnd_from(st.page_edit)) };
    if name.is_empty() {
        return;
    }
    let active = app::app().try_borrow().ok().map(|a| a.cfg.active_page).unwrap_or(0);
    {
        let mut a = app::app().borrow_mut();
        a.rename_page(active, &name);
    }
    st.page_edit_for = Some(active);
}

/// 从 JSON 文件导入布局：同名覆盖、不同名追加，最多 32 条
pub(super) fn layout_import(hwnd: HWND) {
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
