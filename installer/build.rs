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

fn embed_icon(manifest_dir: &Path) {
    let ico = manifest_dir.join("..").join("assets").join("corral.ico");
    if !ico.exists() {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=未找到 rc.exe，跳过安装包 exe 图标资源");
        return;
    };
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_file = out_dir.join("setup_icon.rc");
    let res_file = out_dir.join("setup_icon.res");
    let ico_str = ico.display().to_string().replace('\\', "/");
    if let Err(e) = std::fs::write(&rc_file, format!("1 ICON \"{ico_str}\"\n")) {
        println!("cargo:warning=写安装包图标 rc 失败: {e}");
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
        other => println!("cargo:warning=rc.exe 编译安装包图标资源失败: {other:?}"),
    }
}

/// 和主程序共用根目录 VERSION 文件，保证安装器显示/写入的版本不会与主程序漂移。
fn corral_version(root: &Path) {
    let path = root.join("..").join("VERSION");
    println!("cargo:rerun-if-changed={}", path.display());
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读取版本号 {} 失败: {e}", path.display()));
    let v = text.trim();
    assert!(!v.is_empty(), "版本号文件 {} 不能为空", path.display());
    println!("cargo:rustc-env=CORRAL_VERSION={v}");
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    corral_version(&root);
    println!("cargo:rerun-if-changed=../assets/corral.ico");
    for name in ["corral.exe", "corral_dock.dll"] {
        let payload = Path::new("payload").join(name);
        println!("cargo:rerun-if-changed={}", payload.display());
        if !payload.exists() {
            panic!(
                "缺少 {}：请先在项目根目录运行 package.ps1（会先构建主程序和钩子 DLL 再放进 payload/）",
                payload.display()
            );
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_icon(&root);
    }
}
