use crate::platform::*;
pub(crate) fn selection_class() -> PCWSTR {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    let v = NAME.get_or_init(|| SELECT_CLASS.encode_utf16().chain(std::iter::once(0)).collect());
    PCWSTR(v.as_ptr())
}

fn tray_class() -> PCWSTR {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    let v = NAME.get_or_init(|| TRAY_CLASS.encode_utf16().chain(std::iter::once(0)).collect());
    PCWSTR(v.as_ptr())
}

pub(crate) fn autostart_enabled() -> bool {
    corral_autostart::is_enabled()
}

pub(crate) fn set_autostart(on: bool) -> Result<()> {
    if on {
        let exe = std::env::current_exe()?;
        let cfg = app::app().borrow().path.clone();
        corral_autostart::enable(&exe, &cfg).map_err(|e| anyhow::anyhow!(e))
    } else {
        corral_autostart::disable().map_err(|e| anyhow::anyhow!(e))
    }
}

const TIMER_TRAY_RETRY: usize = 5;
static TRAY_ADDED: AtomicBool = AtomicBool::new(false);

/// 任务栏（explorer）重建时系统广播的注册消息：托盘的 NIM_ADD 会丢，需要重新添加
fn taskbar_created_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| unsafe {
        windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(w!("TaskbarCreated"))
    })
}

// MAKEINTRESOURCE(1) 是 Win32 约定（地址值 1 = 资源 ID 1），不能换成 ptr::dangling（u16 对齐值为 2）
#[allow(clippy::manual_dangling_ptr)]
unsafe fn tray_notify_add(hwnd: HWND) {
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW, LoadImageW, SM_CXSMICON,
        SM_CYSMICON,
    };
    unsafe {
        // 用 exe 内嵌真 logo（MAKEINTRESOURCE(1)，见 build.rs）；LoadIconW 在高 DPI 下取不到精确尺寸
        let hicon = GetModuleHandleW(None)
            .ok()
            .and_then(|hm| {
                LoadImageW(
                    Some(HINSTANCE(hm.0)),
                    PCWSTR(1 as *const u16),
                    IMAGE_ICON,
                    GetSystemMetrics(SM_CXSMICON),
                    GetSystemMetrics(SM_CYSMICON),
                    LR_DEFAULTCOLOR,
                )
                .ok()
                .map(|h| HICON(h.0))
            })
            .or_else(|| LoadIconW(None, IDI_APPLICATION).ok());
        let Some(hicon) = hicon else {
            return;
        };
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: hicon,
            ..Default::default()
        };
        let tip: Vec<u16> = "Corral".encode_utf16().collect();
        let n = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            TRAY_ADDED.store(true, Ordering::Relaxed);
        } else {
            // 登录初期任务栏通知区可能还没就绪：定时重试直到成功，否则托盘图标永久缺失
            log_error!("托盘图标添加失败，稍后重试");
            let _ = SetTimer(Some(hwnd), TIMER_TRAY_RETRY, 2000, None);
        }
    }
}

unsafe fn tray_notify_remove(hwnd: HWND) {
    use windows::Win32::UI::Shell::{NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
        TRAY_ADDED.store(false, Ordering::Relaxed);
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let (icons_hidden, pages, active_page) = {
            let a = app::app().borrow();
            (a.icons_hidden, a.page_list(), a.cfg.active_page)
        };
        let auto = autostart_enabled();
        let locked = LOCKED.load(Ordering::Relaxed);
        let _ = AppendMenuW(menu, MF_STRING, CMD_NEW, w!("新建围栏"));
        let lock_label = if locked { "解锁所有围栏" } else { "锁定所有围栏" };
        let wl = to_wide(lock_label);
        let _ = AppendMenuW(menu, MF_STRING, CMD_LOCK, PCWSTR(wl.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_ARRANGE, w!("整理桌面图标"));
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_TOGGLE_ICONS,
            if icons_hidden { w!("退出快速隐藏") } else { w!("快速隐藏桌面") },
        );
        let _ = AppendMenuW(menu, MF_STRING, CMD_RESTORE, w!("还原桌面图标位置"));
        // 桌面页：列出所有页并 ✓ 当前页，点击切换
        if let Ok(sub) = CreatePopupMenu() {
            for (i, (pid, name)) in pages.iter().enumerate().take(16) {
                let label = format!("{} {}", if *pid == active_page { "✓" } else { " " }, name);
                let wl = to_wide(&label);
                let _ = AppendMenuW(sub, MF_STRING, CMD_PAGE_BASE + i, PCWSTR(wl.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("桌面页"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, w!("设置…"));
        let auto_label = if auto { "✓ 开机自启" } else { "  开机自启" };
        let wl = to_wide(auto_label);
        let _ = AppendMenuW(menu, MF_STRING, CMD_AUTOSTART, PCWSTR(wl.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("退出 Corral"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        activate_menu_host(hwnd);
        app::app().borrow_mut().menu_open = true;
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        )
        .0 as usize;
        app::app().borrow_mut().menu_open = false;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        restore_menu_host(hwnd);
        let _ = DestroyMenu(menu);
        if cmd != 0 {
            exec_cmd(hwnd, 0, cmd, None);
        }
    }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER if wparam.0 == TIMER_TRAY_RETRY => {
                if TRAY_ADDED.load(Ordering::Relaxed) {
                    let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
                } else {
                    tray_notify_add(hwnd);
                    if TRAY_ADDED.load(Ordering::Relaxed) {
                        let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
                    }
                }
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == TIMER_ROLLUP => {
                tick_rollup_anims();
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == TIMER_REFLOW => {
                tick_reflow_anims();
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == TIMER_CURSOR => {
                tick_hover_cursor();
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == TIMER_REFRESH_RETRY => {
                let _ = KillTimer(Some(hwnd), TIMER_REFRESH_RETRY);
                for id in take_pending_refreshes() {
                    post_to_fence(id, WM_APP_REFRESH);
                }
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == TIMER_DESK_IO_RETRY => {
                let _ = KillTimer(Some(hwnd), TIMER_DESK_IO_RETRY);
                handle_desk_io();
                return LRESULT(0);
            }
            WM_APP_TRAY => {
                // 未设置 NOTIFYICON_VERSION_4 时，lparam 低 16 位就是鼠标消息
                let ev = (lparam.0 as u32) & 0xFFFF;
                match ev {
                    WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
                    // 左键单击 / 双击都打开设置面板（若处于速隐先恢复图标与围栏）；
                    // 绝不在这里切换隐藏状态，避免点一下托盘把桌面图标藏没了
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        show_panels();
                        open_settings();
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_APP_SHOW_PANELS => {
                // 桌面空白双击等入口：只「展示面板」，速隐中恢复显示、正常态不动
                show_panels();
                return LRESULT(0);
            }
            WM_APP_DESKTOP_MENU => {
                show_native_desktop_menu();
                return LRESULT(0);
            }
            WM_APP_CREATE_MENU => {
                show_create_menu(hwnd);
                return LRESULT(0);
            }
            WM_APP_TOGGLE_ICONS => {
                toggle_icons();
                return LRESULT(0);
            }
            WM_APP_PEEK_SYNC => {
                // Peek 浮空预览：低层鼠标钩子只投递，主线程按当前光标判定并应用显示切换
                peek::sync_from_cursor();
                return LRESULT(0);
            }
            WM_APP_SELECTION_PREVIEW => {
                // 右键拖框选区预览：低层钩子只投递矩形，主线程异步重绘
                flush_selection_preview();
                return LRESULT(0);
            }
            WM_APP_DROP_HL => {
                // 图标拖放落点高亮：低层鼠标钩子只入队目标格，主线程异步渲染并贴图
                apply_drop_highlight();
                return LRESULT(0);
            }
            WM_APP_CREATE_FENCE => {
                finish_pending_fence();
                return LRESULT(0);
            }
            WM_APP_OPEN_SETTINGS => {
                open_settings();
                return LRESULT(0);
            }
            WM_APP_DESK_IO => {
                // 后台桌面 I/O 线程回执（同步读取 / 预检 / 移动完成 / 按下快照）：主线程只应用内存状态
                handle_desk_io();
                return LRESULT(0);
            }
            WM_APP_PRESS_SNAPSHOT => {
                // 趁拖动刚开始（图标还在原位）拿到权威的被按图标名与 Explorer 选中集合（多选拖动整组处理）。
                // 正常走后端桌面 I/O 线程异步查询，主线程绝不等 explorer；后台不可用时才退回同步查询。
                // DRAG_ICON 已被清空说明按下其实落在围栏上，或松手消息已经先到，直接跳过。
                let press = DRAG_ICON.lock().ok().and_then(|g| g.clone());
                match press {
                    Some(p) => {
                        if let Ok(mut g) = PRESS_SNAPSHOT.lock() {
                            *g = None;
                        }
                        if !desk_io_request_press_snapshot(p.tick, p.x, p.y) {
                            let (name, selected) = match app::app().try_borrow() {
                                Ok(a) => match a.desk.as_ref() {
                                    Some(d) => (d.icon_name_at(p.x, p.y), d.selected_icon_names()),
                                    None => (None, Vec::new()),
                                },
                                Err(_) => (None, Vec::new()),
                            };
                            if let Ok(mut g) = PRESS_SNAPSHOT.lock() {
                                *g = Some(PressSnapshot { tick: p.tick, name, selected });
                            }
                        }
                    }
                    None => {
                        if let Ok(mut g) = PRESS_SNAPSHOT.lock() {
                            *g = None;
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_APP_DESKTOP_DROP => {
                // 低层钩子的 LButtonUp 早于 Explorer 收到鼠标抬起，它的 OLE 拖放此时还没收尾。
                // 延迟再做归属判定，并连续多拍复核：归属逻辑幂等，位置被 Explorer 的收尾覆盖
                // 也会被下一拍重新摆回格子。围栏内调整顺序时 Explorer 会把被拖图标压到目标格
                // 上过渡，这里提前解析并缩短首拍延迟，让重排动画尽快接上，别让重叠画面停留。
                let pending = match PENDING_DESKTOP_DROP.lock() {
                    Ok(mut p) => {
                        if let Some(d) = p.as_ref() {
                            let ready = PRESS_SNAPSHOT
                                .lock()
                                .ok()
                                .map(|g| g.as_ref().is_some_and(|s| s.tick == d.tick))
                                .unwrap_or(false);
                            if !ready {
                                // 按下快照还在后台查询：先留着落位信息，等回执重新投递本消息
                                if press_snapshot_pending(d.tick) {
                                    return LRESULT(0);
                                }
                                // 极快的拖放（还没发过移动事件的快照请求）：
                                // 主线程补请一次快照，避免退回缓存名而丢掉多选集合
                                if desk_io_active()
                                    && desk_io_request_press_snapshot(d.tick, d.press.0, d.press.1)
                                {
                                    return LRESULT(0);
                                }
                            }
                        }
                        p.take()
                    }
                    Err(_) => None,
                };
                let recycle_drop = pending.as_ref().is_some_and(|d| d.recycle);
                let drop = pending.and_then(resolve_desktop_drop);
                // 拖入回收站：删除由 Explorer 异步完成，松手瞬间就打开快速观察窗（60ms 预检数秒），
                // 即使 DLL 的桌面增删通知漏发 / 被落位复核窗口挡住，也能按图标数变化立刻触发重排。
                // 已解析出具体拖动图标名时以它的判定为准（拖回收站自己 / 松手在别的窗口都不算）
                let recycle_watch = match drop.as_ref() {
                    Some(d) => d.to_recycle_bin,
                    None => recycle_drop,
                };
                if recycle_watch {
                    crate::platform::begin_drop_watch();
                }
                let fast = drop
                    .as_ref()
                    .map(|d| {
                        app::app()
                            .try_borrow()
                            .map(|a| a.is_internal_reorder(d))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                // 松手瞬间先把落进围栏的图标乐观纳入归属并让钩子把它留在面板之上：
                // 否则 130ms 落位等待期间图标会被面板盖住、之后再冒出来滑向格子（闪一下 + 顿一下）。
                if !fast
                    && let Some(d) = drop.as_ref()
                {
                    let claimed = app::try_app()
                        .and_then(|c| c.try_borrow_mut().ok())
                        .map(|mut a| a.preclaim_drop(d))
                        .unwrap_or(false);
                    if claimed {
                        update_icon_clipping();
                        crate::dock::flush();
                    }
                }
                if let Ok(mut a) = ACTIVE_ICON_DROP.lock() {
                    *a = drop;
                }
                SETTLE_LEFT.store(SETTLE_TICKS, Ordering::Relaxed);
                // 外部拖入的首拍等待只用于等 Explorer 的 OLE 拖放收尾把图标写到松手点；
                // 130ms 是保守值，体感上就是「松手后愣一下才开始动」，缩到 90ms 仍留足余量，
                // 万一 Explorer 写晚了，后面的复核拍（left=5 / left=1）还会按真实位置再校正
                let _ = SetTimer(Some(hwnd), TIMER_SETTLE, if fast { 30 } else { 90 }, None);
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                let left = SETTLE_LEFT.load(Ordering::Relaxed);
                if left == 0 {
                    let _ = KillTimer(Some(hwnd), TIMER_SETTLE);
                    return LRESULT(0);
                }
                if left == SETTLE_TICKS {
                    // 第一拍：解析拖放归属并做一次完整同步（归属变更 / 图标落位 / 裁剪 / 重绘）
                    let icon_drop = {
                        let mut active = match ACTIVE_ICON_DROP.lock() {
                            Ok(g) => g,
                            Err(_) => return LRESULT(0),
                        };
                        if active.is_none() {
                            let pending = PENDING_DESKTOP_DROP
                                .lock()
                                .ok()
                                .and_then(|mut p| p.take());
                            if let Some(d) = pending {
                                *active = resolve_desktop_drop(d);
                            }
                        }
                        active.clone()
                    };
                    // 首拍可能只等了 30ms（围栏内重排），后续复核拍恢复 130ms 节奏
                    let _ = SetTimer(Some(hwnd), TIMER_SETTLE, 130, None);
                    sync_and_redraw(false, icon_drop);
                } else if left == 5
                    || left <= 1
                    || (left < SETTLE_TICKS && crate::platform::drop_watch_active())
                {
                    // 复核拍：只在归属图标实时位置确实偏离期望（且不在 Explorer 补间宽限内）
                    // 时才重新同步。每拍全量跨进程读图标既卡主线程，又会在 Explorer 补间未结束
                    // 时重复提交位置，造成图标反复摆位的闪烁。
                    // 拖入回收站的观察窗期间每拍都做一次轻量预检：Explorer 异步删除完成后
                    // 最迟 130ms 就能按图标数变化触发重排，不必等 SETTLE 结束后的定时轮询
                    if desk_io_active() {
                        // 后台轻量预检：主线程不等 explorer，偏离才会在回执后触发同步
                        desk_io_owned_check();
                    } else {
                        let need = app::app()
                            .try_borrow()
                            .map(|a| a.owned_sync_needed())
                            .unwrap_or(false);
                        if need {
                            sync_and_redraw(false, None);
                        }
                    }
                }
                if left <= 1 {
                    SETTLE_LEFT.store(0, Ordering::Relaxed);
                    let _ = KillTimer(Some(hwnd), TIMER_SETTLE);
                    if let Ok(mut a) = ACTIVE_ICON_DROP.lock() {
                        *a = None;
                    }
                } else {
                    SETTLE_LEFT.store(left - 1, Ordering::Relaxed);
                }
                return LRESULT(0);
            }
            WM_APP_DEBUG_HOVER => {
                debug_hover(wparam.0 as u32);
                return LRESULT(0);
            }
            WM_APP_DEBUG_NUDGE => {
                let p = lparam.0 as u64;
                debug_nudge_start(
                    hwnd,
                    wparam.0 as u32,
                    ((p >> 32) & 0xFFFF) as u16 as i16 as i32,
                    ((p >> 16) & 0xFFFF) as u16 as i16 as i32,
                    (p & 0xFFFF) as u32,
                );
                return LRESULT(0);
            }
            msg if Some(msg) == crate::dock::ack_msg() => {
                // explorer 里的钩子回执：桌面列表已按 wparam 版本画完（面板 + 图标同帧）
                crate::dock::acked(wparam.0 as u32);
                // 双缓冲占满期间推迟的刷新：回执一到立刻重投，不必等重试定时器
                for id in take_pending_refreshes() {
                    post_to_fence(id, WM_APP_REFRESH);
                }
                return LRESULT(0);
            }
            msg if Some(msg) == crate::dock::desk_changed_msg() => {
                // Explorer 桌面图标增删：立刻进入短高频同步窗口并唤醒预检
                crate::platform::on_desk_changed();
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == TIMER_DEBUG_NUDGE => {
                debug_nudge_tick(hwnd);
                return LRESULT(0);
            }
            // --quit / 外部 WM_CLOSE：走完整退出流程（含清裁剪 region），不能直接销毁窗口
            WM_CLOSE => {
                exit_app();
                return LRESULT(0);
            }
            WM_DESTROY => {
                tray_notify_remove(hwnd);
                return LRESULT(0);
            }
            msg if msg == taskbar_created_msg() => {
                // explorer 重启 / 任务栏重建：旧托盘图标已随任务栏消失，重新添加；
                // 旧桌面 ListView 和注入的钩子也已销毁，顺带重连桌面并重建围栏窗口
                TRAY_ADDED.store(false, Ordering::Relaxed);
                tray_notify_add(hwnd);
                let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
                reattach_desktop();
                return LRESULT(0);
            }
            WM_DISPLAYCHANGE => {
                // 分辨率 / 显示器拓扑 / DPI 变化：刷新显示器快照并重新校正各围栏所在屏工作区
                crate::platform::handle_display_change();
                crate::platform::refresh_wallpaper_if_changed();
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// 一次拖放从松手到落位稳定需要复核的拍数（130ms/拍 ≈ 1.2s）
const SETTLE_TICKS: u32 = 9;

// ---------------------------------------------------------------- 调试：模拟悬停 / 拖动（录屏验证用）

const TIMER_DEBUG_NUDGE: usize = 7;
/// 模拟拖动状态：(围栏 id, 起点, 位移增量, 时长 ms, 已走拍数)
type NudgeState = (u32, (i32, i32), (i32, i32), u32, u32);
static NUDGE: Mutex<Option<NudgeState>> = Mutex::new(None);

/// 等价于「鼠标移到围栏 id 的标题条上」：id = 0 表示移开。直接走真实的 update_rollup 状态机。
unsafe fn debug_hover(id: u32) {
    let pt = if id == 0 {
        (1, app::app().borrow().screen.1 - 2)
    } else {
        app::app()
            .borrow()
            .fence(id)
            .map(|f| (f.x + f.w / 2, f.y + TITLE_H / 2))
            .unwrap_or((1, 1))
    };
    let _ = pt;
    ROLLUP_PIN.store(if id == 0 { -1 } else { id as isize }, Ordering::Relaxed);
    // 钉住期间 update_rollup 直接返回，所以这里走真正的状态切换函数
    unsafe { apply_rollup_hover(if id == 0 { 0 } else { id }) };
}

/// 模拟一次围栏拖动：16ms 一拍把光标从起点线性推到终点，每拍走真实的 apply_drag 路径。
unsafe fn debug_nudge_start(hwnd: HWND, id: u32, dx: i32, dy: i32, ms: u32) {
    unsafe {
        let start = app::app()
            .borrow()
            .fence(id)
            .map(|f| (f.x + f.w / 2, f.y + f.h / 2))
            .unwrap_or((0, 0));
        app::app().borrow_mut().begin_drag(id, DragKind::Move, start);
        DEBUG_NUDGE_ACTIVE.store(true, Ordering::Relaxed);
        if let Ok(mut n) = NUDGE.lock() {
            *n = Some((id, start, (dx, dy), ms.max(16), 0));
        }
        let _ = SetTimer(Some(hwnd), TIMER_DEBUG_NUDGE, 16, None);
    }
}

unsafe fn debug_nudge_tick(hwnd: HWND) {
    unsafe {
        let Some((id, start, (dx, dy), ms, tick)) = NUDGE.lock().ok().and_then(|n| *n) else {
            let _ = KillTimer(Some(hwnd), TIMER_DEBUG_NUDGE);
            return;
        };
        let total = (ms / 16).max(1);
        if tick >= total {
            if let Ok(mut n) = NUDGE.lock() {
                *n = None;
            }
            let _ = KillTimer(Some(hwnd), TIMER_DEBUG_NUDGE);
            let _ = app::app().borrow_mut().drag.take();
            DEBUG_NUDGE_ACTIVE.store(false, Ordering::Relaxed);
            finish_fence_drag(id);
            app::app().borrow().save();
            return;
        }
        let t = (tick + 1) as f32 / total as f32;
        let e = 1.0 - (1.0 - t).powi(3);
        let cx = start.0 + (dx as f32 * e).round() as i32;
        let cy = start.1 + (dy as f32 * e).round() as i32;
        if let Ok(mut a) = app::app().try_borrow_mut()
            && a.apply_drag((cx, cy), false).is_some() {
                a.sync_fence_icons(id);
            }
        update_icon_clipping();
        refresh_by_id(id);
        if let Ok(mut n) = NUDGE.lock() {
            *n = Some((id, start, (dx, dy), ms, tick + 1));
        }
    }
}
/// 当前正在复核的拖放（松手点 + 被拖图标名 + 是否落在桌面上下文）
static ACTIVE_ICON_DROP: Mutex<Option<app::IconDrop>> = Mutex::new(None);

/// 主线程解析一次图标拖放：优先用按下瞬间的权威快照（LVM_HITTEST 命中名 + 选中集合），
/// 快照缺失时才退回钩子里的缓存名 / 实时 LVM_HITTEST。若按下图标在 Explorer 的选中集合里，
/// 整组选中项一起算作被拖图标（支持多选拖动）。
fn resolve_desktop_drop(d: DropInfo) -> Option<app::IconDrop> {
    // 只认与这次按下同一 tick 的快照，防止上一次点击的旧快照串台
    let snap = PRESS_SNAPSHOT
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .filter(|s| s.tick == d.tick);
    let (press_name, mut selected) = match snap {
        Some(s) => (s.name, s.selected),
        None => {
            if crate::platform::desk_io_active() {
                // 后台模式主线程不碰 explorer：快照缺失时只用钩子缓存名，绝不做同步查询
                (d.hint.clone(), Vec::new())
            } else {
                let a = app::app().borrow();
                let desk = a.desk.as_ref()?;
                let name = d.hint.clone().or_else(|| desk.icon_name_at(d.press.0, d.press.1));
                let sel = desk.selected_icon_names();
                (name, sel)
            }
        }
    };
    // 快照存在时它是权威：按下点确实不在图标上（桌面空白）就绝不能被过期的缓存名误收编
    let press_name = press_name?;
    let names = if !selected.is_empty() && selected.iter().any(|n| n == &press_name) {
        selected
    } else {
        selected.clear();
        vec![press_name]
    };
    // 回收站判定在钩子层已要求桌面上下文且不是拖回收站自己；这里再兜底一层，防止异常路径误判
    let to_recycle_bin = d.recycle
        && d.over_desktop
        && names.iter().any(|n| !app::is_recycle_bin_name(n));
    Some(app::IconDrop {
        names,
        point: d.release,
        over_desktop: d.over_desktop,
        to_recycle_bin,
        // 松手瞬间已锁定的目标围栏（钩子按当时显示几何解析），后续卷起/移动不再改变结果
        target: app::DropTarget::Snapshot(d.target),
    })
}

pub(crate) unsafe fn create_tray_window() {
    unsafe {
        let Ok(hm) = GetModuleHandleW(None) else { return };
        let hinst = HINSTANCE(hm.0);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(tray_proc),
            hInstance: hinst,
            lpszClassName: tray_class(),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        match CreateWindowExW(
            // WS_EX_LAYERED + 全透明：弹菜单时需要临时以 1x1 可见状态成为前台窗口，
            // 而 Win32 规定 TrackPopupMenu 的宿主必须是前台，否则点击菜单外不会自动关闭。
            WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            tray_class(),
            w!("Corral Tray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => {
                let _ = windows::Win32::UI::WindowsAndMessaging::SetLayeredWindowAttributes(
                    h,
                    COLORREF(0),
                    0,
                    windows::Win32::UI::WindowsAndMessaging::LWA_ALPHA,
                );
                TRAY_HWND.store(h.0 as isize, Ordering::Relaxed);
                crate::dock::set_ack_hwnd(h.0 as isize);
                tray_notify_add(h);
            }
            Err(e) => log_error!("创建托盘窗口失败: {e}"),
        }
    }
}

/// 退出：按配置把图标放回接管前的位置，恢复被 Peek 隐藏的图标层，然后销毁所有窗口；
/// 最后（除非开启了「退出时还原位置」）把桌面图标按当前排序重新自动整理回左侧。
pub(crate) unsafe fn exit_app() {
    unsafe {
        let handles: Vec<isize>;
        let arrange: bool;
        {
            let mut a = app::app().borrow_mut();
            // Peek 浮空预览是运行时状态：退出时一并归零（预览中 DefView 本已显示）
            a.peek_showing = false;
            if a.icons_hidden {
                if let Some(d) = a.desk.as_ref() {
                    let _ = ShowWindow(d.defview, SW_SHOW);
                }
                a.icons_hidden = false;
            }
            if a.desk.is_some() && a.cfg.restore_on_exit && a.cfg.desktop_backup.is_some() {
                a.restore_positions_only();
            }
            // 退出时无论如何都把接管期间关掉的「自动排列图标 / 对齐到网格」还回用户原设置，
            // 否则退出 Corral 后桌面的这两项设置会一直处于被关闭状态。
            // 原值持久化在配置里：即使上次被强杀，也能恢复用户最初的设置。
            let saved_flags = a.cfg.desktop_folder_flags.unwrap_or(0);
            if let Some(d) = a.desk.as_ref()
                && d.restore_folder_flags(saved_flags) {
                    a.cfg.desktop_folder_flags = None;
                }
            arrange = a.cfg.arrange_on_exit && !a.cfg.restore_on_exit && a.desk.is_some();
            a.save();
            handles = a.hwnds.values().copied().collect();
        }
        // 退出前必须清掉桌面 ListView 的裁剪 region，否则图标会被永久挖掉；
        // 同时关闭箭头隐藏开关，让钩子把快捷方式 overlay 位写回再重画
        crate::dock::set_hide_arrows(false);
        clear_icon_clipping();
        close_settings_window();
        close_quick_hide_hint();
        for v in handles {
            let _ = DestroyWindow(hwnd_from(v));
        }
        app::app().borrow_mut().hwnds.clear();
        let tray = TRAY_HWND.swap(0, Ordering::Relaxed);
        if tray != 0 {
            let _ = DestroyWindow(hwnd_from(tray));
        }
        // 面板窗口 / 裁剪都撤干净后再整理桌面：按当前排序方式（名称等）把所有图标
        // 重新从左列起排满，围栏里原来的图标也一起回到整齐的桌面排列，而不是留在原地。
        if arrange {
            let mut a = app::app().borrow_mut();
            let ok = a.desk.as_ref().map(|d| d.arrange_icons()).unwrap_or(false);
            if ok {
                // 快照同步成整理后的布局：下次「还原桌面图标位置」回到整齐的桌面
                let backup = match a.desk.as_ref() {
                    Some(d) => {
                        let lv = d.lv_origin;
                        let icons: Vec<crate::config::IconPos> = d
                            .read_icons()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|i| crate::config::IconPos {
                                name: i.name,
                                x: i.x + lv.0,
                                y: i.y + lv.1,
                            })
                            .collect();
                        (!icons.is_empty()).then_some(icons)
                    }
                    None => None,
                };
                if let Some(b) = backup {
                    a.cfg.desktop_backup = Some(b);
                    a.save();
                }
            }
        }
        // 优雅退出已经自己整理过桌面：清掉 DLL 里记录的可执行路径，
        // 避免钩子随后发现进程结束时又拉起 `corral --arrange` 重复整理一遍
        crate::dock::disable_owner_helper();
        PostQuitMessage(0);
    }
}

/// 上一次尝试重连桌面的时刻（避免 Explorer 还没起来时每个看门狗拍都跑一次 COM 枚举）
static REATTACH_LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Explorer 重启（崩溃 / 手动结束 / 更新）后旧桌面 ListView、围栏子窗口和注入的钩子全部销毁：
/// 校验缓存的桌面句柄是否还有效，失效则重新连接桌面、重建围栏窗口并重新接管图标。
/// 启动时桌面尚未就绪（开机自启早于 explorer / 登出重登，纯窗口模式）也由这里延迟接入。
/// 由 `TaskbarCreated` 广播、看门狗与延迟接入重试定时器共同触发（每秒最多尝试一次）。
pub(crate) unsafe fn reattach_desktop() -> bool {
    unsafe {
        // 先算完状态并释放 App 借用：纯窗口模式分支要调用 try_attach_desktop 内部会 borrow_mut，
        // 不能带着 match 里的只读借用进去（否则 RefCell already borrowed）
        let desk_state = {
            let Ok(a) = app::app().try_borrow() else { return false };
            a.desk.as_ref().map(|d| {
                !IsWindow(Some(d.defview)).as_bool()
                    || !IsWindow(Some(d.lv)).as_bool()
                    || !IsWindow(Some(d.host)).as_bool()
            })
        };
        let Some(desk_lost) = desk_state else {
            return try_attach_desktop();
        };
        if !desk_lost {
            return false;
        }
        let now = GetTickCount64();
        let last = REATTACH_LAST.load(Ordering::Relaxed);
        if now.saturating_sub(last) < 1000 {
            return false;
        }
        REATTACH_LAST.store(now, Ordering::Relaxed);
        let desk = match crate::desktop::Desktop::open() {
            Ok(d) => d,
            Err(_) => {
                // explorer 刚被拉起时桌面视图可能还没就绪：等下一拍看门狗再试
                return false;
            }
        };
        log_info!("检测到 Explorer 重启，正在重新连接桌面图标层");
        // 新桌面上重新关掉「自动排列图标 / 对齐网格」（Explorer 重启后可能被恢复默认），并同步持久化原值
        ensure_free_positioning_persist(&desk);
        // 旧窗口已随旧 Explorer 销毁：清掉所有旧句柄、动画、图标位置缓存，换上新桌面
        {
            let mut a = app::app().borrow_mut();
            a.hwnds.clear();
            a.frames.clear();
            a.drag = None;
            a.rollup_anims.clear();
            a.reflows.clear();
            a.slides.clear();
            a.slides_hold = None;
            a.avoid.clear();
            a.avoid_hold = None;
            a.expected.clear();
            a.icon_screen.clear();
            a.icon_screen_idx.clear();
            a.local_layout.clear();
            a.icon_indices.clear();
            a.drawn_local.clear();
            a.move_pending.clear();
            a.known.clear();
            a.free_seen.clear();
            a.free_watch_ticks = 0;
            a.icons_hidden = false;
            a.peek_showing = false;
            a.renaming = false;
            a.menu_open = false;
            a.hint_open = false;
            a.apply_desktop(Some(desk), crate::platform::capture_screen_env());
        }
        // 后台桌面 I/O 线程切到新桌面连接（旧代次回执全部作废，得赶在下面清裁剪/钉子之前）
        crate::platform::reset_desk_io();
        // 旧桌面重连后速隐状态已重置：提示窗也一并收起，避免残留半屏提示
        close_quick_hide_hint();
        // 旧 Explorer 的钩子已经消失：清掉共享状态里的裁剪 / 钉子 / 面板，并让绘制缓存全部作废
        crate::dock::reset_after_explorer_restart();
        reset_render_caches();
        clear_icon_clipping();
        // 新桌面上必须重新关掉「自动排列图标 / 对齐网格」，再建回围栏窗口
        let fences: Vec<FenceConfig> = app::app().borrow().cfg.fences.clone();
        for f in &fences {
            match create_fence_window(f) {
                Ok(h) => {
                    app::app().borrow_mut().hwnds.insert(f.id, h.0 as isize);
                }
                Err(e) => log_error!("重建围栏窗口失败 ({}): {e:#}", f.title),
            }
        }
        // 按当前配置把所有归属图标重新摆回各自围栏格子
        let _ = app::app().borrow_mut().sync_icons(true, None);
        update_icon_clipping();
        for f in &fences {
            refresh_by_id(f.id);
        }
        crate::dock::flush();
        log_info!("Explorer 重启重连完成：已重建 {} 个围栏", fences.len());
        true
    }
}

/// 桌面已连接但 Shell 视图接口当时尚未就绪（Explorer 重启 / 登录早期常见）：
/// 同步定时器每拍调用一次补拿接口，拿到后重新关闭「自动排列 / 对齐网格」并持久化原值。
/// 返回 true 表示本次刚补齐。视图已就绪时只是一次廉价检查。
pub(crate) unsafe fn retry_desktop_view() -> bool {
    let mut a = match app::app().try_borrow_mut() {
        Ok(a) => a,
        Err(_) => return false,
    };
    if a.desk.as_ref().is_none_or(|d| d.has_view()) {
        return false;
    }
    let saved = a.cfg.desktop_folder_flags.unwrap_or(0);
    let Some(d) = a.desk.as_mut() else { return false };
    if !d.ensure_view() {
        return false;
    }
    let (orig, ok) = d.ensure_free_positioning(saved);
    let mut changed = false;
    if orig != saved {
        a.cfg.desktop_folder_flags = (orig != 0).then_some(orig);
        changed = true;
    }
    if changed {
        a.save();
    }
    if !ok {
        log_warn!("Shell 视图接口补齐后仍未能关闭桌面自动排列 / 对齐网格，图标位置可能被 Explorer 重置");
    }
    true
}

/// 关闭桌面「自动排列图标 / 对齐网格」并把原始标志持久化（幂等；失败只记警告）
unsafe fn ensure_free_positioning_persist(desk: &crate::desktop::Desktop) {
    let saved_flags = app::app()
        .try_borrow()
        .map(|a| a.cfg.desktop_folder_flags.unwrap_or(0))
        .unwrap_or(0);
    let (orig_flags, ok) = desk.ensure_free_positioning(saved_flags);
    if orig_flags != saved_flags {
        let mut a = app::app().borrow_mut();
        a.cfg.desktop_folder_flags = (orig_flags != 0).then_some(orig_flags);
        a.save();
    }
    if !ok {
        log_warn!("未能关闭桌面自动排列 / 对齐网格，图标位置可能被 Explorer 重置");
    }
}

/// 纯窗口模式（启动时桌面图标层未就绪，如开机自启早于 explorer / 登出重登）下的延迟接入：
/// Explorer 桌面就绪后连接桌面、关掉自动排列、换挂载窗口、初始化绘制钩子并补齐钩子与定时器。限频 1s。
unsafe fn try_attach_desktop() -> bool {
    unsafe {
        let now = GetTickCount64();
        if now.saturating_sub(REATTACH_LAST.load(Ordering::Relaxed)) < 1000 {
            return false;
        }
        REATTACH_LAST.store(now, Ordering::Relaxed);
        let Ok(desk) = crate::desktop::Desktop::open() else {
            return false;
        };
        log_info!("桌面图标层已就绪，开始延迟接入（此前为纯窗口模式）");
        ensure_free_positioning_persist(&desk);
        // 纯窗口模式建的顶层围栏窗口还在，先拆掉（挂载态会重建为 Progman 子窗口）
        let old_windows: Vec<isize> = app::app()
            .try_borrow()
            .map(|a| a.hwnds.values().copied().collect())
            .unwrap_or_default();
        for h in old_windows {
            let _ = DestroyWindow(hwnd_from(h));
        }
        {
            let mut a = app::app().borrow_mut();
            a.hwnds.clear();
            a.frames.clear();
            a.drag = None;
            a.rollup_anims.clear();
            a.reflows.clear();
            a.slides.clear();
            a.slides_hold = None;
            a.avoid.clear();
            a.avoid_hold = None;
            a.expected.clear();
            a.icon_screen.clear();
            a.icon_screen_idx.clear();
            a.local_layout.clear();
            a.icon_indices.clear();
            a.drawn_local.clear();
            a.move_pending.clear();
            a.known.clear();
            a.free_seen.clear();
            a.free_watch_ticks = 0;
            a.icons_hidden = false;
            a.peek_showing = false;
            a.renaming = false;
            a.menu_open = false;
            a.hint_open = false;
            a.apply_desktop(Some(desk), crate::platform::capture_screen_env());
        }
        // 后台桌面 I/O 线程切到刚接入的桌面连接（旧代次回执全部作废）
        crate::platform::reset_desk_io();
        // 纯窗口模式启动时没有加载壁纸（挂载模式合成假透明背景要用）
        let (vx, vy, vw, vh) = crate::platform::virtual_screen();
        let wallpaper = crate::wallpaper::Wallpaper::load(vx, vy, vw.max(1) as usize, vh.max(1) as usize);
        app::app().borrow_mut().wallpaper = Some(wallpaper);
        crate::dock::init();
        reset_render_caches();
        close_quick_hide_hint();
        clear_icon_clipping();
        let fences: Vec<FenceConfig> = app::app().borrow().cfg.fences.clone();
        for f in &fences {
            match create_fence_window(f) {
                Ok(h) => {
                    app::app().borrow_mut().hwnds.insert(f.id, h.0 as isize);
                }
                Err(e) => log_error!("延迟接入重建围栏窗口失败 ({}): {e:#}", f.title),
            }
        }
        // 钩子与同步 / 看门狗定时器：启动时纯窗口模式没装，接入后补齐
        install_desk_runtime();
        let _ = app::app().borrow_mut().sync_icons(true, None);
        update_icon_clipping();
        for f in &fences {
            refresh_by_id(f.id);
        }
        crate::dock::flush();
        log_info!("桌面图标层延迟接入完成：已重建 {} 个围栏", fences.len());
        true
    }
}
