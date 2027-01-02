//! 外观动作：预设色 / 自定义色 / HSV 调整 / 不透明度 / 主题 / 卷折触发间距。

use super::*;
use crate::config::PALETTE;

pub(in crate::platform::settings) fn apply_color(st: &mut SettingsState, idx: usize) {
    let idx = idx.min(PALETTE.len() - 1);
    let target = valid_target(st);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id) {
                    f.color = idx;
                    // 点选预设色块 = 回到预设颜色，清掉自定义色覆盖
                    f.custom_color = None;
                    refresh.push(id);
                }
            }
            None => {
                st.personal_target = None;
                a.cfg.settings.default_color = idx;
                for f in &mut a.cfg.fences {
                    f.color = idx;
                    f.custom_color = None;
                    refresh.push(f.id);
                }
            }
        }
        a.save();
    }
    refresh_list(&refresh);
}

/// 外观 HSV 调整字段
#[derive(Clone, Copy, PartialEq, Eq)]
enum HsvField {
    Hue,
    Saturation,
    Brightness,
}

/// 把色相 / 饱和度 / 亮度写到目标围栏（全部围栏时逐个写），仅在值变化时刷新，
/// 与不透明度滑杆一样：拖动过程只改内存，松手由设置窗口统一落盘。
fn apply_hsv(st: &mut SettingsState, field: HsvField, value: f32) {
    let target = valid_target(st);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        let set_one = |f: &mut crate::config::FenceConfig, refresh: &mut Vec<u32>| {
            let changed = match field {
                HsvField::Hue => {
                    let v = value.clamp(-180.0, 180.0);
                    if (f.hue_shift - v).abs() > 1e-4 {
                        f.hue_shift = v;
                        true
                    } else {
                        false
                    }
                }
                HsvField::Saturation => {
                    // 配置 sanitize 会把 <= 0 的饱和度重置为 1：下限留 0.001（视觉仍是灰阶）
                    let v = value.clamp(0.001, 2.0);
                    if (f.saturation - v).abs() > 1e-4 {
                        f.saturation = v;
                        true
                    } else {
                        false
                    }
                }
                HsvField::Brightness => {
                    let v = value.clamp(0.001, 2.0);
                    if (f.brightness - v).abs() > 1e-4 {
                        f.brightness = v;
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                refresh.push(f.id);
            }
        };
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id) {
                    set_one(f, &mut refresh);
                }
            }
            None => {
                st.personal_target = None;
                for f in &mut a.cfg.fences {
                    set_one(f, &mut refresh);
                }
            }
        }
    }
    if refresh.is_empty() {
        return;
    }
    refresh_list(&refresh);
}

pub(in crate::platform::settings) fn apply_hue(st: &mut SettingsState, deg: i32) {
    apply_hsv(st, HsvField::Hue, deg.clamp(-180, 180) as f32);
}

pub(in crate::platform::settings) fn apply_saturation_pct(st: &mut SettingsState, pct: i32) {
    apply_hsv(st, HsvField::Saturation, pct.clamp(0, 200) as f32 / 100.0);
}

pub(in crate::platform::settings) fn apply_brightness_pct(st: &mut SettingsState, pct: i32) {
    apply_hsv(st, HsvField::Brightness, pct.clamp(0, 200) as f32 / 100.0);
}

/// 写入自定义背景色（全部围栏时逐个写；配置没有默认 custom_color 字段）
pub(in crate::platform::settings) fn apply_custom_color(st: &mut SettingsState, rgb: [u8; 3]) {
    let target = valid_target(st);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id) {
                    f.custom_color = Some(rgb);
                    refresh.push(id);
                }
            }
            None => {
                st.personal_target = None;
                for f in &mut a.cfg.fences {
                    f.custom_color = Some(rgb);
                    refresh.push(f.id);
                }
            }
        }
        a.save();
    }
    refresh_list(&refresh);
}

/// 清除自定义颜色，恢复预设调色板颜色
pub(in crate::platform::settings) fn reset_custom_color(st: &mut SettingsState) {
    let target = valid_target(st);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id)
                    && f.custom_color.take().is_some() {
                        refresh.push(id);
                    }
            }
            None => {
                st.personal_target = None;
                for f in &mut a.cfg.fences {
                    if f.custom_color.take().is_some() {
                        refresh.push(f.id);
                    }
                }
            }
        }
        a.save();
    }
    refresh_list(&refresh);
}

/// 弹出 Win32 系统取色对话框（ChooseColorW），选中后写入目标围栏的 custom_color
pub(in crate::platform::settings) fn pick_custom_color(hwnd: HWND, st: &mut SettingsState) {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::Controls::Dialogs::{
        CC_ANYCOLOR, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, CHOOSECOLOR_FLAGS, ChooseColorW,
    };
    // 初始颜色 = 当前目标围栏的有效底色（没有围栏时用默认色）
    let initial = match valid_target(st) {
        Some(id) => app::app()
            .try_borrow()
            .ok()
            .and_then(|a| a.fence(id).map(crate::app::appearance::effective_base))
            .unwrap_or(PALETTE[0].1),
        None => app::app()
            .try_borrow()
            .ok()
            .and_then(|a| a.cfg.fences.first().map(crate::app::appearance::effective_base))
            .unwrap_or(PALETTE[0].1),
    };
    let mut custom = [COLORREF(0); 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: COLORREF(
            initial[0] as u32 | ((initial[1] as u32) << 8) | ((initial[2] as u32) << 16),
        ),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CHOOSECOLOR_FLAGS(CC_RGBINIT.0 | CC_FULLOPEN.0 | CC_ANYCOLOR.0),
        ..Default::default()
    };
    let ok = unsafe { ChooseColorW(&mut cc).as_bool() };
    if !ok {
        return;
    }
    let c = cc.rgbResult.0;
    let rgb = [(c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8];
    apply_custom_color(st, rgb);
}

pub(in crate::platform::settings) fn apply_opacity_pct(st: &mut SettingsState, pct: i32) {
    let target = valid_target(st);
    let opacity = (pct.clamp(25, 100) as f32 / 100.0).clamp(0.25, 1.0);
    let mut refresh = Vec::new();
    {
        let mut a = app::app().borrow_mut();
        match target {
            Some(id) => {
                if let Some(f) = a.fence_mut(id) {
                    // 鼠标在同一档位内小幅移动会重复算出一样的值：没变化就别重刷面板
                    if (f.opacity - opacity).abs() > 1e-6 {
                        f.opacity = opacity;
                        refresh.push(id);
                    }
                }
            }
            None => {
                st.personal_target = None;
                if (a.cfg.settings.default_opacity - opacity).abs() > 1e-6 {
                    a.cfg.settings.default_opacity = opacity;
                }
                for f in &mut a.cfg.fences {
                    if (f.opacity - opacity).abs() > 1e-6 {
                        f.opacity = opacity;
                        refresh.push(f.id);
                    }
                }
            }
        }
        // 拖滑杆期间每个鼠标移动都会调到这里：只改内存不落盘，松手时由设置窗口统一保存，
        // 避免一次拖动写出几十次完整 JSON + 临时文件改名
    }
    if refresh.is_empty() {
        return;
    }
    refresh_list(&refresh);
}

pub(in crate::platform::settings) fn apply_theme(hwnd: HWND, st: &mut SettingsState, mode: crate::config::ThemeMode) {
    {
        let mut a = app::app().borrow_mut();
        if a.cfg.settings.theme != mode {
            a.cfg.settings.theme = mode;
            a.save();
        }
    }
    st.theme = paint::resolve_theme();
    unsafe { apply_window_theme(hwnd) };
}

pub(in crate::platform::settings) fn apply_hover_pad(_st: &mut SettingsState, pad: i32) {
    let pad = pad.clamp(0, 40);
    let mut a = app::app().borrow_mut();
    if a.cfg.settings.rollup_hover_pad != pad {
        // 同上：拖动过程只改内存，松手时统一落盘
        a.cfg.settings.rollup_hover_pad = pad;
    }
}
