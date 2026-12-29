//! 松手过渡期的图标定格：截帧、分层浮窗、定时清理与过期浮窗回收。

use crate::*;

// ---------------------------------------------------------------- 松手过渡期的图标定格
//
// Explorer 在 `SelectAndPositionItems` 之后会做一段原生移动补间（~200-450ms）：这期间它的
// 重绘帧只发 PRE/POSTPAINT，不再给被移动的项发 ITEMPREPAINT，并且先把目标区域擦成空白，
// 然后才把真实图标画到新位置 —— 观感就是松手后快捷方式先消失一会儿再出现。
// 拖动期间每一帧的钉住绘制已经包含了目标位置上「面板 + 图标」的最终像素：这里在每帧
// POSTPAINT 结束时把那块像素截下来（GHOSTS），等钉子撤掉、Explorer 还在补间时把这块像素
// 原样贴回面板上方，直到 Explorer 恢复对该项的正常 ITEMPREPAINT 为止（随后它自己画真实图标）。

#[derive(Clone)]
pub(crate) struct Ghost {
    pub(crate) spec: usize,
    /// ListView 客户区坐标（本机与屏幕坐标一致）
    pub(crate) rect: RECT,
    pub(crate) w: i32,
    pub(crate) h: i32,
    /// 截下的像素只读共享：PREPAINT 兜底贴图 / 浮窗更新 / 列表视图补画都频繁克隆 Ghost，
    /// 用 Arc 避免每帧整块 memcpy 几百 KB 的定格像素
    pub(crate) px: Arc<Vec<u32>>,
}
pub(crate) static GHOSTS: Mutex<Vec<Ghost>> = Mutex::new(Vec::new());
/// GHOSTS 是否有内容（无锁快路径）：逐项绘制回调不能为每颗图标都锁一次空 GHOSTS
pub(crate) static GHOST_ANY: AtomicBool = AtomicBool::new(false);
/// 本帧钉住绘制过的项（spec, 目标矩形），POSTPAINT 用来截取像素
pub(crate) static FRAME_TARGETS: Mutex<Vec<(usize, RECT)>> = Mutex::new(Vec::new());
pub(crate) static GHOST_TICK: AtomicU64 = AtomicU64::new(0);
/// 钉子撤掉后定格像素最多再保留多久（毫秒）；到点必须清掉，否则没有后续重绘触发时
/// 顶层浮窗会永远停在屏幕上（折叠态的图标残影）
pub(crate) const GHOST_GRACE_MS: u64 = 700;
pub(crate) const GHOST_TIMER_ID: usize = 0x4347;
/// 本 DLL 的消息窗口（定时器挂在它上面）
pub(crate) static DOCK_WND: AtomicIsize = AtomicIsize::new(0);
/// 每个定格浮窗复用的分层窗口资源：DC + DIB 只在尺寸变化时重建，
/// 拖动期间每帧只覆盖像素并 UpdateLayeredWindow，不再反复 Create/Delete DC 与位图
#[derive(Default)]
pub(crate) struct OverlaySlot {
    pub(crate) hwnd: isize,
    pub(crate) dc: isize,
    pub(crate) bmp: isize,
    pub(crate) old: isize,
    pub(crate) bits: isize,
    pub(crate) w: i32,
    pub(crate) h: i32,
}
pub(crate) static OVERLAYS: Mutex<Vec<OverlaySlot>> = Mutex::new(Vec::new());
pub(crate) static OVERLAYS_VISIBLE: AtomicBool = AtomicBool::new(false);
/// 每个浮窗槽位当前显示的定格签名 `(spec, rect, px 指针)`；`spec == usize::MAX` = 空槽。
/// 按 spec 复用槽位：图标列表里去掉某几项时只更新有变化的槽位，不再每次变化都把全部浮窗
/// 重传一遍（Explorer 补间期间逐项恢复自绘会连续触发，全量重传会把桌面拖卡）
static OVERLAY_SLOT_SIG: Mutex<Vec<(usize, [i32; 4], usize)>> = Mutex::new(Vec::new());
pub(crate) static GHOST_CLASS: OnceLock<Vec<u16>> = OnceLock::new();

pub(crate) unsafe extern "system" fn ghost_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub(crate) unsafe fn ghost_window_create() -> HWND {
    unsafe {
        let Some(cls) = GHOST_CLASS.get() else { return HWND::default() };
        let hinst = HINSTANCE(HINST.load(Ordering::Acquire) as *mut c_void);
        // WS_POPUP | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST
        let ex = WINDOW_EX_STYLE(0x0008_0000 | 0x0000_0080 | 0x0000_0020 | 0x0800_0000 | 0x0000_0008);
        CreateWindowExW(
            ex,
            PCWSTR(cls.as_ptr()),
            w!("CorralGhost"),
            WINDOW_STYLE(0x8000_0000),
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default()
    }
}

pub(crate) unsafe fn overlay_release(s: &mut OverlaySlot) {
    unsafe {
        if s.dc != 0 {
            let dc = HDC(s.dc as *mut c_void);
            if s.old != 0 {
                SelectObject(dc, HGDIOBJ(s.old as *mut c_void));
            }
            if s.bmp != 0 {
                let _ = DeleteObject(HGDIOBJ(s.bmp as *mut c_void));
            }
            let _ = DeleteDC(dc);
        }
        s.dc = 0;
        s.bmp = 0;
        s.old = 0;
        s.bits = 0;
        s.w = 0;
        s.h = 0;
    }
}

pub(crate) unsafe fn ghost_overlay_update(slot: &mut OverlaySlot, dst: POINT, g: &Ghost) {
    unsafe {
        if slot.hwnd == 0 || g.w <= 0 || g.h <= 0 {
            return;
        }
        let n = (g.w as usize) * (g.h as usize);
        if g.px.len() < n {
            return;
        }
        if slot.dc == 0 || slot.w != g.w || slot.h != g.h {
            overlay_release(slot);
            let sdc = GetDC(None);
            if sdc.0.is_null() {
                return;
            }
            let mdc = CreateCompatibleDC(Some(sdc));
            let _ = ReleaseDC(None, sdc);
            if mdc.0.is_null() {
                return;
            }
            let bmi = bmi_32bpp(g.w, g.h);
            let mut bits: *mut c_void = std::ptr::null_mut();
            match CreateDIBSection(Some(mdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(mdc, HGDIOBJ(bmp.0));
                    slot.dc = mdc.0 as isize;
                    slot.bmp = bmp.0 as isize;
                    slot.old = old.0 as isize;
                    slot.bits = bits as isize;
                    slot.w = g.w;
                    slot.h = g.h;
                }
                Ok(bmp) => {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    let _ = DeleteDC(mdc);
                    return;
                }
                Err(_) => {
                    let _ = DeleteDC(mdc);
                    return;
                }
            }
        }
        let dstp = std::slice::from_raw_parts_mut(slot.bits as *mut u32, n);
        let src = &g.px[..n];
        for i in 0..n {
            // 桌面 ListView 的底色是纯黑：DefView 用 LWA_COLORKEY 把黑色当透明色，壁纸在
            // DefView 之下。从 ListView DC 截到的定格像素因此带一圈「透明黑」；若像原来那样
            // 强行写成不透明 alpha，顶层浮窗会给每颗被钉住的桌面快捷方式罩上一块黑色背景。
            // 这里把纯黑像素写成完全透明（预乘 alpha 下透明像素 RGB 必须为 0），
            // 其余像素保持不透明 —— 效果与桌面 DefView 的黑色彩键一致。
            let rgb = src[i] & 0x00FF_FFFF;
            dstp[i] = if rgb == 0 { 0 } else { rgb | 0xFF00_0000 };
        }
        let sdc = GetDC(None);
        if sdc.0.is_null() {
            return;
        }
        let size = windows::Win32::Foundation::SIZE { cx: g.w, cy: g.h };
        let srcp = POINT { x: 0, y: 0 };
        let blend = blend_premul_alpha();
        let _ = windows::Win32::UI::WindowsAndMessaging::UpdateLayeredWindow(
            HWND(slot.hwnd as *mut c_void),
            Some(sdc),
            Some(&dst),
            Some(&size),
            Some(HDC(slot.dc as *mut c_void)),
            Some(&srcp),
            windows::Win32::Foundation::COLORREF(0),
            Some(&blend),
            windows::Win32::UI::WindowsAndMessaging::ULW_ALPHA,
        );
        let _ = ReleaseDC(None, sdc);
    }
}

pub(crate) unsafe fn ghost_overlay_hide() {
    unsafe {
        if let Ok(mut sig) = OVERLAY_SLOT_SIG.lock() {
            for s in sig.iter_mut() {
                s.0 = usize::MAX;
            }
        }
        if !OVERLAYS_VISIBLE.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Ok(wins) = OVERLAYS.lock() {
            for s in wins.iter() {
                if s.hwnd != 0 {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        HWND(s.hwnd as *mut c_void),
                        windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                    );
                }
            }
        }
    }
}

/// 休眠 / 写入方死亡后的彻底清理：隐藏并销毁所有定格浮窗，不在 explorer 进程里留窗口
/// （正常拖放期间复用的窗口不受影响，只在这两种长期不再活跃的时机释放）
pub(crate) unsafe fn ghost_overlay_destroy_all() {
    unsafe {
        ghost_overlay_hide();
        if let Ok(mut s) = OVERLAY_SLOT_SIG.lock() {
            s.clear();
        }
        if let Ok(mut wins) = OVERLAYS.lock() {
            for mut s in wins.drain(..) {
                if s.hwnd != 0 {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(HWND(
                        s.hwnd as *mut c_void,
                    ));
                }
                overlay_release(&mut s);
            }
        }
    }
}

pub(crate) unsafe fn ghost_overlay_show(lv: HWND, gs: &[Ghost]) {
    unsafe {
        if gs.is_empty() {
            ghost_overlay_hide();
            return;
        }
        let mut wins = match OVERLAYS.lock() {
            Ok(w) => w,
            Err(_) => return,
        };
        let mut slot_sig = match OVERLAY_SLOT_SIG.lock() {
            Ok(s) => s,
            Err(_) => return,
        };
        while wins.len() < gs.len() {
            let h = ghost_window_create();
            wins.push(OverlaySlot { hwnd: h.0 as isize, ..OverlaySlot::default() });
        }
        if slot_sig.len() < wins.len() {
            slot_sig.resize(wins.len(), (usize::MAX, [0; 4], 0));
        }
        let was_visible = OVERLAYS_VISIBLE.load(Ordering::Acquire);
        let mut any = false;
        for g in gs {
            let sig = (
                g.spec,
                [g.rect.left, g.rect.top, g.rect.right, g.rect.bottom],
                Arc::as_ptr(&g.px) as usize,
            );
            // 先找正在承载这颗图标的槽位（复用），否则占一个空槽
            let idx = slot_sig
                .iter()
                .position(|s| s.0 == g.spec)
                .or_else(|| slot_sig.iter().position(|s| s.0 == usize::MAX));
            let Some(idx) = idx else { continue };
            if slot_sig[idx] != sig || !was_visible {
                let mut dst = POINT { x: g.rect.left, y: g.rect.top };
                let _ = ClientToScreen(lv, &mut dst);
                ghost_overlay_update(&mut wins[idx], dst, g);
                let h = HWND(wins[idx].hwnd as *mut c_void);
                if !h.0.is_null() {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        h,
                        windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
                    );
                }
                slot_sig[idx] = sig;
            }
            any = true;
        }
        // 本帧不再显示的槽位全部隐藏，槽位留待复用
        if any {
            for i in 0..wins.len() {
                let spec = slot_sig[i].0;
                if spec != usize::MAX && !gs.iter().any(|g| g.spec == spec) {
                    if was_visible {
                        let h = HWND(wins[i].hwnd as *mut c_void);
                        if !h.0.is_null() {
                            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                                h,
                                windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                            );
                        }
                    }
                    slot_sig[i] = (usize::MAX, [0; 4], 0);
                }
            }
        }
        OVERLAYS_VISIBLE.store(any, Ordering::Release);
        drop(slot_sig);
        drop(wins);
        if any {
            ghost_timer_arm();
        }
    }
}

/// 截取 DC 指定矩形的复用暂存（DC + DIB 只在需要的尺寸变大时重建）
pub(crate) struct CaptureScratch {
    pub(crate) dc: isize,
    pub(crate) bmp: isize,
    pub(crate) old: isize,
    pub(crate) bits: isize,
    pub(crate) w: i32,
    pub(crate) h: i32,
}
pub(crate) static CAPTURE_SCRATCH: Mutex<Option<CaptureScratch>> = Mutex::new(None);

pub(crate) unsafe fn capture_scratch_release() {
    unsafe {
        let Ok(mut guard) = CAPTURE_SCRATCH.lock() else { return };
        if let Some(s) = guard.take()
            && s.dc != 0 {
                let dc = HDC(s.dc as *mut c_void);
                if s.old != 0 {
                    SelectObject(dc, HGDIOBJ(s.old as *mut c_void));
                }
                if s.bmp != 0 {
                    let _ = DeleteObject(HGDIOBJ(s.bmp as *mut c_void));
                }
                let _ = DeleteDC(dc);
            }
    }
}

pub(crate) unsafe fn capture_hdc_rect(hdc: HDC, rc: RECT, out: &mut Vec<u32>) -> bool {
    unsafe {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 0 || h <= 0 || w > 512 || h > 512 {
            return false;
        }
        let Ok(mut guard) = CAPTURE_SCRATCH.lock() else { return false };
        let (mut nw, mut nh) = (w, h);
        let need_new = match guard.as_ref() {
            Some(s) => {
                nw = s.w.max(w);
                nh = s.h.max(h);
                s.dc == 0 || s.w < w || s.h < h
            }
            None => true,
        };
        if need_new {
            if let Some(old) = guard.take()
                && old.dc != 0 {
                    let dc = HDC(old.dc as *mut c_void);
                    if old.old != 0 {
                        SelectObject(dc, HGDIOBJ(old.old as *mut c_void));
                    }
                    if old.bmp != 0 {
                        let _ = DeleteObject(HGDIOBJ(old.bmp as *mut c_void));
                    }
                    let _ = DeleteDC(dc);
                }
            // 尺寸取「本次需求」与旧尺寸较大者：不同大小的图标交替截取时也只重建一次
            let mem = CreateCompatibleDC(Some(hdc));
            if mem.0.is_null() {
                return false;
            }
            let bmi = bmi_32bpp(nw, nh);
            let mut bits: *mut c_void = std::ptr::null_mut();
            match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(mem, HGDIOBJ(bmp.0));
                    *guard = Some(CaptureScratch {
                        dc: mem.0 as isize,
                        bmp: bmp.0 as isize,
                        old: old.0 as isize,
                        bits: bits as isize,
                        w: nw,
                        h: nh,
                    });
                }
                Ok(bmp) => {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    let _ = DeleteDC(mem);
                    return false;
                }
                Err(_) => {
                    let _ = DeleteDC(mem);
                    return false;
                }
            }
        }
        // 尺寸不够时上面已重建；较小的情况直接复用更大 DIB 的左上角 w×h
        let Some(s) = guard.as_ref() else { return false };
        let mem = HDC(s.dc as *mut c_void);
        if BitBlt(mem, 0, 0, w, h, Some(hdc), rc.left, rc.top, SRCCOPY).is_err() {
            return false;
        }
        let sw = s.w as usize;
        let dw = w as usize;
        let rows = h as usize;
        out.resize(dw * rows, 0);
        let src = s.bits as *const u32;
        for y in 0..rows {
            let sp = src.add(y * sw);
            let dp = out.as_mut_ptr().add(y * dw);
            std::ptr::copy_nonoverlapping(sp, dp, dw);
        }
        true
    }
}

/// 某个列表项当前是否处于选中态（LVM_GETITEMSTATE，stateMask = LVIS_SELECTED）。
/// Windows 11 桌面图标的选中高亮由 Explorer 独立图层按项的真实位置绘制，不跟随
/// 钉住绘制时的 DC 原点平移：选中项绝不能生成/显示定格浮窗——不透明的浮窗矩形会盖住
/// 选中高亮，只在浮窗边缘漏出高亮的一条边（表现为快捷方式左侧多出一块竖条）。
pub(crate) unsafe fn item_selected(lv: HWND, spec: usize) -> bool {
    const LVM_GETITEMSTATE: u32 = 0x102C;
    const LVIS_SELECTED: isize = 2;
    unsafe {
        SendMessageW(lv, LVM_GETITEMSTATE, Some(WPARAM(spec)), Some(LPARAM(LVIS_SELECTED))).0
            & LVIS_SELECTED
            != 0
    }
}

/// 截下来的像素是否真的含有图标 / 文字内容。
/// 钉住绘制时若该项被裁剪区切掉或恰好没画进 DC，BitBlt 截到的只有一片面板底色：
/// 把这种纯色块当成定格浮窗贴到最上层，就是拖入后短暂残留的「灰竖条 / 一块底色」。
pub(crate) fn has_icon_content(px: &[u32]) -> bool {
    let Some(&bg) = px.first() else { return false };
    let (br, bg_c, bb) = (bg & 0xFF, (bg >> 8) & 0xFF, (bg >> 16) & 0xFF);
    let mut diff_px = 0usize;
    for &p in px {
        let dr = ((p & 0xFF) as i32 - br as i32).abs();
        let dg = (((p >> 8) & 0xFF) as i32 - bg_c as i32).abs();
        let db = (((p >> 16) & 0xFF) as i32 - bb as i32).abs();
        if dr + dg + db > 36 {
            diff_px += 1;
            if diff_px >= 12 {
                return true;
            }
        }
    }
    false
}

pub(crate) unsafe fn draw_ghost_rect(hdc: HDC, g: &Ghost) {
    unsafe {
        let bmi = bmi_32bpp(g.w, g.h);
        let _ = StretchDIBits(
            hdc,
            g.rect.left,
            g.rect.top,
            g.w,
            g.h,
            0,
            0,
            g.w,
            g.h,
            Some(g.px.as_ptr() as *const c_void),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

/// 在桌面列表视图的自绘开始前，把围栏面板（壁纸背景 + 当前面板帧）画进同一个 DC。
/// 图标随后由 Explorer 画在同一 DC 上并按同一份快照里的裁剪线裁剪 —— 面板和图标同一帧原子呈现。
pub(crate) unsafe fn draw_panels(lv: HWND, hdc: HDC, snap: &Snap) {
    unsafe {
        if snap.panel_count == 0 || hdc.0.is_null() {
            return;
        }
        let ptr = SHARED.load(Ordering::Acquire);
        if ptr == 0 {
            return;
        }
        let base = ptr as *const u8;
        let total = IMG_BASE + IMG_REGION_BYTES;
        let mut clip = RECT::default();
        if GetClipBox(hdc, &mut clip).0 <= 0 {
            return;
        }
        for p in &snap.panels[..snap.panel_count] {
            if p.flags & 1 == 0 || p.w <= 0 || p.h <= 0 || p.vis_h <= 0 {
                continue;
            }
            // 共享内存描述符可能残留异常值（或来自其它进程的写入）：偏移与尺寸必须完整落在映射内
            if !PanelDraw::pixels_fit(p.bd_off, p.w, p.h, total)
                || !PanelDraw::pixels_fit(p.img_off, p.w, p.vis_h.min(p.h), total)
            {
                continue;
            }
            let mut org = POINT { x: p.x, y: p.y };
            let _ = ScreenToClient(lv, &mut org);
            // 先铺整块壁纸背景（把卷帘让出来的区域恢复成壁纸），再把当前面板帧盖在顶部 vis_h 行
            draw_dib_rect(hdc, base, p.bd_off, p.w, p.h, org.x, org.y, &clip);
            draw_dib_rect(hdc, base, p.img_off, p.w, p.vis_h.min(p.h), org.x, org.y, &clip);
        }
    }
}

/// 在 Explorer 的实际绘制之外同步顶层定格浮窗（不在 NM_CUSTOMDRAW 回调里改窗口显隐 / 分层表面，
/// 避免窗口管理器把重入绘制塞回同一 WM_PAINT 造成一帧面板空白）。
pub(crate) unsafe fn ghost_overlay_sync(lv: HWND) {
    unsafe {
        if !GHOST_ANY.load(Ordering::Relaxed) {
            ghost_overlay_hide();
            return;
        }
        if !shared_fresh() {
            if let Ok(mut gs) = GHOSTS.lock() {
                gs.clear();
            }
            GHOST_ANY.store(false, Ordering::Relaxed);
            ghost_overlay_hide();
            ghost_timer_kill();
            return;
        }
        // 直接复用按版本缓存的快照：不再为读 pin_count / panel_count 整块拷贝一份 SharedState
        let snap = load_snap(lv);
        if snap.pin_count > 0 || snap.panel_count == 0 {
            ghost_overlay_hide();
            return;
        }
        if GetTickCount64().saturating_sub(GHOST_TICK.load(Ordering::Relaxed)) > GHOST_GRACE_MS {
            if let Ok(mut gs) = GHOSTS.lock() {
                gs.clear();
            }
            GHOST_ANY.store(false, Ordering::Relaxed);
            ghost_overlay_hide();
            return;
        }
        // 已经整块藏在面板/折叠条下面的图标不能再补画到屏幕上（折叠态的残影就是从这里来的）；
        // 选中项也不显示定格浮窗（高亮不跟随钉子平移，浮窗会盖出「左侧一块」）
        let candidates: Vec<Ghost> = GHOSTS
            .lock()
            .map(|g| g.iter().filter(|g| !snap.fully_hidden(&g.rect)).cloned().collect())
            .unwrap_or_default();
        let gs: Vec<Ghost> = candidates.into_iter().filter(|g| !item_selected(lv, g.spec)).collect();
        if gs.is_empty() {
            ghost_overlay_hide();
        } else {
            ghost_overlay_show(lv, &gs);
        }
    }
}

/// 顶层定格浮窗的硬性兜底：只要浮窗还显示着，就挂一个短周期定时器；
/// Explorer 在补间结束后可能不再发任何 WM_PAINT，没有这个定时器浮窗会永久留在屏幕上。
pub(crate) unsafe fn ghost_timer_arm() {
    unsafe {
        let h = DOCK_WND.load(Ordering::Acquire);
        if h != 0 {
            let _ = SetTimer(Some(HWND(h as *mut c_void)), GHOST_TIMER_ID, 120, None);
        }
    }
}

pub(crate) unsafe fn ghost_timer_kill() {
    unsafe {
        let h = DOCK_WND.load(Ordering::Acquire);
        if h != 0 {
            let _ = KillTimer(Some(HWND(h as *mut c_void)), GHOST_TIMER_ID);
        }
    }
}

pub(crate) unsafe fn ghost_timer_tick() {
    unsafe {
        let lv_raw = LV.load(Ordering::Acquire);
        if lv_raw == 0 {
            ghost_overlay_hide();
            ghost_timer_kill();
            return;
        }
        if !GHOST_ANY.load(Ordering::Relaxed) {
            ghost_overlay_hide();
            ghost_timer_kill();
            return;
        }
        let lv = HWND(lv_raw as *mut c_void);
        let age = GetTickCount64().saturating_sub(GHOST_TICK.load(Ordering::Relaxed));
        let snap = load_snap(lv);
        let (empty, hidden_all) = match GHOSTS.lock() {
            Ok(gs) => (gs.is_empty(), gs.iter().all(|g| snap.fully_hidden(&g.rect))),
            Err(_) => (true, true),
        };
        if empty || hidden_all || snap.pin_count > 0 || age > GHOST_GRACE_MS {
            if let Ok(mut gs) = GHOSTS.lock() {
                gs.clear();
            }
            GHOST_ANY.store(false, Ordering::Relaxed);
            ghost_overlay_hide();
            ghost_timer_kill();
            return;
        }
        ghost_overlay_sync(lv);
    }
}

/// 顶层 ghost 浮窗回调：把本进程里其它 Corral 绘制钩子 DLL 留下的 ghost 浮窗藏起来
/// （旧版 DLL 可能把残影永久留在屏幕上；新版改用带哈希文件名加载后，旧实例的浮窗必须清掉）
pub(crate) unsafe extern "system" fn hide_foreign_ghost_proc(hwnd: HWND, _lp: LPARAM) -> BOOL {
    unsafe {
        let mut pid = 0u32;
        if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 || pid != GetCurrentProcessId() {
            return BOOL(1);
        }
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut buf) as usize;
        if n == 0 {
            return BOOL(1);
        }
        let name = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        let own = GHOST_CLASS
            .get()
            .map(|c| String::from_utf16_lossy(&c[..c.len().saturating_sub(1)]))
            .unwrap_or_default();
        let is_ghost = name.ends_with("-Ghost") && name.starts_with("CorralDockWnd");
        if is_ghost && name != own && IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        BOOL(1)
    }
}

pub(crate) unsafe fn hide_foreign_ghosts() {
    unsafe {
        let _ = EnumWindows(Some(hide_foreign_ghost_proc), LPARAM(0));
    }
}