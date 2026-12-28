//! 运行时数据目录（配置 / 日志 / 注入钩子缓存 / 更新下载）的统一解析。
//!
//! 默认把数据放在程序所在目录下的 `data` 子目录：安装到 D 盘就跟着落在 D 盘，
//! 整个安装目录可以整体搬走 / 备份；只有程序目录不可写（例如装进 `C:\Program Files`）
//! 时才回退原来的 `%APPDATA%` / `%LOCALAPPDATA%` 路径。环境变量 `CORRAL_DATA_DIR`
//! 可强制指定数据目录（排查、测试用）。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DATA_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
/// 旧版配置（`%APPDATA%\Corral\config.json`）只迁移一次
static CONFIG_MIGRATED: OnceLock<()> = OnceLock::new();

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn legacy_roaming() -> Option<PathBuf> {
    non_empty_env("APPDATA").map(|b| b.join("Corral"))
}

fn legacy_local() -> Option<PathBuf> {
    non_empty_env("LOCALAPPDATA").map(|b| b.join("Corral"))
}

/// 程序所在目录（取不到返回 None）
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn probe_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".write-test-{}", std::process::id()));
    if std::fs::write(&probe, b"").is_err() {
        return false;
    }
    let _ = std::fs::remove_file(&probe);
    true
}

fn portable_data_dir() -> Option<PathBuf> {
    let dir = exe_dir()?.join("data");
    probe_writable(&dir).then_some(dir)
}

/// 数据目录：`CORRAL_DATA_DIR` > `<程序目录>\data`（必须可写）> `None`（调用方回退旧路径）
pub(crate) fn data_dir() -> Option<&'static Path> {
    DATA_DIR
        .get_or_init(|| {
            if let Some(dir) = non_empty_env("CORRAL_DATA_DIR") {
                return Some(dir);
            }
            // 测试进程的 exe 在 target/debug/deps 下：不往构建目录落数据，走旧路径 / 环境变量
            if cfg!(test) {
                return None;
            }
            portable_data_dir()
        })
        .as_deref()
}

/// 配置文件：`<数据目录>\config.json`；没有可用数据目录时沿用 `%APPDATA%\Corral\config.json`
pub(crate) fn config_file() -> PathBuf {
    if let Some(dir) = data_dir() {
        let dst = dir.join("config.json");
        CONFIG_MIGRATED.get_or_init(|| {
            if let Some(src) = legacy_roaming().map(|d| d.join("config.json")) {
                migrate_config(&src, dir, &dst);
            }
        });
        return dst;
    }
    legacy_roaming()
        .map(|d| d.join("config.json"))
        .unwrap_or_else(|| PathBuf::from(".").join("Corral").join("config.json"))
}

/// 把旧位置（`%APPDATA%\Corral\config.json`）的配置复制到新数据目录：
/// 新位置已有配置就不动；旧文件原样保留，方便回退旧版本或手动清理。
fn migrate_config(src: &Path, data: &Path, dst: &Path) {
    if dst.exists() || !src.is_file() {
        return;
    }
    if std::fs::create_dir_all(data).is_err() {
        return;
    }
    let tmp = dst.with_extension("json.migrating");
    let ok = std::fs::copy(src, &tmp).is_ok()
        && std::fs::metadata(&tmp).map(|m| m.len() > 0).unwrap_or(false)
        && std::fs::rename(&tmp, dst).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// 日志目录：`<数据目录>\logs`；回退 `%LOCALAPPDATA%\Corral\logs`
pub(crate) fn logs_dir() -> PathBuf {
    if let Some(dir) = data_dir() {
        return dir.join("logs");
    }
    legacy_local()
        .map(|d| d.join("logs"))
        .unwrap_or_else(|| std::env::temp_dir().join("Corral").join("logs"))
}

/// 注入钩子缓存目录：`<数据目录>\dock`；回退 `%LOCALAPPDATA%\Corral\dock`
pub(crate) fn dock_dir() -> PathBuf {
    if let Some(dir) = data_dir() {
        return dir.join("dock");
    }
    legacy_local()
        .map(|d| d.join("dock"))
        .unwrap_or_else(|| std::env::temp_dir().join("CorralLocal").join("Corral").join("dock"))
}

/// 更新下载目录：`<数据目录>\updates`；回退 `%LOCALAPPDATA%\Corral\updates`
pub(crate) fn updates_dir() -> PathBuf {
    if let Some(dir) = data_dir() {
        return dir.join("updates");
    }
    legacy_local()
        .map(|d| d.join("updates"))
        .unwrap_or_else(|| std::env::temp_dir().join("Corral").join("updates"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("corral-paths-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn migrate_copies_legacy_config_once_and_keeps_old_file() {
        let root = tmp("migrate");
        let old_dir = root.join("appdata");
        let data = root.join("data");
        let src = old_dir.join("config.json");
        let dst = data.join("config.json");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(&src, "{\"version\":5}").unwrap();

        migrate_config(&src, &data, &dst);
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "{\"version\":5}");
        assert!(src.exists(), "旧配置应保留，方便回退");
        assert!(!data.join("config.json.migrating").exists());

        // 新位置已有配置：不再被旧文件覆盖
        std::fs::write(&dst, "{\"version\":5,\"new\":true}").unwrap();
        std::fs::write(&src, "{\"version\":5,\"stale\":true}").unwrap();
        migrate_config(&src, &data, &dst);
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "{\"version\":5,\"new\":true}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrate_ignores_missing_legacy_config() {
        let root = tmp("missing");
        let data = root.join("data");
        let dst = data.join("config.json");
        migrate_config(&root.join("nope.json"), &data, &dst);
        assert!(!dst.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
