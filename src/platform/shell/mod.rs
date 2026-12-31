//! 桌面外壳集成：托盘与消息循环、输入钩子、右键菜单、窗口流程、多显示器与页面 / 标签切换流程。

pub(super) mod attach;
pub(super) mod diag;
pub(super) mod hooks;
pub(super) mod menu;
pub mod monitors;
pub(super) mod mouse;
pub(super) mod pages;
pub(super) mod tabs;
pub(super) mod tray;
pub(super) mod window;
