//! 多桌面页切换的平台层流程：`switch_active_page`。
//! 只改当前活动页并刷新所有围栏窗口 / 面板 / 图标裁剪 / Folder Portal；
//! 页的数据管理（新建 / 重命名 / 删除 / 围栏分页）在 `app::pages` 里。

use crate::platform::*;

/// 切换当前桌面页（平台层完整流程，可重复调用、幂等）：
/// 1. 安全收尾正在进行的交互：命名框提交收尾、拖动丢弃、右键框选取消、落点高亮 / 悬停 / 菜单 / 卷折动画清理；
/// 2. 数据层：校验页存在、写入 `cfg.active_page` 并 sanitize + 落盘（全程不跨平台调用）；
/// 3. 平台层：逐围栏 `refresh_by_id`（非当前页的隐藏窗口并撤掉面板；当前页的恢复可见并重新发布面板），
///    挂载态校正 Z 序（DefView 正下方），重算图标裁剪（非当前页归属图标立即隐藏 / 切回后立即恢复），
///    同步图标落位并 flush，最后同步 Folder Portal 门户显隐。
///
/// 返回是否切换成功（目标页不存在返回 false）。
pub(crate) unsafe fn switch_active_page(page_id: u32) -> bool {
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
        // ---- 2. 数据层：只改内存配置 + 落盘，不持有借用跨平台调用 ----
        let ids: Vec<u32> = {
            let mut a = app::app().borrow_mut();
            if !a.page_exists(page_id) {
                return false;
            }
            // 拖动 / 换行补间 / 拖放滑动 / 卷折动画全部安全终止（丢弃半截拖动几何，不提交）
            a.drag = None;
            a.stop_reflows();
            a.cancel_free_avoidance();
            a.rollup_anims.clear();
            let _ = a.set_active_page(page_id);
            a.cfg.fences.iter().map(|f| f.id).collect()
        };
        kill_reflow_timer();
        kill_rollup_timer();
        crate::dock::set_pins(&[]);
        // ---- 3. 平台层：刷新窗口 / 面板 / 裁剪 / 图标 / 门户 ----
        for id in ids {
            refresh_by_id(id);
        }
        // 恢复显示的围栏窗口重新贴回 DefView 正下方（挂载态）；隐藏窗口自动跳过
        ensure_mounted_zorder();
        update_icon_clipping();
        sync_and_redraw(false, None);
        crate::dock::flush();
        sync_portals();
        true
    }
}
