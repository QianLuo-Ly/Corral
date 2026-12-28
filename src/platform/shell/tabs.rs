//! Tab 组（标签组）切换的平台层流程：`switch_tab` 与钩子投递辅助 `post_tab_switch`。
//! 数据管理（合并 / 拆组 / 激活成员记录 / 几何联动）在 `app::tabs` 里；这里负责收尾交互、
//! 刷新成员窗口与面板、重算图标裁剪并让图标落位。

use crate::platform::*;

/// 低层鼠标钩子内点击标签后投递切换消息（绝不在钩子里同步渲染面板）：
/// 消息发到成员围栏自己的窗口，由主线程消息循环执行完整 `switch_tab` 流程。
pub(crate) fn post_tab_switch(group_id: u32, member_id: u32) {
    let h = app::try_app()
        .and_then(|c| c.try_borrow().ok())
        .and_then(|a| a.hwnds.get(&member_id).copied());
    if let Some(v) = h {
        unsafe {
            let _ = PostMessageW(
                Some(hwnd_from(v)),
                WM_APP_SWITCH_TAB,
                WPARAM(group_id as usize),
                LPARAM(member_id as isize),
            );
        }
    }
}

/// 切换标签组内当前激活成员（平台层完整流程，可重复调用、幂等）：
/// 1. 安全收尾正在进行的交互（与切桌面页同一套）：命名框提交、拖动丢弃、落点高亮 / 悬停 / 菜单 /
///    右键框选 / 卷折动画清理；
/// 2. 数据层：校验并写入激活成员（共享折叠态沿用切换前），按目标成员图标行数把共享几何长高到足够
///    并同步全组，清空拖动 / 换行补间 / 卷折动画；
/// 3. 平台层：逐个成员 `refresh_by_id`（激活成员恢复可见并重画标签条；非激活成员隐藏窗口、撤掉面板
///    与帧缓存），挂载态校正 Z 序，重算图标裁剪，`sync_and_redraw` 把激活成员图标摆回共享格子、
///    非激活成员图标停放到虚拟桌面之外，最后 flush 并同步 Folder Portal 显隐。
///
/// 返回是否切换成功（目标成员不属于该组 / 已是激活成员 / 组无效返回 false）。
pub(crate) unsafe fn switch_tab(group_id: u32, member_id: u32) -> bool {
    unsafe {
        // ---- 1. 交互状态收尾（这些调用内部会借 App，必须先于下面的可变借用） ----
        rename::finish_rename(true);
        hide_drop_highlight();
        hide_selection_overlay();
        PENDING_MENU.store(0, Ordering::Relaxed);
        PENDING_DESKTOP.store(false, Ordering::Relaxed);
        HOVER_TITLE.store(0, Ordering::Relaxed);
        ROLLUP_OPEN.store(0, Ordering::Relaxed);
        HOVER_CURSOR.store(0, Ordering::Relaxed);
        kill_cursor_timer();
        if let Ok(mut t) = TITLE_CLICK.lock() {
            t.id = 0;
            t.moved = false;
        }
        if let Ok(mut rd) = RIGHT_DRAG.lock() {
            rd.down = false;
            rd.creating = false;
        }
        if let Ok(mut g) = PENDING_RECT.lock() {
            *g = None;
        }
        if let Ok(mut g) = DRAFT_SNAP.lock() {
            *g = None;
        }
        // ---- 2. 数据层：只改内存配置 / 激活表，不持有借用跨平台调用 ----
        let ids: Vec<u32> = {
            let mut a = app::app().borrow_mut();
            if !a.set_tab_active(group_id, member_id) {
                return false;
            }
            // 拖动 / 换行补间 / 卷折动画全部安全终止
            a.drag = None;
            a.stop_reflows();
            a.cancel_free_avoidance();
            a.rollup_anims.clear();
            // 目标成员图标行数更多时把共享几何长高（同步全组）
            a.ensure_tab_group_fits(group_id, Some(member_id));
            a.save();
            a.cfg
                .fences
                .iter()
                .filter(|f| f.tab_group == group_id)
                .map(|f| f.id)
                .collect()
        };
        kill_reflow_timer();
        kill_rollup_timer();
        crate::dock::set_pins(&[]);
        // ---- 3. 平台层：刷新成员窗口 / 面板 / 裁剪 / 图标 / 门户 ----
        for id in &ids {
            refresh_by_id(*id);
        }
        ensure_mounted_zorder();
        update_icon_clipping();
        sync_and_redraw(false, None);
        crate::dock::flush();
        sync_portals();
        true
    }
}
