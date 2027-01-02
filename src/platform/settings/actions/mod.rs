//! 设置窗口交互动作：按域拆分为外观 / 行为开关 / 规则 / 布局 / 桌面页 / 门户 / 更新安装。
//! 所有修改立即落盘并刷新受影响的桌面围栏；`settings/mod.rs` 仍以 `actions::<fn>` 扁平路径调用。

use super::*;
use std::os::windows::process::CommandExt;

mod appearance;
mod behavior;
mod layouts;
mod pages;
mod portal;
mod rules;
mod updater;

pub(super) use appearance::*;
pub(super) use behavior::*;
pub(super) use layouts::*;
pub(super) use pages::*;
pub(super) use portal::*;
pub(super) use rules::*;
pub(super) use updater::*;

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
