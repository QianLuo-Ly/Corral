//! 桌面图标层句柄的主线程归属：`Desktop` 由平台层持有，`App` 只保存纯数据快照 `DeskSnapshot`。
//!
//! 平台层调用点（托盘 / 渲染 / 裁剪 / 挂载 / 读图标）通过这里的 `with` / `with_mut` 访问真实
//! 桌面对象；线程局部存储保证只有主线程能碰它（`Desktop` 内的 COM 视图接口同属主线程 STA）。

use crate::app::DeskSnapshot;
use crate::desktop::Desktop;
use std::cell::RefCell;

thread_local! {
    static DESK: RefCell<Option<Desktop>> = const { RefCell::new(None) };
}

fn snapshot_of(d: &Desktop) -> DeskSnapshot {
    DeskSnapshot {
        host: d.host.0 as isize,
        defview: d.defview.0 as isize,
        lv: d.lv().0 as isize,
        host_origin: d.host_origin,
        lv_origin: d.lv_origin,
        spacing: d.spacing,
    }
}

/// 接管新的桌面连接（旧连接被替换并释放），返回交给 App 的纯数据快照
pub(crate) fn install(d: Desktop) -> DeskSnapshot {
    let snap = snapshot_of(&d);
    DESK.with(|c| *c.borrow_mut() = Some(d));
    snap
}

/// 只读访问当前桌面连接（未连接 / 重入借用时返回 None）。
/// 用 `try_borrow`：`with_mut` 的闭包里有跨进程 COM 调用（`ensure_view` / 关闭自动排列），
/// 期间消息泵可能重入到调用 `with` 的窗口过程，`borrow()` 会直接 panic，必须降级为 None。
pub(crate) fn with<R>(f: impl FnOnce(&Desktop) -> R) -> Option<R> {
    DESK.with(|c| c.try_borrow().ok().and_then(|d| d.as_ref().map(f)))
}

/// 可变访问当前桌面连接（未连接 / 重入借用时返回 None）
pub(crate) fn with_mut<R>(f: impl FnOnce(&mut Desktop) -> R) -> Option<R> {
    DESK.with(|c| c.try_borrow_mut().ok().and_then(|mut d| d.as_mut().map(f)))
}
