use super::*;

pub(super) unsafe fn write_shared(d: &mut Dock) {
    unsafe {
        let s = d.shared;
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).version), d.version.wrapping_add(1));
        let hc = d.hidden.len().min(MAX_RECTS);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).hidden_count), hc as u32);
        for (i, h) in d.hidden.iter().take(hc).enumerate() {
            (*s).hidden[i] = [h.0, h.1, h.2, h.3];
        }
        // 进程内位置驱动：把同一份逐帧目标位置交给 explorer 内的 DLL 推进真实图标位置。
        // DLL 判定驱动不可用（置 drive_failed）后先回退旧 pins+ghost 路径，冷却 2 秒再重试，
        // 最多重试 DRIVE_MAX_RETRIES 次，仍失败才本次会话永久禁用（避免瞬时 view 未就绪就永久退化）。
        const DRIVE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
        const DRIVE_MAX_RETRIES: u32 = 3;
        let failed = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_failed)) != 0;
        if failed && !d.drive_disabled {
            d.drive_disabled = true;
            d.drive_retry_at = if d.drive_retries < DRIVE_MAX_RETRIES {
                Some(Instant::now() + DRIVE_RETRY_DELAY)
            } else {
                None
            };
            log_warn!("位置驱动不可用，回退绘制平移路径（重试 {} 次）", d.drive_retries);
            // 首次判定驱动不可用：回退旧路径后当前这一帧钉子要靠绘制平移才看得出来，
            // 驱动期间没有为它发过绘制脏区，这里补一次（驱动重试成功前的几帧不会逐帧跑到这里）
            if !d.pins.is_empty() {
                let pins = std::mem::take(&mut d.pins);
                push_pin_dirty_clustered(d, &pins);
                d.pins = pins;
            }
        }
        if d.drive_disabled
            && let Some(at) = d.drive_retry_at
            && Instant::now() >= at
        {
            d.drive_disabled = false;
            d.drive_retry_at = None;
            d.drive_retries += 1;
            log_warn!("位置驱动重试第 {} 次", d.drive_retries);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_failed), 0);
            // 清空已下发帧缓存，让重试后的第一次发布必然递增 drive_seq 重新下发当前目标
            d.drive_last.clear();
        }
        let driving = !d.drive_disabled;
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_mode), driving as u32);
        // 驱动模式下 pins 语义是「驱动目标」而非「绘制平移」：不能同时写进绘制用的 pins，
        // 否则 DLL 的 keep_rects / keep_pos 会按 pin 目标偏移和校验，而驱动模式绘制走真实位置，
        // 命中测试与裁剪洞就会整体错位。绘制用的 pins 只在旧路径下发。
        let pc = if driving { 0 } else { d.pins.len().min(MAX_PINS) };
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).pin_count), pc as u32);
        for (i, p) in d.pins.iter().take(pc).enumerate() {
            (*s).pins[i] = [p.0, p.1, p.2];
        }
        if driving {
            let raw_n = d.pins.len().min(MAX_PINS);
            if raw_n > 0 {
                d.drive_clear_since = None;
                if d.drive_last.len() != raw_n || d.drive_last[..raw_n] != d.pins[..raw_n] {
                    d.drive_seq = d.drive_seq.wrapping_add(1);
                    d.drive_last.clear();
                    d.drive_last.extend_from_slice(&d.pins[..raw_n]);
                    for (i, p) in d.drive_last.iter().enumerate() {
                        (*s).drive_items[i] = [p.0, p.1, p.2];
                    }
                    std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_count), raw_n as u32);
                    std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_seq), d.drive_seq);
                }
            } else if !d.drive_last.is_empty() {
                // pins 清空只是「不再有后续目标」，不是撤销已下发但还没被 DLL 消费的最后一帧：
                // 保留 drive_items / drive_count / drive_seq 让 drive_pending 继续为真，DLL 收到
                // 本次通知后会再 kick 一次，把最后一帧落到真实图标上；消费到（或等待超时兜底）
                // 才停止下发。绝不能在这里递增 seq 写 count=0——drive_tick 看到 count==0 直接
                // 记 done，最后一帧目标被吞掉，真实图标会停在拖动/动画的中途格上。
                let done = std::ptr::read_volatile(std::ptr::addr_of!((*s).drive_done_seq));
                let since = *d.drive_clear_since.get_or_insert_with(Instant::now);
                if drive_clear_step(&d.drive_last, done == d.drive_seq, since.elapsed())
                    == DriveClearStep::Stop
                {
                    d.drive_last.clear();
                    d.drive_clear_since = None;
                    std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_count), 0);
                }
            }
        } else {
            d.drive_clear_since = None;
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).drive_count), 0);
        }
        // 脏区：屏幕坐标换算成 ListView 客户区坐标
        let (ox, oy) = lv_origin();
        let full = d.pending_full || d.pending_dirty.len() > MAX_DIRTY;
        let mut cnt = 0usize;
        if !full {
            for r in &d.pending_dirty {
                if r.right <= r.left || r.bottom <= r.top {
                    continue;
                }
                (*s).dirty[cnt] = [r.left - ox, r.top - oy, r.right - ox, r.bottom - oy];
                cnt += 1;
            }
        }
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).dirty_count), if full { 0 } else { cnt as u32 });
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).dirty_full), full as u32);
        // 面板可见区域（只有几何）：和 hidden / pins / 脏区在同一次版本写入里提交，
        // 钩子的一帧绘制会同时看到同一份状态，图标遮挡与点击穿透永远匹配面板窗口的实际位置
        let mut pn = 0usize;
        for slot in &d.panels {
            if slot.id == 0 || !slot.drawn || pn >= MAX_PANELS {
                continue;
            }
            (*s).panels[pn] = PanelDraw {
                id: slot.id,
                flags: 1,
                x: slot.x,
                y: slot.y,
                w: slot.w,
                h: slot.h,
                vis_h: slot.vis_h.clamp(0, slot.h),
            };
            pn += 1;
        }
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).panel_count), pn as u32);
        let kc = d.keep.len().min(MAX_KEEP);
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).keep_count), kc as u32);
        // 归属图标这一帧的期望客户区位置：优先取 pins / 驱动的逐帧目标，
        // 静止态取 icon_screen 的围栏格。DLL 据此挡住 Explorer 原生排序造成的
        // 「全体图标短暂散在桌面网格」——不拦截任何系统消息、不新增事件源。
        d.expect_scratch.clear();
        // 驱动模式动画中（pins 非空）真实位置由 DLL 逐帧推进，此刻的期望位置不成立：
        // 保持 `MIN`（不校验），否则正在滑动的图标会被判成 displaced 而整项跳过绘制。
        // 刚提交完真实位置的一小段宽限期内同样不校验：Explorer 的移动补间还没走完时
        // 读到的仍是过渡位置，判成错位会把刚落到格子里的图标整项跳过（动画收尾闪一下）。
        let settling = MOVES_INFLIGHT.load(Ordering::Acquire) > 0
            || d.move_grace_until.is_some_and(|t| Instant::now() < t);
        let check_static = !driving || (d.pins.is_empty() && !settling);
        if check_static
            && let Some(a) = crate::app::try_app().and_then(|c| c.try_borrow().ok())
        {
            for (n, x, y) in &a.icon_screen {
                // 松手瞬间预认领的图标：当前位置就是松手点，还没有格子坐标可校验
                if !a.preclaimed.is_empty() && a.preclaimed.contains(n) {
                    continue;
                }
                // 正拖向回收站等待删除的图标：真实位置在回收站上，不能按围栏格判成错位隐藏
                if !a.recycling.is_empty() && a.recycling.contains_key(n) {
                    continue;
                }
                if let Some(&idx) = a.icon_indices.get(n) {
                    d.expect_scratch.insert(idx, [x - ox, y - oy]);
                }
            }
        }
        if !driving {
            for &(idx, x, y) in &d.pins {
                d.expect_scratch.insert(idx, [x, y]);
            }
        }
        for (i, &(idx, cw, ch, fl)) in d.keep.iter().take(kc).enumerate() {
            (*s).keep[i] = idx;
            (*s).keep_cell_w[i] = cw.clamp(0, i16::MAX as i32) as i16;
            (*s).keep_cell_h[i] = ch.clamp(0, i16::MAX as i32) as i16;
            (*s).keep_flags[i] = fl;
            (*s).keep_pos[i] = d.expect_scratch.get(&(idx as i32)).copied().unwrap_or([i32::MIN, i32::MIN]);
        }
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).hide_arrows), d.hide_arrows as u32);
        (*s).hover_cursor = HOVER_CURSOR_KIND.load(Ordering::Relaxed);
        (*s).ack_hwnd = ACK_HWND.load(Ordering::Relaxed);
        let nv = d.version.wrapping_add(2) & !1;
        std::ptr::write_volatile(std::ptr::addr_of_mut!((*s).version), nv);
        d.version = nv;
    }
}

/// 往待画脏区里加一块（超过上限就升级为整屏重画）
pub(super) fn publish(
    hidden: Option<&[(i32, i32, i32, i32)]>,
    pins: Option<&[(i32, i32, i32)]>,
    keep: Option<&[(u32, i32, i32, u8)]>,
) {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    publish_inner(d, hidden, pins, keep);
}

/// `publish` 的已持锁版本：调用方已经拿着 `DOCK` 锁时直接调用，避免重复加锁。
pub(super) fn publish_inner(
    d: &mut Dock,
    hidden: Option<&[(i32, i32, i32, i32)]>,
    pins: Option<&[(i32, i32, i32)]>,
    keep: Option<&[(u32, i32, i32, u8)]>,
) {
    if d.shared.is_null() {
        return;
    }
    let mut changed = false;
    if let Some(h) = hidden
        && d.hidden != h {
            // 只重画隐藏区的变化部分（新旧矩形的对称差），卷帘每帧只多出 / 收回一条窄带，
            // 不能把整块隐藏区都丢给 explorer 重画——那样一帧就要几十毫秒，动画必卡
            let mut old = std::mem::take(&mut d.hidden_old_scratch);
            let mut new = std::mem::take(&mut d.hidden_new_scratch);
            let mut diffs = std::mem::take(&mut d.hidden_diffs_scratch);
            let mut diff_cur = std::mem::take(&mut d.diff_cur_scratch);
            let mut diff_next = std::mem::take(&mut d.diff_next_scratch);
            old.clear();
            old.extend(d.hidden.iter().map(hidden_rect));
            new.clear();
            new.extend(h.iter().map(hidden_rect));
            diffs.clear();
            for r in &old {
                rect_diff_into(*r, &new, &mut diffs, &mut diff_cur, &mut diff_next);
            }
            for r in &new {
                rect_diff_into(*r, &old, &mut diffs, &mut diff_cur, &mut diff_next);
            }
            for rc in &diffs {
                push_dirty_rect(d, *rc);
            }
            old.clear();
            new.clear();
            diffs.clear();
            d.hidden_old_scratch = old;
            d.hidden_new_scratch = new;
            d.hidden_diffs_scratch = diffs;
            d.diff_cur_scratch = diff_cur;
            d.diff_next_scratch = diff_next;
            d.hidden = h.to_vec();
            changed = true;
        }
    if let Some(p) = pins
        && d.pins != *p {
            // 旧钉子必须取当前这一份 d.pins：之前误取 prev_pins 会落后一帧，
            // 旧位置漏标脏就会留残影。两个 Vec 交替租用，避免每帧分配。
            let mut old = std::mem::take(&mut d.prev_pins);
            std::mem::swap(&mut old, &mut d.pins);
            d.pins.clear();
            d.pins.extend_from_slice(p);
            // 只处理「位置真的变了」的钉子（旧位置 + 新位置都要标脏，否则会留残影或整颗消失）。
            // 两个 Vec 交替租用，避免每帧分配。
            let mut changed_old = std::mem::take(&mut d.changed_old_scratch);
            let mut changed_new = std::mem::take(&mut d.changed_new_scratch);
            changed_old.clear();
            changed_new.clear();
            for item in &old {
                if !p.contains(item) {
                    changed_old.push(*item);
                }
            }
            for item in p {
                if !old.contains(item) {
                    changed_new.push(*item);
                }
            }
            // 驱动模式（`!drive_disabled`）下 pins 是「位置目标」而不是「绘制平移」：
            // DLL 在 explorer 内逐帧把真实图标挪过去，脏区必须只覆盖真正在动的那些图标
            // （`push_pin_dirty_precise`）；绝不按 240px 聚类块标脏——那会把邻格图标也卷进
            // 同步重绘，每帧重绘大半张桌面，动画期间脏区还会越积越大，最后合成整屏刷新，
            // 表现就是拖入图标时先卡顿、随后整屏闪一下。旧路径（驱动不可用）仍按 240px
            // 块聚类，避免分散的钉子合成一个全屏大脏区。
            if d.drive_disabled || d.shared.is_null() {
                push_pin_dirty_clustered(d, &changed_old);
                push_pin_dirty_clustered(d, &changed_new);
            } else {
                push_pin_dirty_precise(d, &changed_old);
                push_pin_dirty_precise(d, &changed_new);
                // 即使本帧没有脏区（静止 + 只改了目标位置）也必须把位置帧写出去并通知 DLL
                d.drive_dirty = true;
                d.need_post = true;
            }
            changed_old.clear();
            changed_new.clear();
            d.changed_old_scratch = changed_old;
            d.changed_new_scratch = changed_new;
            d.prev_pins = old;
            changed = true;
        }
    if let Some(k) = keep
        && d.keep != k {
            d.keep = k.to_vec();
            changed = true;
            // 归属变化只需要重画「归属状态真正变了的那几个图标」，由调用方
            // （push_visual_clip）按变化的项提交精确脏矩形；这里绝不把整块面板标脏——
            // 否则拖入新图标时整面围栏（连同其它图标）都会被拖进 Explorer 的移动补间重绘里闪一遍。
        }
    let _ = changed;
}

/// 需要重绘的范围
pub(crate) enum Dirty {
    /// 整个桌面图标列表（退出 / 清理时用）
    Full,
    /// 只重绘这几块屏幕矩形
    Rects(Vec<RECT>),
}

/// 请钩子重绘桌面图标列表（**异步**，不阻塞主线程）。
///
/// 返回 `Some(版本号)`：已把累积的脏区（连同 hidden / pins / 面板可见区域）写进共享内存并通知钩子；
/// 返回 `None`：钩子不可用，或根本没有任何需要钩子重画的内容（面板像素由围栏窗口自绘，不经这里）。
///
/// 列表重绘耗时与面积成正比，所以只画必须画的部分（卷帘是让出/盖住的那条窄带，
/// 拖动是旧位置的让出条带 + 新位置整块）。脏区会一直累积到钩子确认画完为止。
pub(crate) fn request_redraw(dirty: Dirty) -> Option<u32> {
    let mut guard = DOCK.lock().ok()?;
    let d = guard.as_mut()?;
    unsafe {
        if !inject_if_needed(d) {
            return None;
        }
        match dirty {
            Dirty::Full => {
                d.pending_dirty.clear();
                d.pending_full = true;
                d.need_post = true;
            }
            Dirty::Rects(rects) => {
                for r in rects {
                    push_dirty_rect(d, r);
                }
            }
        }
        if !d.need_post {
            // 没有新脏区（例如只改了面板自身的悬停控件）：不需要钩子重画
            return None;
        }
        if !needs_send(d) {
            d.need_post = false;
            return None;
        }
        write_shared(d);
        let ver = d.version;
        d.need_post = false;
        d.drive_dirty = false;
        if let Some(w) = dll_window() {
            let _ = PostMessageW(Some(w), d.msg, WPARAM(0), LPARAM(0));
        }
        Some(ver)
    }
}

/// 是否还有必须写给钩子的内容：待画脏区，或驱动模式下待下发的位置帧
pub(super) fn needs_send(d: &Dock) -> bool {
    d.pending_full || !d.pending_dirty.is_empty() || d.drive_dirty
}

/// 把之前 `publish` 累积下来但还没通知钩子重画的脏区发出去（不延后任何面板几何）
pub(crate) fn flush() {
    let Ok(mut guard) = DOCK.lock() else { return };
    let Some(d) = guard.as_mut() else { return };
    unsafe {
        if !d.need_post {
            return;
        }
        if !needs_send(d) {
            d.need_post = false;
            return;
        }
        if !inject_if_needed(d) {
            return;
        }
        write_shared(d);
        d.need_post = false;
        d.drive_dirty = false;
        if let Some(w) = dll_window() {
            let _ = PostMessageW(Some(w), d.msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// 最近一次写进共享内存的版本号（供动画等待 explorer 真正画完最终帧）
pub(crate) fn current_version() -> u32 {
    DOCK.lock().ok().and_then(|g| g.as_ref().map(|d| d.version)).unwrap_or(0)
}

/// 钩子已回执画完的最新版本号
pub(crate) fn painted_version() -> u32 {
    DOCK.lock().ok().and_then(|g| g.as_ref().map(|d| d.painted)).unwrap_or(0)
}

/// 进程内驱动是否已消费到最新一帧位置：没有待消费帧、驱动未启用或被 DLL 判失败时返回 true。
/// 动画收尾必须等它，否则清掉 pins 会把最后一帧 drive_count 置 0，DLL 直接跳过、
/// 最终位置只能靠旧路径再搬一次（多一次真实移动 = 闪一下）。
pub(crate) fn acked(version: u32) {
    if let Ok(mut guard) = DOCK.lock()
        && let Some(d) = guard.as_mut() {
            if (version.wrapping_sub(d.painted) as i32) > 0 {
                d.painted = version;
            }
            // 回执的版本已经是当前最新版本：累积的脏区都画完了，可以清账
            if (d.version.wrapping_sub(d.painted) as i32) <= 0 {
                d.pending_dirty.clear();
                d.pending_full = false;
            }
        }
}
