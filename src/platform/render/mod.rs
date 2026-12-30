use super::*;
use crate::app::appearance::{self, TintPlate};
use crate::wallpaper::Wallpaper;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

mod clip;
mod window;
pub(crate) use clip::{apply_fence_scroll, clear_icon_clipping, republish_panels, reset_caches, update_icon_clipping};
pub(crate) use window::{apply_quick_hide_display, create_fence_window, ensure_mounted_zorder, show_panels, toggle_icons};

/// 因面板双缓冲占满（钩子还没画完已发布的两帧）而推迟的围栏刷新。
/// 等回执到达或重试定时器触发时重新投递，避免覆盖正在绘制的图像缓冲。
static PENDING_REFRESH: LazyLock<Mutex<Vec<u32>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// 取走所有被推迟的刷新 id（托盘窗口收到回执 / 重试定时器触发时调用）
pub(crate) fn take_pending_refreshes() -> Vec<u32> {
    PENDING_REFRESH.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

unsafe fn arm_refresh_retry() {
    unsafe {
        let tray = TRAY_HWND.load(Ordering::Relaxed);
        if tray != 0 {
            let _ = SetTimer(Some(hwnd_from(tray)), TIMER_REFRESH_RETRY, 25, None);
        }
    }
}

unsafe fn present(hwnd: HWND, f: &FenceConfig, frame: &paint::Frame) -> Result<()> {
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return Err(anyhow!("GetDC 失败"));
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmi = bmi_32bpp(frame.w as i32, frame.h as i32);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(mem_dc, HGDIOBJ(bmp.0));
        std::ptr::copy_nonoverlapping(frame.data.as_ptr(), bits as *mut u32, frame.data.len());

        let (ox, oy) = app::window_origin(f);
        let ho = app::app().borrow().host_origin;
        let res = present_layered(hwnd, mem_dc, ox - ho.0, oy - ho.1, frame.w as i32, frame.h as i32);

        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        res.map_err(|e| anyhow!("UpdateLayeredWindow 失败: {e}"))
    }
}

/// 上一次发布给绘制钩子的面板状态（用于计算本轮需要重画的屏幕矩形 + 复用已合成的帧像素）
#[derive(Clone)]
struct PanelPrev {
    rc: RECT,
    epoch: u64,
    bg: Option<Arc<Vec<u32>>>,
    /// 当前这份 bg 是否已经成功写进共享内存（否则下一帧即使几何没变也要补发）
    bg_ready: bool,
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
type FrameCache = HashMap<u32, (FrameKey, Arc<paint::Frame>)>;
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
type BaseCache = HashMap<u32, (BaseKey, Arc<paint::Frame>)>;
static BASE_CACHE: LazyLock<Mutex<BaseCache>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached_base_frame<F: FnOnce() -> paint::Frame>(
    id: u32,
    key: &BaseKey,
    make: F,
) -> Arc<paint::Frame> {
    if let Ok(mut cache) = BASE_CACHE.lock() {
        if let Some((k, fr)) = cache.get(&id)
            && k == key {
                return fr.clone();
            }
        let frame = Arc::new(make());
        cache.insert(id, (key.clone(), frame.clone()));
        return frame;
    }
    Arc::new(make())
}

fn cached_frame<F: FnOnce() -> paint::Frame>(id: u32, key: &FrameKey, make: F) -> Arc<paint::Frame> {
    if let Ok(mut cache) = FRAME_CACHE.lock() {
        if let Some((k, fr)) = cache.get(&id)
            && k == key {
                return fr.clone();
            }
        let frame = Arc::new(make());
        cache.insert(id, (key.clone(), frame.clone()));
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
}
static BODY_CACHE: LazyLock<Mutex<HashMap<u32, BodyCache>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn body_composite<F: FnOnce() -> Vec<u32>>(
    id: u32,
    key: &BodyKey,
    wall: Option<&Wallpaper>,
    make: F,
) -> Arc<Vec<u32>> {
    if let Ok(cache) = BODY_CACHE.lock()
        && let Some(c) = cache.get(&id)
            && &c.key == key {
                return c.data.clone();
            }
    let data = Arc::new(match wall {
        Some(_) => make(),
        None => vec![0xFF20_2028u32; (key.w.max(1) * key.h.max(1)) as usize],
    });
    if let Ok(mut cache) = BODY_CACHE.lock() {
        cache.insert(id, BodyCache { key: key.clone(), data: data.clone() });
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
    // 速隐期间被隐藏的围栏、以及不在当前桌面页的围栏：不渲染、不发布面板、不保留兜底帧，
    // 窗口直接藏起来。速隐排除项（exclude_quick_hide）不在此列，继续按下面 quick_covering 的
    // 自绘分支保持可见；非当前页围栏一律隐藏（即使它是速隐排除项）。
    // Peek 浮空预览期间（`peek_showing`）`fence_quick_hidden` 为 false，全部围栏按正常显示重新
    // 发布 dock 面板；`quick_covering` 只在真正速隐遮盖（非预览）时为 true，决定是否走自绘分支。
    let (mounted_now, quick_covering, hidden_now) = {
        let a = app::app().borrow();
        (
            a.desk.is_some(),
            a.quick_hide_covering(),
            a.fence_quick_hidden(f) || a.fence_page_hidden(f) || a.fence_tab_hidden(f),
        )
    };
    if hidden_now {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        app::app().borrow_mut().frames.remove(&id);
        // 丢掉上一帧面板状态：恢复时按「首次发布」整块重画，避免沿用旧脏区留下残影
        let _ = take_panel_prev(id);
        crate::dock::remove_panel(id);
        // 之前因双缓冲占满被推迟的刷新一并作废（恢复时 switch_active_page / 刷新流程会重新发）
        if let Ok(mut v) = PENDING_REFRESH.lock() {
            v.retain(|&x| x != id);
        }
        return;
    }
    // 当前页围栏恢复显示（切页回来 / 退出速隐）：之前被藏起来的窗口先恢复可见，
    // 挂载态（WS_CHILD）与独立分层窗口都适用；挂载态 Z 序由调用方 ensure_mounted_zorder 校正
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
    }
    // 挂载态面板图像写进共享内存只有双缓冲：钩子还没画完已发布的两帧时再写第三帧，就会
    // 覆盖正在绘制的那份缓冲。新帧宽度与旧描述符的行步长不一致，居中绘制的标题文字被
    // 斜切撕裂，在标题栏两侧闪出白色细线（快速拖动缩放宽度时最容易触发）。
    // 这一帧先记账推迟，等钩子回执或重试定时器到达时重新投递。
    if mounted_now && crate::dock::panel_busy() {
        if let Ok(mut v) = PENDING_REFRESH.lock()
            && !v.contains(&id) {
                v.push(id);
            }
        unsafe { arm_refresh_retry() };
        return;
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
    let mica_tint = if mica { appearance::system_accent() } else { [0, 0, 0] };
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
        let base_frame = cached_base_frame(id, &base_key, || {
            paint::render_fence_base_ex(f, anim_h, &plates)
        });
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
        paint::Frame { w: bw, h: bh, data }
    });
    if mounted_now {
        let (sx, sy) = app::window_origin(f);
        let w = frame.w as i32;
        let vis_h = frame.h as i32;
        let h = f.h.max(TITLE_H);
        let new_rc = RECT { left: sx, top: sy, right: sx + w, bottom: sy + h };
        unsafe {
            // 围栏窗口只作为消息宿主 / 兜底绘制窗口（没有 钩子时才画）；几何跟随围栏矩形
            let mut cur = RECT::default();
            if GetWindowRect(hwnd, &mut cur).is_err() || cur != new_rc {
                let ho = app::app().borrow().host_origin;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    new_rc.left - ho.0,
                    new_rc.top - ho.1,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        let epoch = WALL_EPOCH.load(Ordering::Relaxed);
        // 取出上一帧状态（不保留另一份引用）：下面复用 composed 缓冲时可拿到唯一所有权
        let mut prev = take_panel_prev(id);
        let geom_changed = prev.as_ref().map(|p| p.rc != new_rc).unwrap_or(true);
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
                    // 位置 / 尺寸 / 壁纸变化（首次发布、拖动围栏每次移动）：body 缓存键含坐标，
                    // 每帧都变根本命中不了，走它只会每帧白分配一块主体缓冲再拷贝。直接把整帧
                    // 合成进上一帧复用下来的缓冲。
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
                            (prev.as_ref().map(|p| p.vis_h).unwrap_or(vis_h) - TITLE_H).max(0)
                                as usize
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
        // 面板收起后露出的行要还原成壁纸背景（ListView 自己不会擦）：
        // 只有可见高度小于围栏全高（折叠 / 卷帘中途）时面板才没盖满整块矩形，才需要这张底图。
        // 展开态（vis_h == h）面板帧不透明盖满全块，不必每帧重建壁纸并写进共享内存；
        // 围栏固定不动时（卷帘动画逐帧变高）底图内容不变，直接复用，且只在内容真的重建 /
        // 共享内存里还没有时才拷贝一遍（不再动画每帧都整块 memcpy 进共享内存）。
        let need_bg = vis_h < h || prev.is_none();
        let reused_bg = prev
            .as_ref()
            .and_then(|p| p.bg.clone())
            .filter(|_| {
                !geom_changed
                    && !epoch_changed
                    && prev.as_ref().is_some_and(|p| p.wall_gen == wall_gen)
            });
        let prev_bg_ready = prev.as_ref().is_some_and(|p| p.bg_ready);
        let mut built_bg = false;
        let bg: Option<Arc<Vec<u32>>> = if need_bg {
            match reused_bg.clone() {
                Some(b) => Some(b),
                None => {
                    built_bg = true;
                    let a = app::app().borrow();
                    let nu = (w as usize) * (h as usize);
                    let v = match a.wallpaper.as_ref() {
                        Some(wp) => {
                            let mut v = vec![0u32; nu];
                            wp.blit_opaque(&mut v, sx, sy, w as usize, h as usize);
                            v
                        }
                        None => vec![0xFF20_2028u32; nu],
                    };
                    Some(Arc::new(v))
                }
            }
        } else {
            // 展开态也保留一份仍有效的底图，之后折叠 / 卷帘动画可直接复用
            reused_bg
        };
        let send_bg = bg.is_some() && (built_bg || !prev_bg_ready);
        // 隐藏桌面图标时 DefView 被隐藏，explorer 里的绘制钩子收不到任何绘制回调：
        // 面板改由围栏窗口自绘成「整块壁纸 + 顶部面板帧」的不透明画布，围栏不会跟着消失
        let published = if quick_covering {
            // 面板帧只覆盖顶部 vis_h 行：展开态直接就是整块 w×h，折叠 / 卷帘中途下面露出的
            // 行用同一帧的壁纸底图补满（底图本来就要写，不必再逐像素重建一遍）
            let n = w as usize * h as usize;
            crate::dock::remove_panel(id);
            let mut a = app::app().borrow_mut();
            // 复用上一帧的自绘画布容量，速隐刷新不每帧分配整块 w×h
            let mut full = match a.frames.remove(&id) {
                Some(fr) if fr.w == frame.w && fr.h == h as usize && fr.data.len() == n => fr.data,
                _ => vec![0u32; n],
            };
            if vis_h < h {
                if let Some(b) = bg.as_ref() {
                    full.copy_from_slice(b);
                } else {
                    full.fill(0xFF20_2028);
                }
            }
            full[..composed.len()].copy_from_slice(&composed);
            a.frames.insert(id, paint::Frame { w: frame.w, h: h as usize, data: full });
            false
        } else {
            // 把面板帧写进共享图像区；钩子不可用 / 尺寸超限时退回窗口自绘（frames）
            crate::dock::set_panel(crate::dock::PanelFrame {
                id,
                x: sx,
                y: sy,
                w,
                h,
                vis_h,
                frame: composed.as_slice(),
                bg: if send_bg { bg.as_ref().map(|b| b.as_slice()) } else { None },
            })
        };
        {
            let mut a = app::app().borrow_mut();
            if published {
                a.frames.remove(&id);
            } else if !quick_covering {
                a.frames.insert(id, paint::Frame { w: frame.w, h: frame.h, data: (*composed).clone() });
            }
        }
        // 本轮需要重画的屏幕矩形：
        // - 位置 / 尺寸变了：旧位置让出的条带 + 新面板整块（越过重叠区覆盖新内容）；
        // - 卷帘高度变了：只有新旧标题带与让出/盖住的窄带内容变了，只重画这条带；
        // - 仅标题文字 / 悬停控件 / 显示标题变化：只有标题带那一条发生像素变化，也只重画那条；
        // - 其他（配色 / 透明度 / 尺寸等主体样式）变化：整个围栏矩形。
        let same_body = prev
            .as_ref()
            .and_then(|p| p.frame_key.as_ref())
            .is_some_and(|k| k.same_body_style(&frame_key));
        let same_frame_geom = prev.as_ref().is_some_and(|p| {
            p.rc == new_rc && p.vis_h == vis_h && p.wall_gen == wall_gen && !epoch_changed
        });
        let vis_changed = prev.as_ref().is_some_and(|p| p.vis_h != vis_h);
        let title_top = if edge_top { (vis_h - TITLE_H).max(0) } else { 0 };
        let title_band = RECT {
            left: sx,
            top: sy + title_top,
            right: sx + w,
            bottom: sy + title_top + TITLE_H.min(vis_h),
        };
        let mut dirty: Vec<RECT> = Vec::new();
        match &prev {
            None => dirty.push(new_rc),
            Some(p) => {
                if p.rc != new_rc || epoch_changed {
                    dirty.extend(crate::dock::xor_strips(p.rc, new_rc));
                    dirty.push(new_rc);
                } else if same_body && vis_changed && p.wall_gen == wall_gen {
                    // 卷帘展开 / 收起：主体行不变，旧标题带、新标题带与高度差条带合起来就是
                    // [min(旧,新)-TITLE_H, max(旧,新)) 这一段，不必整块重画整面围栏
                    let lo = (p.vis_h.min(vis_h) - TITLE_H).max(0);
                    let hi = p.vis_h.max(vis_h).min(h);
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
                } else if same_body && same_frame_geom {
                    // 悬停显示菜单/关闭控件、改名逐字刷新、显示/隐藏占位标题：只有标题带在变，
                    // 面板主体与背景完全没动，重画整面围栏纯属浪费
                    dirty.push(title_band);
                } else {
                    dirty.push(new_rc);
                }
            }
        }
        if published {
            unsafe {
                for r in &mut dirty {
                    let _ = windows::Win32::Graphics::Gdi::InflateRect(r, 1, 1);
                }
                let _ = crate::dock::request_redraw(crate::dock::Dirty::Rects(dirty));
            }
        } else {
            // 兜底路径：钩子不可用（注入失败）或围栏过大，由窗口自己的 WM_PAINT 画 a.frames 里的面板
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
                let _ = UpdateWindow(hwnd);
            }
        }
        let bg_ready = published && bg.is_some() && (send_bg || prev_bg_ready);
        set_panel_prev(
            id,
            PanelPrev {
                rc: new_rc,
                epoch,
                bg,
                bg_ready,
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
            // 拖放滑动补间（若还在跑）一并收尾，钉子延后撤
            a.slides_hold = None;
            if !a.slides.is_empty() {
                let slides = std::mem::take(&mut a.slides);
                let moves: Vec<(i32, i32, i32)> =
                    slides.iter().map(|s| (s.idx, s.to.0, s.to.1)).collect();
                a.submit_moves(&moves);
                a.clear_pin_group(crate::dock::PIN_GROUP_SLIDE);
            }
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

