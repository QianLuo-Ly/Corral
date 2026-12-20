#![windows_subsystem = "windows"]

mod ops;
mod ui;

use ops::{InstallOpts, Mode};
use std::path::PathBuf;

fn parse_args() -> (Mode, bool, Option<PathBuf>, bool, bool, bool, bool, bool) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let stem_is_uninstall = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().eq_ignore_ascii_case("uninstall")))
        .unwrap_or(false);
    let force_install = args.iter().any(|a| a == "--install");
    let mode = if args.iter().any(|a| a == "--uninstall") || (stem_is_uninstall && !force_install) {
        Mode::Uninstall
    } else {
        Mode::Install
    };
    let silent = args.iter().any(|a| a == "--silent" || a == "/S");
    let desktop = !args.iter().any(|a| a == "--no-desktop");
    let autostart = !args.iter().any(|a| a == "--no-autostart");
    let launch = !args.iter().any(|a| a == "--no-launch");
    let purge = args.iter().any(|a| a == "--purge-config");
    let mut dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--dir" {
            if let Some(v) = args.get(i + 1) {
                dir = Some(PathBuf::from(v));
                i += 1;
            }
        }
        i += 1;
    }
    (mode, silent, dir, desktop, autostart, launch, purge, force_install)
}

fn main() {
    let (mode, silent, dir, desktop, autostart, launch, purge, _) = parse_args();
    match mode {
        Mode::Install => {
            // 未显式指定 --dir：升级时沿用已安装目录，全新安装才用默认位置
            let dir = dir
                .or_else(ops::existing_install_dir)
                .unwrap_or_else(ops::default_install_dir);
            let opts = InstallOpts { dir, desktop, autostart, run: launch };
            if silent {
                let run = opts.run;
                let dir = opts.dir.clone();
                let code = match ops::perform_install(&opts) {
                    Ok(()) => {
                        // 静默安装（含一键更新）装完自动拉起新版本
                        if run {
                            ops::launch_corral(&dir);
                        }
                        0
                    }
                    Err(e) => {
                        eprintln!("[corral-setup] {e}");
                        1
                    }
                };
                std::process::exit(code);
            }
            ui::run(Mode::Install, opts, false);
        }
        Mode::Uninstall => {
            let opts = InstallOpts {
                dir: ops::current_install_dir(),
                desktop: false,
                autostart: false,
                run: false,
            };
            if silent {
                let code = match ops::perform_uninstall(purge) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("[corral-setup] {e}");
                        1
                    }
                };
                std::process::exit(code);
            }
            ui::run(Mode::Uninstall, opts, purge);
        }
    }
}
