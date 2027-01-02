//! 系统主题 / 强调色查询：Mica 色调与设置页预览共用。

/// 当前 Windows 强调色（Mica 色调）：优先 DWM 取色（随系统强调色变化实时生效），
/// 失败时退回注册表 AccentColor / ColorizationColor，再失败用默认蓝。
pub(crate) fn system_accent() -> [u8; 3] {
    use windows::core::BOOL;
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let mut c = 0u32;
    let mut opaque = BOOL(0);
    if unsafe { DwmGetColorizationColor(&mut c, &mut opaque) }.is_ok() && (c & 0x00FF_FFFF) != 0 {
        return [((c >> 16) & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, (c & 0xFF) as u8];
    }
    use std::sync::OnceLock;
    static FALLBACK: OnceLock<[u8; 3]> = OnceLock::new();
    *FALLBACK.get_or_init(|| {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software\\Microsoft\\Windows\\DWM") {
            if let Ok(v) = k.get_value::<u32, _>("AccentColor") {
                // 0xAABBGGRR
                return [(v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, ((v >> 16) & 0xFF) as u8];
            }
            if let Ok(v) = k.get_value::<u32, _>("ColorizationColor") {
                // 0xAARRGGBB
                return [((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8];
            }
        }
        [72, 148, 255]
    })
}
