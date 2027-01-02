//! 更新安装启动动作。

use super::*;

/// 拉起下载好的安装包做静默安装（`--silent`）：安装器会先优雅退出 Corral、替换文件、
/// 恢复快捷方式与自启动，再自动启动新版本（见 installer/src/main.rs 静默分支）。
pub(in crate::platform::settings) fn launch_silent_installer(path: &str) -> Result<(), String> {
    shell_runas(path, Some("--silent"), windows::Win32::UI::WindowsAndMessaging::SW_HIDE.0)
}
