//! Corral 桌面右键菜单扩展：在桌面空白处的原生右键菜单里加一项「配置 Corral」，
//! 点击后启动 `corral.exe --settings` 打开设置窗口。
//!
//! Win11 顶层新菜单只接受带包身份的扩展：本 DLL 由稀疏 MSIX 包
//! （`Corral.DesktopMenu`，同目录的 `corral_desktopmenu.msix`）注册为
//! `Directory\Background` 的 `IExplorerCommand`（COM SurrogateServer），
//! DLL 与 `corral.exe` 同目录（包的外部位置就是安装目录）。

use std::path::PathBuf;
use std::process::Command;

use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PWSTR, Ref, Result, implement};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOTIMPL, E_POINTER, HMODULE,
};
use windows::Win32::System::Com::{CoTaskMemAlloc, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray,
};

/// 命令 CLSID（与 AppxManifest.xml 里的 Clsid / com:Class Id 一致）
pub const CLSID_CORRAL_MENU: GUID = GUID::from_u128(0x8f1c_7b3e_4d2a_4e9b_9a61_2c5d_8e7f_0a14);

const MENU_TITLE: &str = "配置 Corral";
const MENU_TIP: &str = "打开 Corral 设置面板";
const CORRAL_EXE: &str = "corral.exe";

/// 把字符串复制到 COM 任务内存（PWSTR 返回值要求 CoTaskMemAlloc）
fn alloc_wide(s: &str) -> PWSTR {
    let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let raw = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
        if raw.is_null() {
            return PWSTR::null();
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), raw, wide.len());
        PWSTR::from_raw(raw)
    }
}

/// 本 DLL 所在目录（安装时与 corral.exe 同目录）
fn install_dir() -> Option<PathBuf> {
    unsafe {
        let addr = install_dir as *const () as *const u16;
        let mut module = HMODULE(std::ptr::null_mut());
        GetModuleHandleExW(
            0x0000_0002 | 0x0000_0004, // UNCHANGED_REFCOUNT | FROM_ADDRESS
            PWSTR(addr as *mut u16),
            &mut module,
        )
        .ok()?;
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(Some(module), &mut buf) as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        path.parent().map(|p| p.to_path_buf())
    }
}

fn launch_settings() {
    let Some(dir) = install_dir() else { return };
    let exe = dir.join(CORRAL_EXE);
    if !exe.exists() {
        return;
    }
    let _ = Command::new(&exe).arg("--settings").spawn();
}

#[implement(IExplorerCommand)]
struct CorralMenuCommand;

impl IExplorerCommand_Impl for CorralMenuCommand_Impl {
    fn GetTitle(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        Ok(alloc_wide(MENU_TITLE))
    }

    fn GetIcon(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        match install_dir() {
            Some(dir) if dir.join(CORRAL_EXE).exists() => {
                Ok(alloc_wide(&format!("{},0", dir.join(CORRAL_EXE).display())))
            }
            _ => Err(E_NOTIMPL.into()),
        }
    }

    fn GetToolTip(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        Ok(alloc_wide(MENU_TIP))
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLSID_CORRAL_MENU)
    }

    fn GetState(&self, _items: Ref<'_, IShellItemArray>, _slow: BOOL) -> Result<u32> {
        Ok(0) // ECS_ENABLED
    }

    fn Invoke(&self, _items: Ref<'_, IShellItemArray>, _pbc: Ref<'_, IBindCtx>) -> Result<()> {
        launch_settings();
        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(0) // ECF_DEFAULT
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IClassFactory)]
struct MenuClassFactory;

impl IClassFactory_Impl for MenuClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut core::ffi::c_void,
    ) -> Result<()> {
        if punkouter.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IExplorerCommand = CorralMenuCommand.into();
        unsafe {
            let hr = command.query(riid, ppvobject);
            if hr.is_ok() {
                Ok(())
            } else {
                Err(hr.into())
            }
        }
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// COM 类工厂入口：Explorer / dllhost 按 CLSID 取 IClassFactory。
///
/// # Safety
/// 三个指针参数由 COM 运行时按标准签名传入：非空时须分别指向有效的 CLSID、接口 IID
/// 与可写入接口指针的输出槽；本函数只读取它们并在成功时向 `ppv` 写出一个引用计数为 1 的对象。
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut core::ffi::c_void,
) -> HRESULT {
    unsafe {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        if *rclsid != CLSID_CORRAL_MENU {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = MenuClassFactory.into();
        factory.query(riid, ppv)
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    // 始终 S_FALSE（不卸载）：菜单命令对象 / 类工厂的 vtable 在本 DLL 里，
    // 返回 S_OK 会让 COM 在对象仍存活时把 DLL 卸掉，Explorer / 代理进程下次回调即崩溃。
    // 本 DLL 无全局状态、体积很小，留给宿主进程退出时统一卸载。
    HRESULT(1) // S_FALSE
}
