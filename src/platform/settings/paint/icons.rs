//! 设置窗口侧边栏：12 个页面的导航图标配色与简笔图形（纯 GDI 绘制，状态由调用方提供）。

use super::*;

/// 每页导航图标的（底板配色, 图形编号）；测试据此保证 12 页图标互不重复
pub(super) fn nav_style(page: Page) -> ([u8; 3], i32) {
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
pub(super) fn nav_icon(hdc: HDC, px: i32, py: i32, size: i32, page: Page) {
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
