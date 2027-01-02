//! 配置模型、持久化与合法性整理。
//!
//! - `model`    数据结构与常量（围栏 / 设置 / 规则 / 页 / 布局快照 / 枚举）
//! - `sanitize` 读写与导入前的强约束整理（几何钳制、ID 去重、归属唯一、组一致性）
//! - `io`       加载 / 保存（临时文件 + 改名）/ 默认路径
//! - `tests`    单测
//!
//! 对外路径保持 `crate::config::*`（由 `model` 重导出），子模块只是按职责分文件。

mod io;
mod model;
mod sanitize;

pub use model::*;

#[cfg(test)]
mod tests;
