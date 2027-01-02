use super::*;
use crate::app::appearance::{self, TintPlate};
use crate::wallpaper::Wallpaper;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

mod clip;
mod present;
mod window;
pub(crate) use clip::{
    apply_fence_scroll, clear_icon_clipping, clear_icon_clipping_sync, republish_panels, reset_caches,
    update_icon_clipping,
};
pub(crate) use present::{
    forget_all as forget_presenters, forget_window as forget_presenter, warm_device as warm_present_device,
};
pub(crate) use window::{apply_quick_hide_display, create_fence_window, ensure_mounted_zorder, show_panels, toggle_icons};

/// 独立窗口回退路径（未挂载桌面 / 纯窗口兜底）的呈现表面：每个窗口缓存一份
/// 兼容 DC + 32bpp DIB，尺寸不变时整帧复用，不再每次刷新都重建全套 GDI 对象。
struct FallbackSurface {
    screen_dc: HDC,
    mem_dc: HDC,
    bmp: HGDIOBJ,
    old: HGDIOBJ,
    bits: *mut c_void,
    w: i32,
    h: i32,
}

// HDC / 位图句柄本身不是 Send，但访问由 FALLBACK_SURFACES 的互斥锁串行化，
// 且实际只在 UI 线程调用（present / forget_* 都在主线程消息处理里）。
unsafe impl Send for FallbackSurface {}

impl FallbackSurface {
    unsafe fn create(w: i32, h: i32) -> Result<FallbackSurface> {
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.0.is_null() {
                return Err(anyhow!("GetDC 失败"));
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.0.is_null() {
                ReleaseDC(None, screen_dc);
                return Err(anyhow!("CreateCompatibleDC 失败"));
            }
            let bmi = bmi_32bpp(w, h);
            let mut bits: *mut c_void = std::ptr::null_mut();
            match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) => {
                    let bmp = HGDIOBJ(bmp.0);
                    let old = SelectObject(mem_dc, bmp);
                    Ok(FallbackSurface { screen_dc, mem_dc, bmp, old, bits, w, h })
                }
                Err(e) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    Err(anyhow!("CreateDIBSection 失败: {e}"))
                }
            }
        }
    }
}

impl Drop for FallbackSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old);
            let _ = DeleteObject(self.bmp);
            let _ = DeleteDC(self.mem_dc);
            ReleaseDC(None, self.screen_dc);
        }
    }
}

static FALLBACK_SURFACES: LazyLock<Mutex<HashMap<isize, FallbackSurface>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 窗口销毁时释放它名下缓存的回退 GDI 表面（与交换链同一时机清理）
fn forget_fallback_window(hwnd: HWND) {
    if let Ok(mut m) = FALLBACK_SURFACES.lock() {
        m.remove(&(hwnd.0 as isize));
    }
}

/// 丢弃全部回退 GDI 表面（Explorer 重启 / 切到挂载态，旧窗口全部作废）
fn forget_fallback_all() {
    if let Ok(mut m) = FALLBACK_SURFACES.lock() {
        m.clear();
    }
}

unsafe fn present(hwnd: HWND, f: &FenceConfig, frame: &paint::Frame) -> Result<()> {
    unsafe {
        let w = frame.w as i32;
        let h = frame.h as i32;
        let key = hwnd.0 as isize;
        let mut map = FALLBACK_SURFACES.lock().map_err(|_| anyhow!("回退呈现缓存锁已中毒"))?;
        if !map.get(&key).is_some_and(|s| s.w == w && s.h == h) {
            // 首次 / 尺寸变化：先移除旧表面（Drop 里选回原对象并删句柄）再重建
            map.remove(&key);
            map.insert(key, FallbackSurface::create(w, h)?);
        }
        let Some(s) = map.get(&key) else { return Err(anyhow!("回退呈现表面缺失")) };
        std::ptr::copy_nonoverlapping(frame.data.as_ptr(), s.bits as *mut u32, frame.data.len());

        let (ox, oy) = app::window_origin(f);
        let ho = app::app().borrow().host_origin;
        let res = present_layered(hwnd, s.mem_dc, ox - ho.0, oy - ho.1, w, h);
        drop(map);
        res.map_err(|e| anyhow!("UpdateLayeredWindow 失败: {e}"))
    }
}

/// 上一次刷新时的面板状态（用于计算本轮需要通知钩子重画图标的屏幕矩形 + 复用已合成的帧像素）
#[derive(Clone)]
struct PanelPrev {
    /// 围栏整块矩形（x, y, w, h）
    rc: RECT,
    epoch: u64,
    /// 上次合成时的输入签名：帧键 / 面板位置 / 可见高度 / 壁纸代次完全一致才复用 `composed`
    frame_key: Option<FrameKey>,
    sx: i32,
    sy: i32,
    vis_h: i32,
    wall_gen: u64,
    composed: Option<Arc<Vec<u32>>>,
}
static PANEL_PREV: LazyLock<Mutex<HashMap<u32, PanelPrev>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// 取出并移走上一帧状态：`refresh` 结束时总会写回新状态，移走可去掉 Arc 的另一份引用，
/// 让上一帧合成缓冲能 `try_unwrap` 复用（不再每帧重新分配几百 KB）
fn take_panel_prev(id: u32) -> Option<PanelPrev> {
    PANEL_PREV.lock().ok().and_then(|mut v| v.remove(&id))
}
fn set_panel_prev(id: u32, p: PanelPrev) {
    if let Ok(mut v) = PANEL_PREV.lock() {
        v.insert(id, p);
    }
}

/// 面板帧缓存键：纯移动围栏（x/y 变化）时面板像素完全不变，不必每帧重跑 SDF 光栅 + 文字。
#[derive(Clone, PartialEq)]
struct FrameKey {
    title: Arc<str>,
    w: i32,
    disp_h: i32,
    show_title: bool,
    show_controls: bool,
    edge_top: bool,
    /// 有效底色（custom_color + 色相/饱和度/亮度调整后的 RGB），不是原始预设色
    base: [u8; 3],
    opacity: u32,
    /// 图标着色 / Chameleon 底板指纹（开关、颜色、位置任一变化都要失效）
    tint_sig: u64,
    /// Mica 云母开关与当前强调色（背景合成与脏区判定都要覆盖）
    mica: bool,
    mica_tint: [u8; 3],
    /// Tab 组标签条签名（成员 id / 截断标题 / 激活成员）：切标签、改标题、拆组时使缓存失效重画
    tab_sig: u64,
}
/// 标签条签名：激活成员 id + 每个标签的 (成员 id, 截断文本)；顺序即配置顺序
fn tab_signature(active: u32, tabs: &[app::tabs::TabRect]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    active.hash(&mut h);
    tabs.len().hash(&mut h);
    for t in tabs {
        t.id.hash(&mut h);
        t.x.hash(&mut h);
        t.w.hash(&mut h);
        t.label.hash(&mut h);
    }
    h.finish()
}
/// 帧缓存复用键的单调计数：用于超出预算时淘汰最久未用的围栏
static CACHE_TICK: AtomicU64 = AtomicU64::new(0);
fn next_tick() -> u64 {
    CACHE_TICK.fetch_add(1, Ordering::Relaxed)
}
/// 单类帧缓存（FRAME / BASE / BODY 各自）的像素预算：围栏删了会 forget，但长期不用的围栏
/// （隐藏/切页/旧布局）仍会留在表里，超预算时按最近使用顺序淘汰最久未用的一项
const CACHE_PIXEL_BUDGET: usize = 32 * 1024 * 1024;

type FrameCache = HashMap<u32, (FrameKey, Arc<paint::Frame>, u64)>;
static FRAME_CACHE: LazyLock<Mutex<FrameCache>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// 每个围栏最近一次的标题 `Arc<str>`：每帧刷新构造帧键时标题没变就复用同一份，避免每次分配
static TITLE_CACHE: LazyLock<Mutex<HashMap<u32, Arc<str>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn title_arc(id: u32, title: &str) -> Arc<str> {
    let t = title.trim();
    if let Ok(mut m) = TITLE_CACHE.lock() {
        if let Some(cur) = m.get(&id)
            && &**cur == t {
                return cur.clone();
            }
        let a: Arc<str> = Arc::from(t);
        m.insert(id, a.clone());
        return a;
    }
    Arc::from(t)
}

/// 面板主体帧缓存键：只含主体视觉（尺寸 / 贴顶 / 底色 / 透明度 / 显示高度），
/// 与标题文字、悬停控件无关。改名逐字输入 / 悬停控件显隐时主体像素直接复用。
#[derive(Clone, PartialEq)]
struct BaseKey {
    w: i32,
    disp_h: i32,
    edge_top: bool,
    base: [u8; 3],
    opacity: u32,
    tint_sig: u64,
}
type BaseCache = HashMap<u32, (BaseKey, Arc<paint::Frame>, u64)>;
static BASE_CACHE: LazyLock<Mutex<BaseCache>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached_base_frame<F: FnOnce() -> paint::Frame>(
    id: u32,
    key: &BaseKey,
    make: F,
) -> Arc<paint::Frame> {
    if let Ok(mut cache) = BASE_CACHE.lock() {
        if let Some((k, fr, tick)) = cache.get_mut(&id)
            && k == key {
                *tick = next_tick();
                return fr.clone();
            }
        let frame = Arc::new(make());
        cache.insert(id, (key.clone(), frame.clone(), next_tick()));
        let mut total = cache.values().map(|(_, f, _)| f.data.len() * 4).sum::<usize>();
        while total > CACHE_PIXEL_BUDGET {
            let victim = cache
                .iter()
                .filter(|e| *e.0 != id)
                .min_by_key(|e| e.1.2)
                .map(|e| *e.0);
            match victim.and_then(|k| cache.remove(&k)) {
                Some((_, f, _)) => total = total.saturating_sub(f.data.len() * 4),
                None => break,
            }
        }
        return frame;
    }
    Arc::new(make())
}

fn cached_frame<F: FnOnce() -> paint::Frame>(id: u32, key: &FrameKey, make: F) -> Arc<paint::Frame> {
    if let Ok(mut cache) = FRAME_CACHE.lock() {
        if let Some((k, fr, tick)) = cache.get_mut(&id)
            && k == key {
                *tick = next_tick();
                return fr.clone();
            }
        let frame = Arc::new(make());
        cache.insert(id, (key.clone(), frame.clone(), next_tick()));
        let mut total = cache.values().map(|(_, f, _)| f.data.len() * 4).sum::<usize>();
        while total > CACHE_PIXEL_BUDGET {
            let victim = cache
                .iter()
                .filter(|e| *e.0 != id)
                .min_by_key(|e| e.1.2)
                .map(|e| *e.0);
            match victim.and_then(|k| cache.remove(&k)) {
                Some((_, f, _)) => total = total.saturating_sub(f.data.len() * 4),
                None => break,
            }
        }
        return frame;
    }
    Arc::new(make())
}

impl FrameKey {
    /// 除标题带内容（标题文字 / 悬停控件 / 是否显示标题）与显示高度外，主体视觉是否一致：
    /// 卷帘动画只改变标题带所在的那条窄带；悬停控件 / 改名也只影响标题带这几十行。
    fn same_body_style(&self, o: &FrameKey) -> bool {
        self.w == o.w
            && self.edge_top == o.edge_top
            && self.base == o.base
            && self.opacity == o.opacity
            && self.tint_sig == o.tint_sig
            && self.mica == o.mica
            && self.mica_tint == o.mica_tint
    }
}

/// 面板主体合成缓存键：主体像素只由围栏位置尺寸 / 配色 / 透明度 / 着色底板 / Mica / 壁纸决定，
/// 与标题带高度无关。
#[derive(Clone, PartialEq)]
struct BodyKey {
    sx: i32,
    sy: i32,
    w: i32,
    h: i32,
    edge_top: bool,
    base: [u8; 3],
    opacity: u32,
    tint_sig: u64,
    mica: bool,
    mica_tint: [u8; 3],
    wall_gen: u64,
    epoch: u64,
}
struct BodyCache {
    key: BodyKey,
    /// 按完整高度合成的 w × h 主体（不含标题带/标题文字）
    data: Arc<Vec<u32>>,
    tick: u64,
}
static BODY_CACHE: LazyLock<Mutex<HashMap<u32, BodyCache>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn body_composite<F: FnOnce() -> Vec<u32>>(
    id: u32,
    key: &BodyKey,
    wall: Option<&Wallpaper>,
    make: F,
) -> Arc<Vec<u32>> {
    if let Ok(mut cache) = BODY_CACHE.lock()
        && let Some(c) = cache.get_mut(&id)
        && &c.key == key
    {
        c.tick = next_tick();
        return c.data.clone();
    }
    let data = Arc::new(match wall {
        Some(_) => make(),
        None => vec![0xFF20_2028u32; (key.w.max(1) * key.h.max(1)) as usize],
    });
    if let Ok(mut cache) = BODY_CACHE.lock() {
        cache.insert(id, BodyCache { key: key.clone(), data: data.clone(), tick: next_tick() });
        let mut total = cache.values().map(|c| c.data.len() * 4).sum::<usize>();
        while total > CACHE_PIXEL_BUDGET {
            let victim = cache
                .iter()
                .filter(|e| *e.0 != id)
                .min_by_key(|e| e.1.tick)
                .map(|e| *e.0);
            match victim.and_then(|k| cache.remove(&k)) {
                Some(c) => total = total.saturating_sub(c.data.len() * 4),
                None => break,
            }
        }
    }
    data
}

/// 删除围栏时释放它的帧缓存 / 底图（否则每删一个围栏就永久占一块 w×h 像素缓冲）
pub(crate) fn forget_fence(id: u32) {
    if let Ok(mut m) = PANEL_PREV.lock() {
        m.remove(&id);
    }
    if let Ok(mut m) = FRAME_CACHE.lock() {
        m.remove(&id);
    }
    if let Ok(mut m) = BODY_CACHE.lock() {
        m.remove(&id);
    }
    if let Ok(mut m) = BASE_CACHE.lock() {
        m.remove(&id);
    }
    if let Ok(mut m) = TITLE_CACHE.lock() {
        m.remove(&id);
    }
}

/// 壁纸版本：壁纸换图后背景图必须全部重做（每次 refresh 比对）
static WALL_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 壁纸换图（wallpaper.rs 刷新后调用）：下一次 refresh 会重写背景图并整块重画围栏
pub(crate) fn bump_wall_epoch() {
    WALL_EPOCH.fetch_add(1, Ordering::Relaxed);
}

unsafe fn refresh(id: u32, hwnd: HWND, f: &FenceConfig) {
    let t_refresh = std::time::Instant::now();
    // 刷新细分计时（>80ms 才打日志）：开机时首帧刷新可能被系统级资源争抢拖慢，拆出取帧
    // （底图 SDF 光栅 / 标题装饰含 GDI 文字）、合成、呈现三段，定位真正的大头
    let mut frame_base_ms: u128 = 0;
    let mut frame_decor_ms: u128 = 0;
    // 速隐期间被隐藏的围栏、以及不在当前桌面页 / Tab 非激活的围栏：不渲染、不保留帧缓存，
    // 窗口直接藏起来。速隐排除项（exclude_quick_hide）不在此列，照常显示；
    // Peek 浮空预览期间（`peek_showing`）`fence_quick_hidden` 为 false，全部围栏按正常显示。
    let (mounted_now, hidden_now) = {
        let a = app::app().borrow();
        (
            a.desk.is_some(),
            a.fence_quick_hidden(f) || a.fence_page_hidden(f) || a.fence_tab_hidden(f),
        )
    };
    if hidden_now {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        // 丢掉上一帧面板状态：恢复时按「首次发布」整块重画，避免沿用旧脏区留下残影
        let _ = take_panel_prev(id);
        crate::dock::remove_panel(id);
        return;
    }
    // 当前页围栏恢复显示（切页回来 / 退出速隐）：之前被藏起来的窗口先恢复可见，
    // 挂载态（WS_CHILD）与独立分层窗口都适用；挂载态 Z 序由调用方 ensure_mounted_zorder 校正
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
    }
    // 该围栏正在输入名称时隐藏画布上的标题/占位名，输入框消失（提交或取消）后自然恢复
    let typing_title = RENAME_HOST.load(Ordering::Relaxed) != 0
        && RENAME_KIND.load(Ordering::Relaxed) == 0
        && RENAME_FENCE.load(Ordering::Relaxed) == id;
    // 贴顶围栏卷起/展开动画：用运行时动画高度渲染，标题随面板下沿移动
    let anim_h = {
        let a = app::app().borrow();
        a.rollup_anims.get(&id).map(|anim| anim.current_h())
    };
    // 鼠标悬停标题栏才显示菜单/关闭控件
    let show_controls = HOVER_TITLE.load(Ordering::Relaxed) == id && !typing_title;
    // 面板只画底色 + 标题栏；图标是 Explorer 桌面 ListView 的真实项，由 DefView 画在面板之上。
    // 有效底色 = custom_color / 预设色 经色相、饱和度、亮度调整后的 RGB（缓存键也必须用它）。
    let base = appearance::effective_base(f);
    let (icon_tinting, chameleon, mica) = {
        let a = app::app().borrow();
        (a.cfg.settings.icon_tinting, a.cfg.settings.chameleon, a.cfg.settings.mica)
    };
    // 图标着色 / Chameleon 底板：按 App 的图标格步进算出每颗归属图标的底板位置与颜色
    // （chameleon 需要采样壁纸；两个开关都关时为 rebuild 空 Vec，零额外开销）
    let plates: Vec<TintPlate> = if icon_tinting || chameleon {
        let a = app::app().borrow();
        // 底板格子按该围栏的有效步进（含 spacing_scale），与 icon_cell_positions 同一套网格
        let (cw, ch) = a.cell_for(f);
        appearance::build_tint_plates(
            f,
            icon_tinting,
            chameleon,
            cw,
            ch,
            a.cell_w,
            a.wallpaper.as_ref(),
        )
    } else {
        Vec::new()
    };
    let tint_sig = appearance::tint_signature(&plates);
    let mica_tint = if mica { crate::platform::theme::system_accent() } else { [0, 0, 0] };
    let bg_style = paint::BackdropStyle { mica, tint: mica_tint };
    let disp_h_eff = anim_h.unwrap_or_else(|| f.display_h()).max(TITLE_H);
    // 标签组激活成员：标题带改为标签条（矩形 / 截断文本 + 激活成员 id）
    let (tabs, tab_active) = {
        let a = app::app().borrow();
        a.tab_strip(f)
    };
    let tab_sig = tab_signature(tab_active, &tabs);
    let frame_key = FrameKey {
        title: title_arc(id, &f.title),
        w: f.w,
        disp_h: disp_h_eff,
        show_title: !typing_title,
        show_controls,
        // 标题栏是否在底部（贴顶 Auto / 强制底部）：决定标题带位置与内容区裁剪
        edge_top: f.titlebar_at_bottom(),
        base,
        opacity: f.opacity.to_bits(),
        tint_sig,
        mica,
        mica_tint,
        tab_sig,
    };
    let t_frame = std::time::Instant::now();
    let frame = cached_frame(id, &frame_key, || {
        // 主体 SDF 光栅只跟尺寸 / 贴顶 / 配色 / 透明度 / 着色底板 / 显示高度有关：先取主体缓存，
        // 再按本次标题 / 悬停控件状态叠上标题带装饰；改名逐字输入只重做这几个字的字形，
        // 悬停控件显隐也只重叠标题带，不再对整面围栏重跑圆角 SDF
        let base_key = BaseKey {
            w: frame_key.w,
            disp_h: frame_key.disp_h,
            edge_top: frame_key.edge_top,
            base,
            opacity: frame_key.opacity,
            tint_sig,
        };
        let t_base = std::time::Instant::now();
        let base_frame = cached_base_frame(id, &base_key, || {
            paint::render_fence_base_ex(f, anim_h, &plates)
        });
        frame_base_ms = t_base.elapsed().as_millis();
        let t_decor = std::time::Instant::now();
        let (bw, bh) = (base_frame.w, base_frame.h);
        let mut data = base_frame.data.clone();
        paint::draw_fence_decor_with_tabs(
            &mut data,
            bw,
            bh,
            f,
            !typing_title,
            anim_h,
            show_controls,
            &tabs,
            tab_active,
        );
        frame_decor_ms = t_decor.elapsed().as_millis();
        paint::Frame { w: bw, h: bh, data }
    });
    let ms_frame = t_frame.elapsed().as_millis();
    let t_compose = std::time::Instant::now();
    if mounted_now {
        let (sx, sy) = app::window_origin(f);
        let w = frame.w as i32;
        let vis_h = frame.h as i32;
        let h = f.h.max(TITLE_H);
        let new_rc = RECT { left: sx, top: sy, right: sx + w, bottom: sy + h };
        // 围栏窗口自身就是面板：几何只覆盖当前可见高度 vis_h（卷帘动画里逐帧长高/缩短），
        // 面板下方直接露出壁纸/桌面图标，不再用整块壁纸背景盖住
        let win_rc = RECT { left: sx, top: sy, right: sx + w, bottom: sy + vis_h };
        unsafe {
            let mut cur = RECT::default();
            if GetWindowRect(hwnd, &mut cur).is_err() || cur != win_rc {
                let ho = app::app().borrow().host_origin;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    win_rc.left - ho.0,
                    win_rc.top - ho.1,
                    w,
                    vis_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        let epoch = WALL_EPOCH.load(Ordering::Relaxed);
        // 取出上一帧状态（不保留另一份引用）：下面复用 composed 缓冲时可拿到唯一所有权
        let mut prev = take_panel_prev(id);
        let epoch_changed = prev.as_ref().map(|p| p.epoch != epoch).unwrap_or(true);
        let wall_gen = {
            let a = app::app().borrow();
            a.wallpaper.as_ref().map(|w| w.generation).unwrap_or(0)
        };
        let edge_top = f.titlebar_at_bottom();
        // 面板帧合成（模糊壁纸 + 半透明像素）缓存：纯移动 / 悬停 / 图标重排都不改变面板，
        // 没必要每次 refresh 再逐像素双线性合成一遍；帧键、位置、可见高度、壁纸代次全一致才复用。
        let cache_hit = prev.as_ref().is_some_and(|p| {
            p.composed.is_some()
                && p.sx == sx
                && p.sy == sy
                && p.vis_h == vis_h
                && p.wall_gen == wall_gen
                && !epoch_changed
                && p.frame_key.as_ref() == Some(&frame_key)
        });
        let composed: Arc<Vec<u32>> = if cache_hit {
            prev.as_mut().and_then(|p| p.composed.take()).unwrap()
        } else {
            let a = app::app().borrow();
            let built = match a.wallpaper.as_ref() {
                Some(wp) => {
                    let fw = frame.w;
                    // 位置 / 尺寸 / 壁纸变化（首次发布、拖动围栏每次移动）：直接把整帧合成进
                    // 上一帧复用下来的缓冲
                    let geom_same = prev.as_ref().is_some_and(|p| {
                        p.rc.left == sx
                            && p.rc.top == sy
                            && p.rc.right - p.rc.left == w
                            && p.rc.bottom - p.rc.top == h
                            && p.wall_gen == wall_gen
                            && !epoch_changed
                    });
                    if !geom_same {
                        let mut v = prev
                            .as_mut()
                            .and_then(|p| p.composed.take())
                            .and_then(|arc| Arc::try_unwrap(arc).ok())
                            .filter(|v| v.len() == fw * frame.h)
                            .unwrap_or_else(|| vec![0u32; fw * frame.h]);
                        paint::composite_opaque_style_into(&frame, wp, sx, sy, bg_style, &mut v);
                        v
                    } else {
                    // 主体行只由几何 / 配色 / 透明度 / 壁纸决定；卷帘动画 / 悬停控件 / 改名只让
                    // 标题带那几十行变化，主体合成结果按围栏缓存后直接复用，仅重算标题带
                    let body_key = BodyKey {
                        sx,
                        sy,
                        w,
                        h,
                        edge_top,
                        base,
                        opacity: f.opacity.to_bits(),
                        tint_sig,
                        mica,
                        mica_tint,
                        wall_gen,
                        epoch,
                    };
                    let body = body_composite(id, &body_key, Some(wp), || {
                        // 主体底图只跟围栏尺寸 / 样式有关，与屏幕位置无关：拖动时每帧位置都变，
                        // 但底图走 BASE_CACHE 直接复用，不再每帧重跑圆角 SDF 光栅
                        let base_key = BaseKey {
                            w,
                            disp_h: h,
                            edge_top,
                            base,
                            opacity: f.opacity.to_bits(),
                            tint_sig,
                        };
                        let bf = cached_base_frame(id, &base_key, || {
                            paint::render_fence_base_ex(f, Some(h), &plates)
                        });
                        paint::composite_opaque_style(&bf, wp, sx, sy, bg_style)
                    });
                    let title_top = if edge_top { (vis_h - TITLE_H).max(0) as usize } else { 0 };
                    let title_end = (title_top + TITLE_H as usize).min(frame.h);
                    let fw = frame.w;
                    // 旧合成缓冲（唯一所有权时可直接复用容量）
                    let mut reused = prev
                        .as_mut()
                        .and_then(|p| p.composed.take())
                        .and_then(|arc| Arc::try_unwrap(arc).ok())
                        .filter(|v| v.len() == fw * frame.h);
                    // 上一帧主体样式与几何一致（改名 / 悬停控件 / 卷帘动画）：只重写新旧标题带
                    // 覆盖的那几行，不再整块复制面板主体
                    let can_patch = title_end > title_top
                        && (edge_top || vis_h == h)
                        && prev.as_ref().is_some_and(|p| {
                            p.wall_gen == wall_gen
                                && p.rc.left == sx
                                && p.rc.top == sy
                                && p.rc.right - p.rc.left == w
                                && p.rc.bottom - p.rc.top == h
                                && p.frame_key
                                    .as_ref()
                                    .is_some_and(|k| k.same_body_style(&frame_key))
                        });
                    if can_patch {
                        let old_title_top = if edge_top {
                            (prev.as_ref().map(|p| p.vis_h).unwrap_or(vis_h) - TITLE_H).max(0) as usize
                        } else {
                            0
                        };
                        let old_title_end = (old_title_top + TITLE_H as usize).min(frame.h);
                        let lo = old_title_top.min(title_top);
                        let hi = old_title_end.max(title_end).min(frame.h);
                        let sub = paint::composite_opaque_rows_style(
                            &frame, wp, sx, sy, title_top, title_end, bg_style,
                        );
                        match reused.take() {
                            Some(mut v) => {
                                if lo < hi {
                                    v[lo * fw..hi * fw].copy_from_slice(&body[lo * fw..hi * fw]);
                                }
                                v[title_top * fw..title_end * fw].copy_from_slice(&sub);
                                v
                            }
                            None => {
                                let mut v = vec![0u32; fw * frame.h];
                                v[..title_top * fw].copy_from_slice(&body[..title_top * fw]);
                                v[title_top * fw..title_end * fw].copy_from_slice(&sub);
                                v[title_end * fw..].copy_from_slice(&body[title_end * fw..frame.h * fw]);
                                v
                            }
                        }
                    } else if (edge_top || vis_h == h) && title_end > title_top {
                        let mut v = reused.take().unwrap_or_else(|| vec![0u32; fw * frame.h]);
                        v[..title_top * fw].copy_from_slice(&body[..title_top * fw]);
                        let sub = paint::composite_opaque_rows_style(
                            &frame, wp, sx, sy, title_top, title_end, bg_style,
                        );
                        v[title_top * fw..title_end * fw].copy_from_slice(&sub);
                        v[title_end * fw..].copy_from_slice(&body[title_end * fw..frame.h * fw]);
                        v
                    } else {
                        let mut v = reused.take().unwrap_or_default();
                        paint::composite_opaque_style_into(&frame, wp, sx, sy, bg_style, &mut v);
                        v
                    }
                    }
                }
                None => {
                    let mut v = prev
                        .as_mut()
                        .and_then(|p| p.composed.take())
                        .and_then(|arc| Arc::try_unwrap(arc).ok())
                        .filter(|v| v.len() == frame.w * frame.h)
                        .unwrap_or_else(|| vec![0xFF20_2028u32; frame.w * frame.h]);
                    v.fill(0xFF20_2028u32);
                    v
                }
            };
            Arc::new(built)
        };
        // 把面板帧提交给围栏窗口的交换链：挂载态窗口在抬升桌面下只能走 DXGI 合成
        let ms_compose = t_compose.elapsed().as_millis();
        let t_present = std::time::Instant::now();
        if let Err(e) = present::present_frame(hwnd, w, vis_h, &composed) {
            log_error!("提交面板帧失败: {e}");
        }
        let ms_present = t_present.elapsed().as_millis();
        let total_ms = t_refresh.elapsed().as_millis();
        if total_ms >= 80 {
            log_info!(
                "围栏#{} 刷新细分：取帧 {}ms（底图 {}ms / 装饰 {}ms）/ 合成 {}ms / 呈现 {}ms / 共 {}ms",
                id, ms_frame, frame_base_ms, frame_decor_ms, ms_compose, ms_present, total_ms
            );
        }
        // 把面板可见区域登记给钩子：它据此只负责遮挡面板身后的非归属桌面图标与点击穿透
        crate::dock::set_panel_geom(crate::dock::PanelGeom {
            id,
            x: sx,
            y: sy,
            w,
            h,
            vis_h,
        });
        // 通知钩子重画桌面图标的屏幕矩形：只有面板几何 / 可见高度变了才影响图标的遮挡与
        // 裁剪（标题文字 / 悬停控件 / 配色变化都只影响围栏窗口自己的像素，不再惊动 explorer）
        let mut dirty: Vec<RECT> = Vec::new();
        match &prev {
            None => dirty.push(new_rc),
            Some(p) => {
                if p.rc != new_rc {
                    dirty.extend(crate::dock::xor_strips(p.rc, new_rc));
                    dirty.push(new_rc);
                } else if p.vis_h != vis_h {
                    // 卷帘展开 / 收起：可见面板高度变化，被面板盖住/让出的那一段桌面图标要重判
                    let lo = p.vis_h.min(vis_h);
                    let hi = p.vis_h.max(vis_h);
                    if hi > lo {
                        dirty.push(RECT {
                            left: sx,
                            top: sy + lo,
                            right: sx + w,
                            bottom: sy + hi,
                        });
                    } else {
                        dirty.push(new_rc);
                    }
                }
            }
        }
        if !dirty.is_empty() {
            unsafe {
                for r in &mut dirty {
                    let _ = windows::Win32::Graphics::Gdi::InflateRect(r, 1, 1);
                }
            }
            let _ = crate::dock::request_redraw(crate::dock::Dirty::Rects(dirty));
        }
        set_panel_prev(
            id,
            PanelPrev {
                rc: new_rc,
                epoch,
                frame_key: Some(frame_key),
                sx,
                sy,
                vis_h,
                wall_gen,
                composed: Some(composed),
            },
        );
    } else if let Err(e) = unsafe { present(hwnd, f, &frame) } {
        log_error!("渲染失败: {e:#}");
    }
}

pub(crate) unsafe fn refresh_by_id(id: u32) {
    let pair = {
        let a = app::app().borrow();
        (a.fence(id).cloned(), a.hwnds.get(&id).copied())
    };
    if let (Some(f), Some(h)) = pair {
        unsafe { refresh(id, hwnd_from(h), &f) };
    }
}

/// 拖动 / 缩放围栏松手（真实鼠标与 `--nudge` 调试共用）：
/// 1. 先落盘几何（别让跨进程同步图标拖慢保存）；
/// 2. `sync_icons` 把图标真实位置一次性提交给 Explorer（松手只需提交一次）；
/// 3. 紧接着撤掉钉子：Explorer 在提交后会做一段移动补间（先擦空目标区、暂不重绘被移动项），
///    钩子把拖动末帧钉住绘制截下的「面板 + 图标」像素用定格浮窗 / WM_PAINT 补画盖住这段
///    空窗，直到 Explorer 恢复对该项的正常绘制（见 `dock::lib.rs` 松手过渡期的图标定格）。
pub(crate) unsafe fn finish_fence_drag(id: u32) {
    // 拖动期间悬停展开的围栏不会被中途收起；松手时再按最终位置落定：
    // 仍在顶边 → 折叠回标题条；被挪到别处 → 保持展开。
    let need_collapse = {
        let mut a = app::app().borrow_mut();
        let rollup_on = a.cfg.settings.rollup_enabled;
        let mut want = false;
        let mut changed = false;
        let mut group = 0u32;
        if let Some(f) = a.fence_mut(id) {
            // 贴顶判定走全局显示器快照（任一显示器顶边，含副屏负坐标）
            want = rollup_on && crate::platform::is_monitor_top(f.y);
            changed = f.collapsed != want;
            f.collapsed = want;
            group = f.tab_group;
        }
        // Tab 组：折叠态是共享面板的状态，同步给全组成员（切标签后仍保持一致）
        if group != 0 && app::tabs::tab_group_valid(group, &a.cfg.fences) {
            for g in &mut a.cfg.fences {
                if g.tab_group == group {
                    g.collapsed = want;
                }
            }
        }
        changed
    };
    // 松手合并：仅「移动」拖动（标题栏空白区拖动围栏）松手时参与 Tab 组合并；
    // 落到 / 大幅重叠另一个同页可见未锁定围栏时合并为标签组（目标已有组则并入）。
    let merged: Option<Vec<u32>> = {
        let mut a = app::app().borrow_mut();
        let kind = a.drag_kind_last.take();
        let cursor = a.drag_cursor;
        if matches!(kind, Some(app::DragKind::Move)) {
            a.try_merge_tabs_on_drop(id, cursor).map(|(_, members)| members)
        } else {
            None
        }
    };
    if let Some(members) = merged.as_ref() {
        unsafe {
            // 合并后逐成员刷新：激活成员（被拖动围栏）显示并重画标签条；
            // 非激活成员隐藏窗口、清兜底帧并撤掉面板 / 缓存
            for mid in members {
                refresh_by_id(*mid);
            }
            ensure_mounted_zorder();
            update_icon_clipping();
        }
    } else if need_collapse {
        unsafe {
            update_icon_clipping();
            refresh_by_id(id);
        }
    }
    app::app().borrow().save();
    unsafe {
        // 换行补间必须停在提交真实位置之前：只清状态、保留钉子绘制，等真实位置落进 explorer
        // 再撤钉（clear_pin_group_settled），否则后台写位置期间 explorer 会按旧坐标画图标闪回
        let reflow_ids: Vec<u32> = {
            let mut a = app::app().borrow_mut();
            let ids: Vec<u32> = a.reflows.keys().copied().collect();
            a.reflows.clear();
            // 松手时提交拖动期间「让位」后的自由图标真实位置，按列优先排整齐
            a.reflow_free_on_sync = true;
            // 拖放滑动补间（若还在跑）一并收尾：统一走 App::finish_slides（提交真实位置、
            // 刷新待核验宽限、钉子延后撤），不要在这里另写一份会漏掉记时的收尾逻辑
            a.finish_slides();
            ids
        };
        // 自由图标避让补间还没收尾（拖动中补间已到终点、等松手提交）：不能连定时器一起停掉，
        // 否则后续同步读失败/早退时 avoid 永久非空，定时器不推进、轮询又被 busy 挡住
        let keep_anim_timer = app::app().try_borrow().map(|a| !a.avoid.is_empty()).unwrap_or(false);
        if keep_anim_timer {
            crate::platform::request_anim_timer();
        } else {
            kill_reflow_timer();
        }
        sync_and_redraw(false, None);
        // 提交已完成（或已交给后台）：真实图标坐标就是目标位置。钉子等后台写入落地再撤，
        // 交给钩子的定格浮窗覆盖 Explorer 提交补间期的擦空帧；若此时已经有新一轮拖动在进行
        // （例如上一轮松手事件丢失后被新按下收尾），不要撤掉新拖动的钉子。
        if app::app().try_borrow().map(|a| a.drag.is_none()).unwrap_or(true) {
            // 只撤围栏拖动分组的 pins；自由图标避让分组留给补间收尾，滑到目标格再提交真实位置
            clear_pin_group_settled(crate::dock::PIN_GROUP_FENCE_MOVE);
        }
        for id in reflow_ids {
            clear_pin_group_settled(id);
        }
        crate::dock::flush();
    }
}

pub(crate) unsafe fn sync_and_redraw(initial: bool, drop: Option<app::IconDrop>) {
    // 正常运行：读取 explorer 图标与写回位置都交给后台 I/O 线程，主线程（钩子线程）绝不等 explorer
    if crate::platform::desk_io_request_sync(initial, drop.clone()) {
        return;
    }
    // 后台线程未启用（启动早期 / 测试 / 发送失败兜底）：退回同步实现
    let (dirty, watch_settled) = {
        let mut a = app::app().borrow_mut();
        let d = a.sync_icons(initial, drop).0;
        let settled = a.take_drop_watch_settled();
        (d, settled)
    };
    if watch_settled {
        // 回收站等待已全部收尾（删除完成或取消）：结束拖放快速观察窗
        crate::platform::clear_drop_watch();
    }
    for id in dirty {
        unsafe { refresh_by_id(id) };
    }
    // 归属 / 围栏高度变化后重算一次绘制裁剪区（图标位置始终不动，只改可见区域）
    unsafe {
        update_icon_clipping();
        // 裁剪区变化带来的脏区如果没被上面的 refresh 带走，这里补发一次重绘请求
        crate::dock::flush();
    }
}

