//! 设置窗口绘制：深色侧边栏 + 卡片式内容页（GDI 双缓冲），12 页：欢迎 / 外观 / 图标 / 卷折 /
//! 隐私 / 页面 / 规则 / 布局 / 行为 / 门户 / 更新 / 关于。
//! 每次绘制同时刷新 `st.hits` 命中区与各滑块轨道矩形，供输入分发复用。

use super::*;
use crate::config::PALETTE;
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DC_BRUSH,
    DC_PEN, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DrawTextW, Ellipse, GetStockObject,
    GetTextExtentPoint32W, HGDIOBJ, OUT_DEFAULT_PRECIS, RoundRect, SetBkMode,
    SetDCBrushColor, SetDCPenColor, SetTextColor, TRANSPARENT,
};

mod pages_welcome;
mod pages_personalize;
mod pages_icons;
mod pages_rollup;
mod pages_privacy;
mod pages_pages;
mod pages_rules;
mod pages_layout;
mod pages_behavior;
mod pages_portals;
mod pages_update;
mod pages_about;
use pages_welcome::draw_welcome;
use pages_personalize::draw_personalize;
use pages_icons::draw_icons;
use pages_rollup::draw_rollup;
use pages_privacy::draw_privacy;
use pages_pages::draw_pages;
use pages_rules::draw_rules;
use pages_layout::draw_layout;
use pages_behavior::draw_behavior;
use pages_portals::draw_portals;
use pages_update::draw_update;
use pages_about::draw_about;

/// 设置窗口界面配色（浅色 / 深色两套），由 config.settings.theme 决定实际使用哪套
#[derive(Clone, Copy)]
pub(crate) struct Theme {
    pub dark: bool,
    bg: [u8; 3],
    sidebar_bg: [u8; 3],
    sidebar_line: [u8; 3],
    card_bg: [u8; 3],
    card_border: [u8; 3],
    row_bg: [u8; 3],
    row_hover: [u8; 3],
    row_border: [u8; 3],
    text: [u8; 3],
    text_dim: [u8; 3],
    text_muted: [u8; 3],
    text_soft: [u8; 3],
    text_nav: [u8; 3],
    accent: [u8; 3],
    accent_soft: [u8; 3],
    accent_hover: [u8; 3],
    accent_text: [u8; 3],
    nav_sel: [u8; 3],
    nav_hover: [u8; 3],
    footer_line: [u8; 3],
    footer_text: [u8; 3],
    danger: [u8; 3],
    green: [u8; 3],
    track: [u8; 3],
    toggle_off_hover: [u8; 3],
    knob: [u8; 3],
    knob_strong: [u8; 3],
    btn_bg: [u8; 3],
    btn_border: [u8; 3],
    btn_hover_bg: [u8; 3],
    btn_hover_border: [u8; 3],
    btn_disabled_bg: [u8; 3],
    btn_disabled_border: [u8; 3],
    chip_hover_border: [u8; 3],
    sep_line: [u8; 3],
    rule_fallback: [u8; 3],
    rule_outline: [u8; 3],
    danger_bg: [u8; 3],
    danger_bg_hover: [u8; 3],
    danger_border: [u8; 3],
    pub edit_bg: [u8; 3],
    pub edit_fg: [u8; 3],
    input_border: [u8; 3],
}

impl Theme {
    fn dark() -> Self {
        Self {
            dark: true,
            bg: [22, 25, 31],
            sidebar_bg: [16, 18, 23],
            sidebar_line: [30, 34, 42],
            card_bg: [30, 34, 42],
            card_border: [45, 51, 61],
            row_bg: [24, 28, 36],
            row_hover: [33, 38, 48],
            row_border: [40, 46, 57],
            text: [240, 243, 248],
            text_dim: [160, 170, 184],
            text_muted: [112, 122, 136],
            text_soft: [206, 216, 230],
            text_nav: [202, 210, 222],
            accent: [72, 148, 255],
            accent_soft: [36, 62, 104],
            accent_hover: [102, 168, 255],
            accent_text: [150, 196, 255],
            nav_sel: [36, 43, 56],
            nav_hover: [26, 31, 41],
            footer_line: [32, 36, 44],
            footer_text: [86, 95, 110],
            danger: [234, 106, 106],
            green: [96, 200, 138],
            track: [56, 63, 76],
            toggle_off_hover: [74, 82, 98],
            knob: [232, 238, 248],
            knob_strong: [255, 255, 255],
            btn_bg: [38, 44, 56],
            btn_border: [45, 51, 61],
            btn_hover_bg: [50, 57, 72],
            btn_hover_border: [74, 86, 108],
            btn_disabled_bg: [42, 46, 55],
            btn_disabled_border: [52, 58, 70],
            chip_hover_border: [70, 82, 102],
            sep_line: [42, 47, 58],
            rule_fallback: [110, 118, 132],
            rule_outline: [230, 236, 244],
            danger_bg: [50, 38, 43],
            danger_bg_hover: [78, 44, 48],
            danger_border: [84, 56, 62],
            edit_bg: [20, 23, 28],
            edit_fg: [238, 241, 246],
            input_border: [52, 58, 70],
        }
    }

    fn light() -> Self {
        Self {
            dark: false,
            bg: [243, 245, 249],
            sidebar_bg: [235, 238, 244],
            sidebar_line: [220, 225, 233],
            card_bg: [255, 255, 255],
            card_border: [222, 227, 235],
            row_bg: [246, 248, 251],
            row_hover: [234, 240, 248],
            row_border: [226, 231, 239],
            text: [24, 30, 40],
            text_dim: [86, 97, 112],
            text_muted: [128, 138, 153],
            text_soft: [62, 72, 88],
            text_nav: [72, 84, 100],
            accent: [40, 122, 240],
            accent_soft: [222, 234, 254],
            accent_hover: [72, 145, 250],
            accent_text: [26, 100, 220],
            nav_sel: [219, 228, 242],
            nav_hover: [227, 232, 241],
            footer_line: [222, 227, 235],
            footer_text: [148, 157, 170],
            danger: [206, 58, 58],
            green: [30, 146, 86],
            track: [206, 213, 223],
            toggle_off_hover: [184, 192, 204],
            knob: [255, 255, 255],
            knob_strong: [255, 255, 255],
            btn_bg: [255, 255, 255],
            btn_border: [214, 221, 231],
            btn_hover_bg: [235, 241, 250],
            btn_hover_border: [186, 199, 218],
            btn_disabled_bg: [236, 239, 244],
            btn_disabled_border: [224, 228, 235],
            chip_hover_border: [168, 182, 204],
            sep_line: [230, 234, 241],
            rule_fallback: [148, 156, 170],
            rule_outline: [255, 255, 255],
            danger_bg: [253, 236, 236],
            danger_bg_hover: [251, 219, 219],
            danger_border: [240, 196, 196],
            edit_bg: [255, 255, 255],
            edit_fg: [24, 30, 40],
            input_border: [198, 206, 218],
        }
    }
}

/// 读取 Windows「应用使用浅色模式」偏好（注册表缺失时按浅色处理）
pub(super) fn system_prefers_light() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let Ok(key) = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
    else {
        return true;
    };
    match key.get_value::<u32, _>("AppsUseLightTheme") {
        Ok(v) => v != 0,
        Err(_) => true,
    }
}

/// 按配置里的主题模式（浅色 / 深色 / 跟随系统）返回实际使用的配色
pub(super) fn resolve_theme() -> Theme {
    let mode = app::app()
        .try_borrow()
        .map(|a| a.cfg.settings.theme)
        .unwrap_or_default();
    let dark = match mode {
        crate::config::ThemeMode::Light => false,
        crate::config::ThemeMode::Dark => true,
        crate::config::ThemeMode::System => !system_prefers_light(),
    };
    if dark {
        Theme::dark()
    } else {
        Theme::light()
    }
}

fn rgb(c: [u8; 3]) -> COLORREF {
    COLORREF(c[0] as u32 | ((c[1] as u32) << 8) | ((c[2] as u32) << 16))
}

fn font(px: i32, bold: bool) -> HFONT {
    use std::sync::Mutex;
    static CACHE: OnceLock<Mutex<Vec<((i32, bool), isize)>>> = OnceLock::new();
    let m = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut g = match m.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some((_, h)) = g.iter().find(|(k, _)| *k == (px, bold)) {
        return HFONT(*h as *mut c_void);
    }
    let face = to_wide("Microsoft YaHei UI");
    let h = unsafe {
        CreateFontW(
            -px.max(8),
            0,
            0,
            0,
            if bold { 700 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        )
    };
    g.push(((px, bold), h.0 as isize));
    h
}

fn fill_rect(hdc: HDC, r: RECT, c: [u8; 3]) {
    unsafe {
        // 用 DC 自带的库存画刷改色填充，不每块矩形创建 / 销毁一个 GDI 画刷
        let brush = GetStockObject(DC_BRUSH);
        let old = SelectObject(hdc, brush);
        let _ = SetDCBrushColor(hdc, rgb(c));
        let _ = FillRect(hdc, &r, windows::Win32::Graphics::Gdi::HBRUSH(brush.0));
        SelectObject(hdc, old);
    }
}

/// 用 DC 自带的库存画刷 / 画笔（DC_BRUSH / DC_PEN）画圆角矩形：Set*Color 改色即可，
/// 不创建任何 GDI 对象——拖滑杆时每个鼠标移动都会整窗重绘几十个控件，句柄抖动为零。
fn fill_round(hdc: HDC, r: RECT, radius: i32, fill: [u8; 3], border: Option<[u8; 3]>) {
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        let pen = GetStockObject(DC_PEN);
        let ob = SelectObject(hdc, brush);
        let op = SelectObject(hdc, pen);
        let _ = SetDCBrushColor(hdc, rgb(fill));
        let _ = SetDCPenColor(hdc, rgb(border.unwrap_or(fill)));
        let d = (radius.max(0) * 2).max(1);
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, d, d);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
    }
}

fn fill_circle(hdc: HDC, cx: i32, cy: i32, radius: i32, fill: [u8; 3], border: Option<[u8; 3]>) {
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        let pen = GetStockObject(DC_PEN);
        let ob = SelectObject(hdc, brush);
        let op = SelectObject(hdc, pen);
        let _ = SetDCBrushColor(hdc, rgb(fill));
        let _ = SetDCPenColor(hdc, rgb(border.unwrap_or(fill)));
        let _ = Ellipse(hdc, cx - radius, cy - radius, cx + radius, cy + radius);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
    }
}

fn flags(a: DRAW_TEXT_FORMAT, b: DRAW_TEXT_FORMAT, c: DRAW_TEXT_FORMAT) -> DRAW_TEXT_FORMAT {
    DRAW_TEXT_FORMAT(a.0 | b.0 | c.0)
}

/// 在 r 内绘制单行文本（垂直居中默认由调用方决定的 flags 控制）
/// 短文本用栈上 UTF-16 缓冲，避免每次文字绘制都分配一个 `Vec<u16>`
fn with_u16<R>(s: &str, f: impl FnOnce(&mut [u16]) -> R) -> R {
    let mut buf = [0u16; 128];
    let mut n = 0usize;
    let mut overflow = false;
    for u in s.encode_utf16() {
        if n < buf.len() {
            buf[n] = u;
            n += 1;
        } else {
            overflow = true;
            break;
        }
    }
    if overflow {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        f(&mut v)
    } else {
        f(&mut buf[..n])
    }
}

fn text(hdc: HDC, s: &str, r: RECT, px: i32, bold: bool, color: [u8; 3], f: DRAW_TEXT_FORMAT) -> i32 {
    with_u16(s, |w| unsafe {
        let mut rc = r;
        let fo = SelectObject(hdc, HGDIOBJ(font(px, bold).0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, rgb(color));
        let n = DrawTextW(hdc, w, &mut rc, f);
        SelectObject(hdc, fo);
        n
    })
}

fn text_w(hdc: HDC, s: &str, px: i32, bold: bool) -> i32 {
    with_u16(s, |w| unsafe {
        let fo = SelectObject(hdc, HGDIOBJ(font(px, bold).0));
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, w, &mut sz);
        SelectObject(hdc, fo);
        sz.cx
    })
}

fn push_hit(st: &mut SettingsState, rect: RECT, act: Act) {
    st.hits.push(Hit { rect, act });
}

/// 原生 EDIT 输入框没有边框，在父窗口里画一圈 1px 外框，让输入框在卡片上有明确边界
fn edit_frame(st: &mut SettingsState, hdc: HDC, x: i32, y: i32, w: i32, h: i32) {
    let th = st.theme;
    fill_rect(hdc, st.srect(x - 1, y - 1, w + 2, h + 2), th.input_border);
}

fn hovered(st: &SettingsState, act: Act) -> bool {
    st.hover == Some(act)
}

// ---------------------------------------------------------------- 公共控件

fn card(st: &mut SettingsState, hdc: HDC, x: i32, y: i32, w: i32, h: i32, title: &str) {
    let th = st.theme;
    let r = st.srect(x, y, w, h);
    fill_round(hdc, r, st.s(10), th.card_bg, Some(th.card_border));
    let tr = st.srect(x + 24, y + 14, w - 48, 28);
    text(
        hdc,
        title,
        tr,
        st.s(16),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
}

fn toggle(st: &mut SettingsState, hdc: HDC, x: i32, y: i32, on: bool, act: Act) {
    let th = st.theme;
    let (w, h) = (46, 24);
    let r = st.srect(x, y, w, h);
    let rad = (r.bottom - r.top) / 2;
    let track = if on {
        if hovered(st, act) { th.accent_hover } else { th.accent }
    } else if hovered(st, act) {
        th.toggle_off_hover
    } else {
        th.track
    };
    fill_round(hdc, r, rad, track, None);
    let kr = st.s(9);
    let cx = if on { r.right - rad } else { r.left + rad };
    let cy = (r.top + r.bottom) / 2;
    fill_circle(hdc, cx, cy, kr, th.knob, None);
    let hit = st.srect(x - 10, y - 8, w + 20, h + 16);
    push_hit(st, hit, act);
}

fn slider(st: &mut SettingsState, hdc: HDC, x: i32, y: i32, w: i32, t: f32, act: Act) -> RECT {
    let th = st.theme;
    let t = t.clamp(0.0, 1.0);
    let (x, y, w) = (st.s(x), st.s(y), st.s(w));
    let track = RECT { left: x, top: y, right: x + w, bottom: y + st.s(6) };
    fill_round(hdc, track, st.s(3), th.track, None);
    let fill_w = (t.clamp(0.0, 1.0) * w as f32).round() as i32;
    if fill_w > 1 {
        let fr = RECT { left: x, top: y, right: x + fill_w, bottom: y + st.s(6) };
        fill_round(hdc, fr, st.s(3), th.accent, None);
    }
    let kx = x + fill_w;
    let ky = y + st.s(3);
    let kr = st.s(9);
    fill_circle(
        hdc,
        kx,
        ky,
        if hovered(st, act) || st.dragging == Some(match act { Act::Slider(k) => k, _ => SliderKind::Opacity }) {
            kr + st.s(1)
        } else {
            kr
        },
        if hovered(st, act) { th.knob_strong } else { th.knob },
        Some(th.accent),
    );
    let hit = RECT {
        left: x - st.s(10),
        top: y - st.s(14),
        right: x + w + st.s(10),
        bottom: y + st.s(20),
    };
    push_hit(st, hit, act);
    track
}

fn button(
    st: &mut SettingsState,
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    label: &str,
    primary: bool,
    enabled: bool,
    act: Act,
) {
    let th = st.theme;
    let r = st.srect(x, y, w, h);
    let hov = enabled && hovered(st, act);
    let (fill, border, fg) = if !enabled {
        (th.btn_disabled_bg, Some(th.btn_disabled_border), th.text_muted)
    } else if primary {
        (
            if hov { th.accent_hover } else { th.accent },
            None,
            [255, 255, 255],
        )
    } else if hov {
        (th.btn_hover_bg, Some(th.btn_hover_border), th.text)
    } else {
        (th.btn_bg, Some(th.btn_border), th.text)
    };
    fill_round(hdc, r, st.s(8), fill, border);
    let tr = RECT { left: r.left + st.s(6), top: r.top, right: r.right - st.s(6), bottom: r.bottom };
    text(
        hdc,
        label,
        tr,
        st.s(if primary { 14 } else { 13 }),
        true,
        fg,
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
    );
    if enabled {
        push_hit(st, r, act);
    }
}

fn chip(
    st: &mut SettingsState,
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    label: &str,
    selected: bool,
    act: Act,
) {
    let th = st.theme;
    let r = st.srect(x, y, w, h);
    let hov = hovered(st, act);
    let (fill, border, fg) = if selected {
        (th.accent_soft, Some(th.accent), th.text)
    } else if hov {
        (th.row_hover, Some(th.chip_hover_border), th.text)
    } else {
        (th.row_bg, Some(th.card_border), th.text_dim)
    };
    fill_round(hdc, r, st.s(8), fill, border);
    let tr = RECT { left: r.left + st.s(4), top: r.top, right: r.right - st.s(4), bottom: r.bottom };
    text(
        hdc,
        label,
        tr,
        st.s(13),
        selected,
        fg,
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    push_hit(st, r, act);
}

fn fence_label(title: &str) -> String {
    let t = title.trim();
    if t.is_empty() { "未命名围栏".to_string() } else { t.to_string() }
}

// ---------------------------------------------------------------- 主入口

/// 拖动滑杆时真正会变化的屏幕区域（轨道 / 数值标签 / 实时预览）：
/// 只失效这块区域，免去每次鼠标移动都整窗重画与整窗 BitBlt
pub(super) fn slider_dirty_rect(st: &SettingsState, kind: SliderKind) -> RECT {
    match kind {
        SliderKind::Opacity | SliderKind::Hue | SliderKind::Saturation | SliderKind::Brightness => {
            // 左侧外观卡片（范围 / 色块 / 四个滑杆）与右侧实时预览都随拖动变化
            let a = st.srect(260, 112, 432, 526);
            let b = st.srect(716, 112, 232, 214);
            RECT {
                left: a.left.min(b.left),
                top: a.top.min(b.top),
                right: a.right.max(b.right),
                bottom: a.bottom.max(b.bottom),
            }
        }
        SliderKind::HoverPad => st.srect(284, 232, 640, 98),
    }
}

pub(super) fn paint_settings(st: &mut SettingsState, hdc: HDC, cw: i32, ch: i32) {
    let th = st.theme;
    // 清理可能已失效的选中项
    if let Ok(a) = app::app().try_borrow() {
        if let Some(id) = st.personal_target {
            if a.fence(id).is_none() {
                st.personal_target = None;
            }
        }
        if let Some(id) = st.rule_fence {
            if a.fence(id).is_none() {
                st.rule_fence = None;
            }
        }
        if st.rule_fence.is_none() {
            st.rule_fence = a.cfg.fences.first().map(|f| f.id);
        }
    }
    st.hits.clear();
    fill_rect(hdc, RECT { left: 0, top: 0, right: cw, bottom: ch }, th.bg);
    draw_sidebar(st, hdc, ch);
    let cx = SIDEBAR_W + 32;
    let right = WIN_W - 32;
    let page = st.page;
    let hr = st.srect(cx, 22, right - cx, 42);
    text(
        hdc,
        page.heading(),
        hr,
        st.s(26),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    let sr = st.srect(cx, 64, right - cx, 28);
    text(
        hdc,
        page.subtitle(),
        sr,
        st.s(13),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    match page {
        Page::Welcome => draw_welcome(st, hdc),
        Page::Personalize => draw_personalize(st, hdc),
        Page::Icons => draw_icons(st, hdc),
        Page::Rollup => draw_rollup(st, hdc),
        Page::Privacy => draw_privacy(st, hdc),
        Page::Pages => draw_pages(st, hdc),
        Page::Rules => draw_rules(st, hdc),
        Page::Layout => draw_layout(st, hdc),
        Page::Behavior => draw_behavior(st, hdc),
        Page::Portals => draw_portals(st, hdc),
        Page::Update => draw_update(st, hdc),
        Page::About => draw_about(st, hdc),
    }
}

// ---------------------------------------------------------------- 侧边栏

/// 每页导航图标的（底板配色, 图形编号）；测试据此保证 12 页图标互不重复
fn nav_style(page: Page) -> ([u8; 3], i32) {
    match page {
        Page::Welcome => ([72, 148, 255], 7),
        Page::Personalize => ([222, 96, 154], 0),
        Page::Icons => ([80, 164, 214], 8),
        Page::Rollup => ([64, 176, 186], 1),
        Page::Privacy => ([198, 110, 92], 9),
        Page::Pages => ([214, 110, 84], 6),
        Page::Rules => ([228, 156, 64], 2),
        Page::Layout => ([124, 116, 220], 4),
        Page::Behavior => ([92, 196, 126], 3),
        Page::Portals => ([54, 150, 170], 10),
        Page::Update => ([100, 126, 210], 11),
        Page::About => ([132, 138, 152], 5),
    }
}

/// 侧边栏 12 个页面的导航图标：每个页面一个彩色圆角底板 + 白色简笔图形
fn nav_icon(hdc: HDC, px: i32, py: i32, size: i32, page: Page) {
    let (tile, shape) = nav_style(page);
    fill_round(hdc, RECT { left: px, top: py, right: px + size, bottom: py + size }, size / 5, tile, None);
    let w = [240, 244, 250];
    let (u, m) = (size / 10, size / 4);
    let c = size / 2;
    match shape {
        0 => {
            // 调色板：实心白圆 + 三个色点
            fill_circle(hdc, px + c, py + c, size / 3, w, None);
            fill_circle(hdc, px + c - m, py + c - m / 2, m / 2, [222, 96, 154], None);
            fill_circle(hdc, px + c + m, py + c - m, m / 2, [56, 132, 246], None);
            fill_circle(hdc, px + c, py + c + m, m / 2, [64, 176, 186], None);
        }
        1 => {
            // 卷折：上方横条 + 下方小面板
            fill_round(
                hdc,
                RECT { left: px + size / 4, top: py + size / 4, right: px + size - size / 4, bottom: py + size / 4 + m / 2 + 1 },
                2,
                w,
                None,
            );
            fill_round(
                hdc,
                RECT { left: px + size / 4, top: py + size / 2, right: px + size - size / 4, bottom: py + size - size / 4 },
                2,
                w,
                None,
            );
        }
        2 => {
            // 漏斗 / 规则
            fill_round(
                hdc,
                RECT { left: px + size / 4, top: py + size / 4, right: px + size - size / 4, bottom: py + size / 4 + m / 2 + 1 },
                2,
                w,
                None,
            );
            fill_round(
                hdc,
                RECT { left: px + size / 2 - u / 2, top: py + size / 2, right: px + size / 2 + u / 2, bottom: py + size - size / 4 },
                1,
                w,
                None,
            );
        }
        4 => {
            // 布局：2×2 小方块网格
            let s2 = (size * 5 / 14).max(3);
            let m = size * 3 / 14;
            let far = size - m - s2;
            for (ox, oy) in [(m, m), (far, m), (m, far), (far, far)] {
                fill_round(
                    hdc,
                    RECT { left: px + ox, top: py + oy, right: px + ox + s2, bottom: py + oy + s2 },
                    2,
                    w,
                    None,
                );
            }
        }
        3 => {
            // 行为：三行条
            let x1 = px + size / 4;
            let x2 = px + size - size / 4;
            for (i, frac) in [0.75f32, 1.0, 0.55].iter().enumerate() {
                let yy = py + size / 4 + i as i32 * (size / 5);
                let xr = x1 + ((x2 - x1) as f32 * frac) as i32;
                fill_round(hdc, RECT { left: x1, top: yy, right: xr, bottom: yy + m / 2 + 1 }, 2, w, None);
            }
        }
        6 => {
            // 页面：叠放的两张卡片（后一张 + 前一张）
            let a = size / 4;
            let b = size * 3 / 4;
            let off = (size / 9).max(2);
            fill_round(
                hdc,
                RECT { left: px + a + off, top: py + a, right: px + b + off, bottom: py + b },
                2,
                [206, 214, 226],
                None,
            );
            fill_round(
                hdc,
                RECT { left: px + a, top: py + a + off, right: px + b, bottom: py + b + off },
                2,
                w,
                None,
            );
        }
        7 => {
            // 欢迎：中心星光（圆点 + 四向短光芒）
            fill_circle(hdc, px + c, py + c, size / 6, w, None);
            let ray = (size / 12).max(1);
            fill_round(hdc, RECT { left: px + c - ray, top: py + size / 6, right: px + c + ray, bottom: py + size / 4 }, 1, w, None);
            fill_round(hdc, RECT { left: px + c - ray, top: py + size * 3 / 4, right: px + c + ray, bottom: py + size * 5 / 6 }, 1, w, None);
            fill_round(hdc, RECT { left: px + size / 6, top: py + c - ray, right: px + size / 4, bottom: py + c + ray }, 1, w, None);
            fill_round(hdc, RECT { left: px + size * 3 / 4, top: py + c - ray, right: px + size * 5 / 6, bottom: py + c + ray }, 1, w, None);
        }
        8 => {
            // 图标：白色圆角方块 + 右下角小圆点
            let a = size / 4;
            let b = size - a;
            fill_round(
                hdc,
                RECT { left: px + a, top: py + a, right: px + b, bottom: py + b },
                (size / 9).max(2),
                w,
                None,
            );
            fill_circle(hdc, px + b - size / 6, py + b - size / 6, (size / 12).max(1), tile, None);
        }
        9 => {
            // 隐私：挂锁（锁身 + 锁梁）
            fill_round(
                hdc,
                RECT { left: px + size / 2 - m / 2 - 1, top: py + size / 5, right: px + size / 2 + m / 2 + 1, bottom: py + size / 2 },
                (m / 2).max(2),
                w,
                None,
            );
            fill_round(
                hdc,
                RECT { left: px + size / 2 - m / 2 - 1, top: py + size / 4, right: px + size / 2 + m / 2 + 1, bottom: py + size / 2 },
                (m / 4).max(1),
                tile,
                None,
            );
            fill_round(
                hdc,
                RECT { left: px + size / 5, top: py + size / 2 - 1, right: px + size * 4 / 5, bottom: py + size * 4 / 5 + 1 },
                (size / 9).max(2),
                w,
                None,
            );
        }
        10 => {
            // 门户：文件夹（左上方标签 + 主体）
            fill_round(
                hdc,
                RECT { left: px + size / 5, top: py + size / 4, right: px + size / 2 + 1, bottom: py + size / 2 },
                (size / 14).max(1),
                w,
                None,
            );
            fill_round(
                hdc,
                RECT { left: px + size / 5, top: py + size / 3, right: px + size * 4 / 5, bottom: py + size * 3 / 4 },
                (size / 10).max(2),
                w,
                None,
            );
        }
        11 => {
            // 更新：刷新环（白环 + 缺口 + 箭头圆点）
            fill_circle(hdc, px + c, py + c, size / 3, w, None);
            fill_circle(hdc, px + c + size / 14, py + c + size / 14, size / 5, tile, None);
            fill_circle(hdc, px + size * 3 / 4 - size / 12, py + size / 4 + size / 14, (size / 11).max(1), w, None);
        }
        _ => {
            // 关于：白色圆 + 深色 i
            fill_circle(hdc, px + c, py + c, size / 3, w, None);
            fill_circle(hdc, px + c, py + c - size / 6, size / 14, tile, None);
            fill_round(
                hdc,
                RECT { left: px + c - size / 18, top: py + c - size / 14, right: px + c + size / 18, bottom: py + c + size / 5 },
                1,
                tile,
                None,
            );
        }
    }
}

fn draw_sidebar(st: &mut SettingsState, hdc: HDC, ch: i32) {
    let th = st.theme;
    let sb = st.srect(0, 0, SIDEBAR_W, WIN_H);
    fill_rect(hdc, sb, th.sidebar_bg);
    // 分隔竖线
    fill_rect(
        hdc,
        RECT { left: sb.right - 1, top: 0, right: sb.right, bottom: ch },
        th.sidebar_line,
    );
    // 品牌区
    let logo = st.srect(22, 24, 34, 34);
    fill_round(hdc, logo, st.s(8), th.accent, None);
    text(
        hdc,
        "C",
        logo,
        st.s(20),
        true,
        [255, 255, 255],
        flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "Corral",
        st.srect(66, 22, 130, 24),
        st.s(18),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "桌面围栏",
        st.srect(67, 44, 130, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    // 导航项：12 页，项高 36 / 间距 40（86..562，完整落在底部版本信息上方）
    for (i, p) in Page::ALL.iter().enumerate() {
        let y = NAV_Y + i as i32 * NAV_PITCH;
        let act = Act::Nav(*p);
        let r = st.srect(12, y, SIDEBAR_W - 24, NAV_H);
        let selected = st.page == *p;
        if selected {
            fill_round(hdc, r, st.s(8), th.nav_sel, None);
            fill_round(hdc, st.srect(12, y + 8, 3, NAV_H - 16), st.s(1), th.accent, None);
        } else if hovered(st, act) {
            fill_round(hdc, r, st.s(8), th.nav_hover, None);
        }
        let icon_px = st.s(20);
        nav_icon(hdc, r.left + st.s(14), (r.top + r.bottom - icon_px) / 2, icon_px, *p);
        let tr = st.srect(12 + 44, y, SIDEBAR_W - 24 - 50, NAV_H);
        text(
            hdc,
            p.title(),
            tr,
            st.s(14),
            selected,
            if selected { th.text } else { th.text_nav },
            flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
        );
        push_hit(st, r, act);
    }
    // 底部版本信息
    fill_rect(
        hdc,
        st.srect(22, WIN_H - 66, SIDEBAR_W - 44, 1),
        th.footer_line,
    );
    text(
        hdc,
        &format!("Corral v{}", env!("CARGO_PKG_VERSION")),
        st.srect(24, WIN_H - 54, SIDEBAR_W - 40, 18),
        st.s(11),
        false,
        th.text_muted,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        "Rust · Win32",
        st.srect(24, WIN_H - 36, SIDEBAR_W - 40, 18),
        st.s(10),
        false,
        th.footer_text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
}

// ---------------------------------------------------------------- 个性化页


fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

// ---------------------------------------------------------------- 卷折页


// ---------------------------------------------------------------- 规则页


// ---------------------------------------------------------------- 行为页

fn toggle_row(
    st: &mut SettingsState,
    hdc: HDC,
    y: i32,
    title: &str,
    desc: &str,
    on: bool,
    act: Act,
) {
    let th = st.theme;
    text(
        hdc,
        title,
        st.srect(284, y, 560, 24),
        st.s(14),
        true,
        th.text,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER),
    );
    text(
        hdc,
        desc,
        st.srect(284, y + 24, 570, 20),
        st.s(12),
        false,
        th.text_dim,
        flags(DT_LEFT, DT_SINGLELINE, DT_VCENTER | DT_END_ELLIPSIS),
    );
    toggle(st, hdc, 886, y + 2, on, act);
}


/// 侧边栏导航项起始 y / 项间距 / 项高（12 项总高 440，底部余量足够放版本信息）
const NAV_Y: i32 = 86;
const NAV_PITCH: i32 = 40;
const NAV_H: i32 = 36;

/// 方形勾选框（隐私页「从速隐排除」列表用）：已勾选为强调色底 + 白色 ✓
fn checkbox(st: &mut SettingsState, hdc: HDC, x: i32, y: i32, checked: bool, act: Act) {
    let th = st.theme;
    let r = st.srect(x, y, 20, 20);
    let hov = hovered(st, act);
    let (fill, border) = if checked {
        (if hov { th.accent_hover } else { th.accent }, th.accent)
    } else if hov {
        (th.row_hover, th.chip_hover_border)
    } else {
        (th.row_bg, th.card_border)
    };
    fill_round(hdc, r, st.s(5), fill, Some(border));
    if checked {
        text(
            hdc,
            "✓",
            r,
            st.s(13),
            true,
            [255, 255, 255],
            flags(DT_CENTER, DT_SINGLELINE, DT_VCENTER),
        );
    }
}

// ---------------------------------------------------------------- 关于页

#[cfg(test)]
mod tests {
    use super::*;

    /// 12 个页面的侧边栏导航项必须落在品牌区与底部版本信息之间，且整行可点击
    #[test]
    fn sidebar_nav_fits_twelve_pages_between_header_and_footer() {
        assert_eq!(Page::ALL.len(), 12);
        let top = NAV_Y;
        let last_bottom = NAV_Y + (Page::ALL.len() as i32 - 1) * NAV_PITCH + NAV_H;
        assert!(top >= 80, "第一项不要压到品牌区");
        assert!(last_bottom <= WIN_H - 74, "最后一项必须留在底部版本分隔线（{}）之上", WIN_H - 66);
        for i in 0..Page::ALL.len() {
            let y = NAV_Y + i as i32 * NAV_PITCH;
            let next_y = y + NAV_PITCH;
            assert!(y + NAV_H <= next_y, "相邻导航项命中区不能重叠");
        }
    }

    #[test]
    fn nav_icon_shape_is_defined_for_every_page() {
        // 每个页面都有各自不同的配色（保证 12 个导航图标可区分）
        let mut tiles: Vec<[u8; 3]> = Vec::new();
        for p in Page::ALL {
            let (tile, shape) = nav_style(p);
            assert!((0..=11).contains(&shape), "页面 {p:?} 的导航图形编号越界");
            assert!(!tiles.contains(&tile), "页面 {p:?} 的导航图标配色与其它页面重复");
            tiles.push(tile);
        }
    }
}
