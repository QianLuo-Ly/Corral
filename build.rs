use std::path::{Path, PathBuf};
use std::process::Command;

/// 找 Windows SDK 的 rc.exe：先看环境变量 RC，再扫 Windows Kits 里最高的版本。
fn find_rc() -> Option<PathBuf> {
    if let Ok(rc) = std::env::var("RC") {
        let p = PathBuf::from(rc);
        if p.exists() {
            return Some(p);
        }
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(kits)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions
        .into_iter()
        .rev()
        .map(|v| v.join("x64").join("rc.exe"))
        .find(|p| p.exists())
}

/// VERSIONINFO 资源：让 UAC 授权对话框与任务管理器显示应用名（而不是裸 exe 文件名）。
fn version_info(desc: &str, internal: &str, original: &str, version: &str) -> String {
    let parts: Vec<u16> = version.split('.').filter_map(|p| p.parse().ok()).collect();
    let get = |i: usize| parts.get(i).copied().unwrap_or(0);
    let v4 = format!("{},{},{},{}", get(0), get(1), get(2), get(3));
    format!(
        "1 VERSIONINFO\nFILEVERSION {v4}\nPRODUCTVERSION {v4}\nFILEFLAGSMASK 0x3fL\nFILEFLAGS 0x0L\n\
         FILEOS 0x40004L\nFILETYPE 0x1L\nFILESUBTYPE 0x0L\nBEGIN\n\
           BLOCK \"StringFileInfo\"\n  BEGIN\n    BLOCK \"040904b0\"\n    BEGIN\n\
               VALUE \"CompanyName\", \"Corral\"\n\
               VALUE \"FileDescription\", \"{desc}\"\n\
               VALUE \"FileVersion\", \"{version}\"\n\
               VALUE \"InternalName\", \"{internal}\"\n\
               VALUE \"OriginalFilename\", \"{original}\"\n\
               VALUE \"ProductName\", \"Corral\"\n\
               VALUE \"ProductVersion\", \"{version}\"\n\
             END\n  END\n  BLOCK \"VarFileInfo\"\n  BEGIN\n    VALUE \"Translation\", 0x409, 1200\n  END\nEND\n"
    )
}

/// 把 assets/corral.ico 编成 .res 并交给链接器（图标资源 ID 1）。
/// 找不到 rc.exe 只警告不中断构建。
fn embed_icon(manifest_dir: &Path, version: &str) {
    let ico = manifest_dir.join("assets").join("corral.ico");
    if !ico.exists() {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=未找到 rc.exe，跳过 exe 图标资源");
        return;
    };
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_file = out_dir.join("corral_icon.rc");
    let res_file = out_dir.join("corral_icon.res");
    let ico_str = ico.display().to_string().replace('\\', "/");
    let rc_text = format!(
        "1 ICON \"{ico_str}\"\n{}",
        version_info("Corral", "corral", "corral.exe", version)
    );
    if let Err(e) = std::fs::write(&rc_file, rc_text) {
        println!("cargo:warning=写图标 rc 失败: {e}");
        return;
    }
    match Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
    {
        Ok(st) if st.success() => println!("cargo:rustc-link-arg={}", res_file.display()),
        other => println!("cargo:warning=rc.exe 编译图标资源失败: {other:?}"),
    }
}

/// 全局唯一版本号来源：根目录 VERSION 文件。
/// 所有运行时代码统一读 env!("CORRAL_VERSION")，打包脚本再把 Cargo.toml / 文档同步到同一值。
fn corral_version(root: &Path) -> String {
    let path = root.join("VERSION");
    println!("cargo:rerun-if-changed={}", path.display());
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读取版本号 {} 失败: {e}", path.display()));
    let v = text.trim();
    assert!(!v.is_empty(), "版本号文件 {} 不能为空", path.display());
    println!("cargo:rustc-env=CORRAL_VERSION={v}");
    v.to_string()
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let version = corral_version(&root);
    println!("cargo:rerun-if-changed=corral.manifest");
    println!("cargo:rerun-if-changed=assets/corral.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let manifest = root.join("corral.manifest");
        // 必须把 application manifest 嵌进 exe：没有 supportedOS 声明的进程会被系统按旧版兼容模式对待，
        // WS_EX_LAYERED 子窗口会被拒绝创建（ERROR_INVALID_HANDLE），桌面挂载直接失效。
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
        embed_icon(&root, &version);
    }
}
