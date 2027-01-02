use super::*;
use anyhow::{Context, Result};
use std::path::PathBuf;

/// 配置损坏时尽量保留原文件：复制为 `config.json.corrupt-<unix秒>`，返回备份路径
fn backup_corrupt(path: &PathBuf) -> Option<PathBuf> {
    if !path.exists() {
        return None;
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = path.with_extension(format!("json.corrupt-{ts}"));
    std::fs::copy(path, &backup).ok().map(|_| backup)
}

impl Config {
    pub fn default_path() -> PathBuf {
        crate::paths::config_file()
    }

    pub fn load(path: &PathBuf) -> Config {
        let mut cfg = match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Config>(&text) {
                Ok(c) => c,
                Err(e) => {
                    // 解析失败时先留一份损坏备份再退回默认配置，避免下次保存把用户原有布局彻底覆盖掉
                    let backup = backup_corrupt(path);
                    match backup {
                        Some(b) => log_warn!("配置解析失败 ({e})，已备份到 {} 并改用默认配置", b.display()),
                        None => log_warn!("配置解析失败 ({e})，改用默认配置"),
                    }
                    Config::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => {
                log_warn!("读取配置失败 ({e})，改用默认配置");
                Config::default()
            }
        };
        // v3 → v4：退出时不再自动还原桌面图标位置，
        // 老配置里留下的 true 会在下次保存时永久改掉；用户仍可用菜单手动还原。
        if cfg.version < 4 {
            cfg.restore_on_exit = false;
        }
        cfg.sanitize();
        cfg
    }

    pub fn save(&self, path: &PathBuf) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
        }
        // 复用线程局部序列化缓冲，避免每次保存都新分配一份 JSON 字符串（松手/归属变化时会频繁落盘）
        thread_local! {
            static SAVE_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        SAVE_BUF.with(|cell| -> Result<()> {
            let mut text = cell.borrow_mut();
            text.clear();
            serde_json::to_writer_pretty(&mut *text, self)?;
            // 先写临时文件再改名替换：直接覆盖写盘时中途崩溃/断电会把 config.json 截成半截 JSON，
            // 下次启动解析失败就退回默认配置，所有围栏布局一起丢失
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, &*text)
                .with_context(|| format!("写入配置失败: {}", tmp.display()))?;
            if std::fs::rename(&tmp, path).is_err() {
                let _ = std::fs::remove_file(&tmp);
                std::fs::write(path, &*text)
                    .with_context(|| format!("写入配置失败: {}", path.display()))?;
            }
            Ok(())
        })
    }

    /// 首次运行：不预设示例围栏、不自动分组，桌面保持原样；
    /// 由用户自己用鼠标右键拖框创建分区
    pub fn first_run(_screen_w: i32, _screen_h: i32) -> Config {
        Config::default()
    }

    pub fn next_id(&self) -> u32 {
        self.fences.iter().map(|f| f.id).max().unwrap_or(0) + 1
    }
}
