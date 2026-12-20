//! 壁纸采样：挂载到桌面宿主（Progman）后分层窗口不可靠，只能画不透明的 GDI 子窗口。
//! 为了做出“半透明压在壁纸上”的效果，这里把当前壁纸按系统样式铺成屏幕大小，
//! 围栏渲染时裁出它背后那一块垫底，再叠上半透明背景。

use image::imageops::{self, FilterType};
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

/// 每次重建壁纸自增：下游的整屏模糊缓存、面板合成帧缓存都靠它判断是否需要重算
static WALL_GEN: AtomicU64 = AtomicU64::new(0);

/// 影响壁纸铺放结果的系统参数（样式 / 平铺 / 背景色）
type WallParams = (u32, bool, [u8; 3]);

pub struct Wallpaper {
    pub w: usize,
    pub h: usize,
    /// 虚拟屏原点（所有显示器并集左上角的全局屏幕坐标，副屏在左/上时可为负）。
    /// `data` 按虚拟屏尺寸生成，`at` / `blit_opaque` 接收的仍是全局屏幕坐标，内部减原点换算。
    pub ox: i32,
    pub oy: i32,
    /// 0x00RRGGBB，按虚拟屏局部坐标（0..w, 0..h）
    pub data: Vec<u32>,
    /// 最近一次 rebuild 的代次（只增不减），下游缓存键直接用它代替采样指纹
    pub generation: u64,
    source: String,
    stamp: Option<SystemTime>,
    params: WallParams,
}

fn spi_path() -> String {
    let mut buf = [0u16; 520];
    let r = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if r.is_err() {
        return String::new();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&buf[..len])
}

fn reg_str(subkey: &str, name: &str) -> Option<String> {
    let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey(subkey).ok()?;
    k.get_value::<String, _>(name)
        .ok()
        .or_else(|| k.get_value::<u32, _>(name).ok().map(|v| v.to_string()))
}

fn parse_color(s: &str) -> [u8; 3] {
    let mut v = [0u32; 3];
    let mut n = 0usize;
    for p in s.split_whitespace().filter_map(|p| p.parse::<u32>().ok()) {
        if n < 3 {
            v[n] = p.min(255);
            n += 1;
        }
    }
    if n >= 3 { [v[0] as u8, v[1] as u8, v[2] as u8] } else { [0, 0, 0] }
}

/// 当前系统壁纸铺放参数：样式（填充/适应/拉伸/平铺/居中）、是否平铺、背景色
fn current_params() -> WallParams {
    // 同一注册表子键一次打开取两个值，少一次句柄打开
    let (style, tile) = match RegKey::predef(HKEY_CURRENT_USER).open_subkey("Control Panel\\Desktop") {
        Ok(k) => {
            let style = k
                .get_value::<String, _>("WallpaperStyle")
                .ok()
                .or_else(|| k.get_value::<u32, _>("WallpaperStyle").ok().map(|v| v.to_string()))
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(10);
            let tile = k
                .get_value::<String, _>("TileWallpaper")
                .ok()
                .or_else(|| k.get_value::<u32, _>("TileWallpaper").ok().map(|v| v.to_string()))
                .map(|s| s.trim() == "1" || s == "2")
                .unwrap_or(false);
            (style, tile)
        }
        Err(_) => (10, false),
    };
    let bg = reg_str("Control Panel\\Colors", "Background")
        .map(|s| parse_color(&s))
        .unwrap_or([0, 0, 0]);
    (style, tile, bg)
}

fn solid(color: [u8; 3], sw: usize, sh: usize) -> Vec<u32> {
    let c = ((color[0] as u32) << 16) | ((color[1] as u32) << 8) | color[2] as u32;
    vec![c; sw * sh]
}

fn paste(dst: &mut [u32], dw: usize, dh: usize, src: &image::RgbaImage, dx: i32, dy: i32) {
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    for y in 0..sh {
        let ty = dy + y;
        if ty < 0 || ty >= dh as i32 {
            continue;
        }
        for x in 0..sw {
            let tx = dx + x;
            if tx < 0 || tx >= dw as i32 {
                continue;
            }
            let p = src.get_pixel(x as u32, y as u32);
            dst[ty as usize * dw + tx as usize] =
                ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | (p[2] as u32);
        }
    }
}

fn build_screen(path: &str, style: u32, tile: bool, bg: [u8; 3], sw: usize, sh: usize) -> anyhow::Result<Vec<u32>> {
    let img = image::open(path)?.to_rgba8();
    let (iw, ih) = (img.width() as usize, img.height() as usize);
    let mut out = solid(bg, sw, sh);
    if tile {
        let mut y = 0i32;
        while y < sh as i32 {
            let mut x = 0i32;
            while x < sw as i32 {
                paste(&mut out, sw, sh, &img, x, y);
                x += iw as i32;
            }
            y += ih as i32;
        }
        return Ok(out);
    }
    match style {
        2 => {
            // 拉伸
            let r = imageops::resize(&img, sw as u32, sh as u32, FilterType::CatmullRom);
            for (i, p) in r.pixels().enumerate() {
                out[i] = ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | (p[2] as u32);
            }
        }
        0 | 1 => {
            // 居中
            paste(&mut out, sw, sh, &img, (sw as i32 - iw as i32) / 2, (sh as i32 - ih as i32) / 2);
        }
        6 => {
            // 适应
            let scale = (sw as f32 / iw as f32).min(sh as f32 / ih as f32);
            let nw = (iw as f32 * scale).round().max(1.0) as u32;
            let nh = (ih as f32 * scale).round().max(1.0) as u32;
            let r = imageops::resize(&img, nw, nh, FilterType::CatmullRom);
            paste(&mut out, sw, sh, &r, (sw as i32 - nw as i32) / 2, (sh as i32 - nh as i32) / 2);
        }
        _ => {
            // 10 填充 / 22 跨屏 / 未知：按填充处理
            let scale = (sw as f32 / iw as f32).max(sh as f32 / ih as f32);
            let nw = (iw as f32 * scale).ceil() as u32;
            let nh = (ih as f32 * scale).ceil() as u32;
            let r = imageops::resize(&img, nw, nh, FilterType::CatmullRom);
            let ox = (nw as i32 - sw as i32) / 2;
            let oy = (nh as i32 - sh as i32) / 2;
            paste(&mut out, sw, sh, &r, -ox, -oy);
        }
    }
    Ok(out)
}

impl Wallpaper {
    /// 按虚拟屏生成壁纸：`(ox, oy)` 为虚拟屏原点（全局屏幕坐标，可为负），`w`/`h` 为并集宽高。
    pub fn load(ox: i32, oy: i32, w: usize, h: usize) -> Wallpaper {
        let w = w.max(1);
        let h = h.max(1);
        let mut wp = Wallpaper {
            w,
            h,
            ox,
            oy,
            data: solid([28, 34, 46], w, h),
            generation: 0,
            source: String::new(),
            stamp: None,
            params: (u32::MAX, false, [0, 0, 0]),
        };
        wp.rebuild();
        wp
    }

    fn rebuild(&mut self) {
        let (sw, sh) = (self.w, self.h);
        let path = spi_path();
        let stamp = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
        let params = current_params();
        let (style, tile, bg) = params;

        let data = if path.is_empty() || !Path::new(&path).exists() {
            solid(bg, sw, sh)
        } else {
            match build_screen(&path, style, tile, bg, sw, sh) {
                Ok(d) => d,
                Err(e) => {
                    log_error!("壁纸解码失败: {e:#}");
                    solid(bg, sw, sh)
                }
            }
        };
        self.source = path;
        self.stamp = stamp;
        self.params = params;
        self.data = data;
        self.generation = WALL_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    }

    /// 壁纸文件 / 修改时间 / 系统铺放参数 / 显示器虚拟屏范围（拓扑或分辨率变化）任一变化就重新生成
    pub fn refresh_if_changed(&mut self) -> bool {
        let (vx, vy, vw, vh) = crate::platform::virtual_screen();
        let (vw, vh) = (vw.max(1) as usize, vh.max(1) as usize);
        if (vx, vy, vw, vh) != (self.ox, self.oy, self.w, self.h) {
            self.ox = vx;
            self.oy = vy;
            self.w = vw;
            self.h = vh;
            self.rebuild();
            return true;
        }
        let path = spi_path();
        let stamp = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
        if path != self.source || stamp != self.stamp || current_params() != self.params {
            self.rebuild();
            true
        } else {
            false
        }
    }

    /// 把壁纸按全局屏幕坐标 (sx, sy) 起的 w×h 区域批量复制到 dst（0xFFRRGGBB）。
    /// 内部按虚拟屏原点换算为局部坐标；超出虚拟屏范围按边缘像素延展；
    /// 整块都在屏内时按行 memcpy，比逐像素 `at()` 少掉每次两重 clamp 与分支。
    pub fn blit_opaque(&self, dst: &mut [u32], sx: i32, sy: i32, w: usize, h: usize) {
        if w == 0 || h == 0 || self.w == 0 || self.h == 0 || dst.len() < w * h {
            return;
        }
        let lx = sx - self.ox;
        let ly = sy - self.oy;
        let sw = self.w as i32;
        let sh = self.h as i32;
        let full_x = lx >= 0 && lx as usize + w <= self.w;
        for y in 0..h {
            let wy = (ly + y as i32).clamp(0, sh - 1) as usize;
            let src_row = &self.data[wy * self.w..wy * self.w + self.w];
            let dst_row = &mut dst[y * w..(y + 1) * w];
            if full_x {
                let s = lx as usize;
                let src = &src_row[s..s + w];
                for (d, &sv) in dst_row.iter_mut().zip(src) {
                    *d = 0xFF00_0000 | sv;
                }
            } else {
                for (x, p) in dst_row.iter_mut().enumerate() {
                    let wx = (lx + x as i32).clamp(0, sw - 1) as usize;
                    *p = 0xFF00_0000 | src_row[wx];
                }
            }
        }
    }

    /// 采样全局屏幕坐标 (sx, sy) 的壁纸色（内部减虚拟屏原点后按边缘延展）
    #[inline]
    pub fn at(&self, sx: i32, sy: i32) -> u32 {
        let x = (sx - self.ox).clamp(0, self.w as i32 - 1) as usize;
        let y = (sy - self.oy).clamp(0, self.h as i32 - 1) as usize;
        self.data[y * self.w + x]
    }
}
