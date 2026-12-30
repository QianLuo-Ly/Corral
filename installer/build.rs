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

/// VERSIONINFO 资源：让 UAC 授权对话框显示「Corral Setup」与签名发布者，而不是裸 exe 文件名。
fn version_info(version: &str) -> String {
    let parts: Vec<u16> = version.split('.').filter_map(|p| p.parse().ok()).collect();
    let get = |i: usize| parts.get(i).copied().unwrap_or(0);
    let v4 = format!("{},{},{},{}", get(0), get(1), get(2), get(3));
    format!(
        "1 VERSIONINFO\nFILEVERSION {v4}\nPRODUCTVERSION {v4}\nFILEFLAGSMASK 0x3fL\nFILEFLAGS 0x0L\n\
         FILEOS 0x40004L\nFILETYPE 0x1L\nFILESUBTYPE 0x0L\nBEGIN\n\
           BLOCK \"StringFileInfo\"\n  BEGIN\n    BLOCK \"040904b0\"\n    BEGIN\n\
               VALUE \"CompanyName\", \"Corral\"\n\
               VALUE \"FileDescription\", \"Corral Setup\"\n\
               VALUE \"FileVersion\", \"{version}\"\n\
               VALUE \"InternalName\", \"corral-setup\"\n\
               VALUE \"OriginalFilename\", \"Corral-Setup.exe\"\n\
               VALUE \"ProductName\", \"Corral\"\n\
               VALUE \"ProductVersion\", \"{version}\"\n\
             END\n  END\n  BLOCK \"VarFileInfo\"\n  BEGIN\n    VALUE \"Translation\", 0x409, 1200\n  END\nEND\n"
    )
}

fn embed_icon(manifest_dir: &Path, version: &str) {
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
    // 清单直接作为 RT_MANIFEST 资源（类型 24，ID 1）编进 .res：link.exe 自动生成的默认清单是
    // asInvoker，与 requireAdministrator 合并会报 c1010001，所以链接时用 /MANIFEST:NO 关掉自动生成
    let manifest_str = manifest_dir
        .join("setup.manifest")
        .display()
        .to_string()
        .replace('\\', "/");
    let rc_text = format!(
        "1 ICON \"{ico_str}\"\n1 24 \"{manifest_str}\"\n{}",
        version_info(version)
    );
    if let Err(e) = std::fs::write(&rc_file, rc_text) {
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
fn corral_version(root: &Path) -> String {
    let path = root.join("..").join("VERSION");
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
        // 安装包清单（requireAdministrator）经 rc.exe 资源编入，系统在双击安装包 / 卸载程序时
        // 直接弹一次 UAC，整个进程以管理员身份运行（写 HKLM、注册稀疏包都无需中途再次提权）
        let manifest = root.join("setup.manifest");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg=/MANIFEST:NO");
        embed_icon(&root, &version);
    }
}
