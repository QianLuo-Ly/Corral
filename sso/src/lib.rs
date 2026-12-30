//! Corral Explorer 启动引导库（Shell Service Object）。
//!
//! Explorer 启动时按 `HKLM\...\Explorer\ShellServiceObjects` 加载本 DLL，
//! 本 DLL 只做两件事，且都在后台线程里完成（绝不在 loader lock 里建窗口 / 等 IO）：
//!
//! 1. 预加载当前版本的 `corral_dock_*.dll`：绘制钩子在 Explorer 进程刚出生时就完成
//!    子类化注册，主程序随后启动即可直接发布裁剪状态，不必等远程注入。
//!
//! Explorer 的 Shell Service Object 加载器在 `CoCreateInstance` 之后会直接 `FreeLibrary`
//! 本引导 DLL（`DllCanUnloadNow=S_FALSE` 拦不住），后台 boot 线程会连同代码一起被卸掉，
//! 出现「DLL 进过 Explorer、dock 没加载、主程序也没起」的间歇性失效。因此 `DllMain` 里先
//! 给自身加一份引用（`GetModuleHandleExW` 非 PIN）：Explorer 那一次 `FreeLibrary` 只减掉它自己的计数，
//! boot 线程照常跑完；boot 末尾 `FreeLibraryAndExitThread` 释放这份引用，模块随即卸载、文件解锁，
//! 升级安装才能直接覆盖 `corral_sso.dll`（PIN 会让文件一直锁到 Explorer 退出，升级写文件必失败）。
//!
//! 拉起 `corral.exe` 由常驻的 dock 线程负责（见 `dock/src/lib.rs::launch_owner`）；
//! 仅当数据目录尚无哈希版 dock DLL（首次安装）时，本引导库直接拉起主程序完成物化。
//! 本 DLL 不绘制、不挂钩消息、不碰配置。

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_NOINTERFACE, E_POINTER, HMODULE};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::{
    FreeLibraryAndExitThread, GetModuleFileNameW, GetModuleHandleExW, LoadLibraryW,
};
use windows::Win32::System::Threading::{CreateThread, THREAD_CREATION_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result, implement, w};

/// Shell Service Object 的 CLSID（与安装器写入的注册表键一致）
pub const CLSID_CORRAL_SSO: GUID = GUID::from_u128(0x7e3c_9a5f_2b41_4d68_9f03_5a8b_6c4e_1d72);

const IID_IUNKNOWN: GUID = GUID::from_u128(0x0000_0000_0000_0000_c000_0000_0000_0046);

/// DllMain 额外引用成功后记下的模块句柄；0 表示没加成，boot 线程不能去释放别人的引用
static HELD_HMOD: AtomicIsize = AtomicIsize::new(0);

/// 自引用定位锚点：静态数据地址一定落在本 DLL 映像内（函数指针可能被链接器 ICF 合并到别处）
static HOLD_ANCHOR: u8 = 0;

/// 本 DLL 所在目录（安装时与 corral.exe 同目录）
fn install_dir() -> Option<PathBuf> {
    unsafe {
        let addr = install_dir as *const () as *const u16;
        let mut module = HMODULE(std::ptr::null_mut());
        GetModuleHandleExW(
            0x0000_0002 | 0x0000_0004, // UNCHANGED_REFCOUNT | FROM_ADDRESS
            windows::core::PWSTR(addr as *mut u16),
            &mut module,
        )
        .ok()?;
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(Some(module), &mut buf) as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        PathBuf::from(String::from_utf16_lossy(&buf[..len]))
            .parent()
            .map(|p| p.to_path_buf())
    }
}

/// 找与当前安装目录内容完全一致的哈希版绘制钩子。
/// 指纹算法与 `src/dock/dll.rs::materialize_dll()` 逐字节一致，保证共享内存 / 消息名对齐；
/// 这样既不依赖文件名排序也不依赖修改时间（重装同版本时安装目录 mtime 会刷新），
/// 更不会误加载历史版本的残留 DLL。直接加载安装目录的固定名副本会产生另一套共享名，
/// 导致 Explorer 里出现两个互不相识的钩子实例。
fn current_dock_dll(dir: &PathBuf) -> Option<PathBuf> {
    let bytes = std::fs::read(dir.join("corral_dock.dll")).ok()?;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in &bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    let dst = dir
        .join("data")
        .join("dock")
        .join(format!("corral_dock_{:012x}.dll", h & 0xffff_ffff_ffff));
    (std::fs::read(&dst).ok().as_deref() == Some(bytes.as_slice())).then_some(dst)
}

/// 与主程序 `another_instance_running()` 使用相同的窗口类判断
fn instance_running() -> bool {
    unsafe {
        FindWindowW(w!("CorralFenceWindow"), None).is_ok()
            || FindWindowW(w!("CorralTrayWindow"), None).is_ok()
    }
}

/// 首次安装尚无哈希版 dock DLL 时的兜底：先让主程序物化并注入，下一轮重启再由 SSO 预加载。
fn launch_corral(dir: &PathBuf) {
    use std::os::windows::process::CommandExt;
    let exe = dir.join("corral.exe");
    if !exe.exists() || instance_running() {
        return;
    }
    let cfg = dir.join("data").join("config.json");
    let _ = std::process::Command::new(&exe)
        .arg("--config")
        .arg(&cfg)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
}

/// 向 `<安装目录>\data\logs\sso.log` 追加一行诊断（每次登录最多一行，方便确认 Explorer 是否加载了本库）
fn trace(dir: &PathBuf, msg: &str) {
    use std::io::Write;
    let logs = dir.join("data").join("logs");
    let _ = std::fs::create_dir_all(&logs);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(logs.join("sso.log")) {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

unsafe extern "system" fn boot(_p: *mut c_void) -> u32 {
    unsafe {
        if let Some(dir) = install_dir() {
            if let Some(dll) = current_dock_dll(&dir) {
                // 预加载绘制钩子：Explorer 的桌面视图可能还没创建，dock 内部会重试挂子类化，
                // 并由常驻的 dock 线程拉起主程序；DllMain 的额外引用保证本线程不被提前卸载。
                let path: Vec<u16> = dll.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                let ok = LoadLibraryW(PCWSTR(path.as_ptr())).is_ok();
                trace(&dir, &format!("boot: preload dock {} -> {ok}", dll.display()));
                if !ok {
                    // 预加载失败时至少把主程序拉起来，让它在自己的注入流程里补上钩子
                    launch_corral(&dir);
                }
            } else {
                // 首次安装或数据目录缓存缺失/过期：先拉起主程序物化当前版本并注入
                trace(&dir, "boot: no hashed dock dll, launch corral");
                launch_corral(&dir);
            }
        }
        // 释放 DllMain 加的那份引用并退出线程：Explorer 已释放它的引用时模块就地卸载、文件解锁
        let held = HELD_HMOD.load(Ordering::Acquire);
        if held != 0 {
            FreeLibraryAndExitThread(HMODULE(held as *mut c_void), 0)
        }
        0
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    // DLL_PROCESS_ATTACH == 1
    if reason == 1 {
        unsafe {
            // 给自己加一份引用（FROM_ADDRESS 且不带 UNCHANGED_REFCOUNT/PIN）：Explorer 随后
            // FreeLibrary 只减掉它自己的计数，boot 线程不会被连带杀掉；boot 结束自行释放。
            let mut held = HMODULE::default();
            if GetModuleHandleExW(
                0x0000_0004, // FROM_ADDRESS（默认增加模块引用计数）
                PCWSTR((&HOLD_ANCHOR as *const u8) as *const u16),
                &mut held,
            )
            .is_ok()
            {
                HELD_HMOD.store(held.0 as isize, Ordering::Release);
            }
            if let Ok(h) = CreateThread(None, 0, Some(boot), None, THREAD_CREATION_FLAGS(0), None) {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
    let _ = hinst;
    BOOL(1)
}

/// 常驻的 SSO 对象：只实现 IUnknown，供 Explorer 的 CoCreateInstance 成功返回。
/// 引用计数恒定，无需分配 / 释放；本库 boot 线程结束后自行释放额外引用，模块随即卸载，
/// 不会长期占用 `corral_sso.dll` 文件（升级安装可直接覆盖）。
#[repr(C)]
struct SsoObject {
    vtable: *const SsoVtable,
}

// SAFETY: 纯静态只读 vtable，所有方法都不修改对象状态
unsafe impl Sync for SsoObject {}

#[repr(C)]
struct SsoVtable {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

unsafe extern "system" fn sso_query(
    _this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        if riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        if *riid == IID_IUNKNOWN {
            *ppv = &SSO_OBJECT as *const SsoObject as *mut c_void;
            HRESULT(0)
        } else {
            *ppv = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn sso_add_ref(_this: *mut c_void) -> u32 {
    2
}

unsafe extern "system" fn sso_release(_this: *mut c_void) -> u32 {
    2
}

static SSO_VTABLE: SsoVtable = SsoVtable {
    query_interface: sso_query,
    add_ref: sso_add_ref,
    release: sso_release,
};

static SSO_OBJECT: SsoObject = SsoObject {
    vtable: &SSO_VTABLE,
};

#[implement(IClassFactory)]
struct SsoClassFactory;

impl IClassFactory_Impl for SsoClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if punkouter.is_some() {
            return Err(windows::Win32::Foundation::CLASS_E_NOAGGREGATION.into());
        }
        unsafe {
            let hr = sso_query(
                &SSO_OBJECT as *const SsoObject as *mut c_void,
                riid,
                ppvobject,
            );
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

/// COM 类工厂入口：Explorer 按 CLSID 获取 IClassFactory。
///
/// # Safety
/// 三个指针参数由 COM 运行时按标准签名传入；非空时须分别指向有效的 CLSID、接口 IID
/// 和可写入接口指针的输出槽。
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        if *rclsid != CLSID_CORRAL_SSO {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = SsoClassFactory.into();
        factory.query(riid, ppv)
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    // 尽量阻止 COM 卸载（后台引导线程可能还在运行）；Explorer 若直接 FreeLibrary 也不影响，
    // 因为预加载的绘制钩子与拉起主程序的职责都在常驻的 dock 线程里。
    HRESULT(1) // S_FALSE
}
