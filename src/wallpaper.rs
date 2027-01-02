//! 壁纸采样：挂载到桌面宿主（Progman）后分层窗口不可靠，只能画不透明的 GDI 子窗口。
//! 为了做出“半透明压在壁纸上”的效果，这里把当前壁纸按系统样式铺成屏幕大小，
//! 围栏渲染时裁出它背后那一块垫底，再叠上半透明背景。

use image::imageops::{self, FilterType};
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

/// 每次重建壁纸自增：下游的整屏模糊缓存、面板合成帧缓存都靠它判断是否需要重算
static WALL_GEN: AtomicU64 = AtomicU64::new(0);

/// 影响壁纸铺放结果的系统参数（样式 / 平铺 / 背景色）
type WallParams = (u32, bool, [u8; 3]);

/// 生成一张整屏壁纸所需的全部输入：壁纸文件 / 修改时间 / 铺放参数 / 虚拟屏范围任一变化都要重建
#[derive(Clone, PartialEq, Eq)]
struct WallSpec {
    ox: i32,
    oy: i32,
    w: usize,
    h: usize,
    path: String,
    stamp: Option<SystemTime>,
    params: WallParams,
}

impl WallSpec {
    fn capture(ox: i32, oy: i32, w: usize, h: usize) -> WallSpec {
        let path = spi_path();
        let stamp = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
        WallSpec {
            ox,
            oy,
            w: w.max(1),
            h: h.max(1),
            path,
            stamp,
            params: current_params(),
        }
    }

    /// 当前系统状态下的目标规格（虚拟屏范围 + 当前壁纸文件 / 修改时间 / 铺放参数）
    fn current() -> WallSpec {
        let (vx, vy, vw, vh) = crate::platform::virtual_screen();
        WallSpec::capture(vx, vy, vw.max(1) as usize, vh.max(1) as usize)
    }
}

pub struct Wallpaper {
    pub w: usize,
    pub h: usize,
    /// 虚拟屏原点（所有显示器并集左上角的全局屏幕坐标，副屏在左/上时可为负）。
    /// `data` 按虚拟屏尺寸生成，`at` 接收的仍是全局屏幕坐标，内部减原点换算。
    pub ox: i32,
    pub oy: i32,
    /// 0x00RRGGBB，按虚拟屏局部坐标（0..w, 0..h）
    pub data: Vec<u32>,
    /// 最近一次 rebuild 的代次（只增不减），下游缓存键直接用它代替采样指纹
    pub generation: u64,
    /// 生成这张图时的输入（与 ox/oy/w/h 同源，运行期用来判断是否需要后台重建）
    spec: WallSpec,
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

/// 后台解码完成、等主线程 `take_pending` 取走的壁纸
static PENDING: Mutex<Option<Wallpaper>> = Mutex::new(None);

/// 后台解码请求槽：`next` 单调递增代次，`in_flight` 记录最新一次请求的 (代次, 目标规格)。
/// 解码线程结束时只有代次仍是最新的结果才写入 PENDING，旧请求的结果直接丢弃，
/// 避免先发出的慢解码把后发出的新壁纸盖掉。
struct DecodeSlot {
    next: u64,
    in_flight: Option<(u64, WallSpec)>,
}
static DECODE: Mutex<DecodeSlot> = Mutex::new(DecodeSlot { next: 0, in_flight: None });

/// 后台线程里读图 + 缩放在开机冷启动时可能要几百毫秒到数秒，不能占着主线程
/// （启动路径、全局低层鼠标钩子都等不起）。完成后放进 PENDING 并投递
/// `WM_APP_WALLPAPER_READY` 通知主线程取走。
/// 启动早期托盘窗口可能还没建好：等它出现再发消息（每 10ms 查一次，最多约 10s）；
/// 消息万一丢失，`refresh_wallpaper_if_changed` 的 6s 周期检查也会兜底取走。
fn notify_ready() {
    for _ in 0..1000 {
        let hwnd = crate::platform::TRAY_HWND.load(Ordering::Relaxed);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd as *mut c_void)),
                    crate::platform::WM_APP_WALLPAPER_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// 派发后台解码。同一目标规格已在解码时不重复派发（返回 true：稍后结果会到）；
/// 规格不同则开新代次并行解码，旧代次的结果到点后被丢弃。
fn spawn_decode(spec: WallSpec) -> bool {
    let req = {
        let Ok(mut slot) = DECODE.lock() else { return false };
        if slot.in_flight.as_ref().is_some_and(|(_, cur)| *cur == spec) {
            return true;
        }
        slot.next = slot.next.wrapping_add(1);
        slot.in_flight = Some((slot.next, spec.clone()));
        slot.next
    };
    // 新请求已受理：上一张已解完但还没被取走的旧图作废（比新目标旧，没必要再应用一次）
    if let Ok(mut g) = PENDING.lock() {
        *g = None;
    }
    std::thread::spawn(move || {
        let wp = Wallpaper::load_spec(spec);
        let stale = match DECODE.lock() {
            Ok(mut slot) => {
                if slot.in_flight.as_ref().is_some_and(|(g, _)| *g == req) {
                    slot.in_flight = None;
                    false
                } else {
                    true
                }
            }
            Err(_) => true,
        };
        if stale {
            return;
        }
        if let Ok(mut g) = PENDING.lock() {
            *g = Some(wp);
        }
        notify_ready();
    });
    true
}

/// 启动时后台加载当前壁纸（参数为虚拟屏原点与并集宽高）
pub fn load_async(ox: i32, oy: i32, w: usize, h: usize) {
    spawn_decode(WallSpec::capture(ox, oy, w, h));
}

/// 取走后台加载好的壁纸（主线程收到 `WM_APP_WALLPAPER_READY` 时调用；没有则 None）
pub fn take_pending() -> Option<Wallpaper> {
    PENDING.lock().ok().and_then(|mut g| g.take())
}

/// 暂时应用不了时把结果放回槽位，留给下一拍再取
pub fn restore_pending(wp: Wallpaper) {
    if let Ok(mut g) = PENDING.lock() {
        *g = Some(wp);
    }
}

impl Wallpaper {
    /// 按目标规格（虚拟屏范围 + 壁纸文件 / 铺放参数）生成整屏壁纸（纯 CPU 工作，在后台线程调用）
    fn load_spec(spec: WallSpec) -> Wallpaper {
        let (sw, sh) = (spec.w, spec.h);
        let (style, tile, bg) = spec.params;
        let data = if spec.path.is_empty() || !Path::new(&spec.path).exists() {
            solid(bg, sw, sh)
        } else {
            match build_screen(&spec.path, style, tile, bg, sw, sh) {
                Ok(d) => d,
                Err(e) => {
                    log_error!("壁纸解码失败: {e:#}");
                    solid(bg, sw, sh)
                }
            }
        };
        let generation = WALL_GEN.fetch_add(1, Ordering::Relaxed) + 1;
        Wallpaper { w: sw, h: sh, ox: spec.ox, oy: spec.oy, data, generation, spec }
    }

    /// 运行期壁纸文件 / 修改时间 / 铺放参数 / 虚拟屏范围（拓扑或分辨率变化）任一变化时，
    /// 派发后台重建并返回 true（结果经 `WM_APP_WALLPAPER_READY` 装进 App 并重绘围栏）；
    /// 没有变化返回 false。不在主线程同步读图 + 缩放，避免解码期间堵住系统鼠标事件。
    pub fn request_refresh(&self) -> bool {
        let want = WallSpec::current();
        if want == self.spec {
            // 壁纸切了一圈又回到当前这张：之前为别的目标派的在途解码 / 已解完待取的结果都作废，
            // 否则它稍后会被应用，把已经正确的当前壁纸又盖成那个中间状态
            if let Ok(mut slot) = DECODE.lock()
                && slot.in_flight.as_ref().is_some_and(|(_, cur)| *cur != want)
            {
                slot.in_flight = None;
            }
            if let Ok(mut g) = PENDING.lock()
                && g.as_ref().is_some_and(|wp| wp.spec != want)
            {
                *g = None;
            }
            return false;
        }
        spawn_decode(want)
    }

    /// 采样全局屏幕坐标 (sx, sy) 的壁纸色（内部减虚拟屏原点后按边缘延展）
    #[inline]
    pub fn at(&self, sx: i32, sy: i32) -> u32 {
        let x = (sx - self.ox).clamp(0, self.w as i32 - 1) as usize;
        let y = (sy - self.oy).clamp(0, self.h as i32 - 1) as usize;
        self.data[y * self.w + x]
    }
}
