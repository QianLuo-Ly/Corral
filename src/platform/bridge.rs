//! 把平台能力注入 `App`（见 `app::Bridge`）：app 层不直接依赖 dock / platform / Win32。

use super::*;
use crate::app::{App, Bridge};
use crate::desktop::IconInfo;

fn bridge_apply_moves_sync(moves: &[(i32, i32, i32)]) {
    desk_host::with(|d| d.apply_moves(moves));
}

fn bridge_ensure_free_positioning(saved: u32) -> (u32, bool) {
    desk_host::with(|d| d.ensure_free_positioning(saved)).unwrap_or((saved, false))
}

fn bridge_read_icons() -> Option<Vec<IconInfo>> {
    desk_host::with(|d| d.read_icons()).flatten()
}

fn bridge_icon_count() -> Option<usize> {
    desk_host::with(|d| d.icon_count()).flatten()
}

fn bridge_icon_position(idx: i32) -> Option<(i32, i32)> {
    desk_host::with(|d| d.icon_position(idx)).flatten()
}

fn bridge_set_pin_group(group: u32, pins: &[(i32, i32, i32)]) {
    crate::dock::set_pin_group(group, pins);
}

fn bridge_clear_pin_group(group: u32) {
    clear_pin_group_settled(group);
}

/// 给 App 装上平台回调（进程启动、进入消息循环之前调用一次）
pub(crate) fn install(app: &mut App) {
    app.bridge = Bridge {
        need_anim_timer: Some(request_anim_timer),
        apply_moves: Some(apply_moves_async),
        apply_moves_sync: Some(bridge_apply_moves_sync),
        note_moves_submitted: Some(crate::dock::note_moves_submitted),
        set_pin_group: Some(bridge_set_pin_group),
        clear_pin_group: Some(bridge_clear_pin_group),
        flush: Some(crate::dock::flush),
        current_version: Some(crate::dock::current_version),
        painted_version: Some(crate::dock::painted_version),
        drive_settled: Some(crate::dock::drive_settled),
        drive_pending_items: Some(crate::dock::drive_pending_items),
        dock_active: Some(crate::dock::active),
        ensure_free_positioning: Some(bridge_ensure_free_positioning),
        read_icons: Some(bridge_read_icons),
        icon_count: Some(bridge_icon_count),
        icon_position: Some(bridge_icon_position),
    };
}
