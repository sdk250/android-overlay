//! 系统图层：扫描 libgui 确定调用方式，再调用 cpp/overlay.cpp，在 SurfaceFlinger 最顶层创建一个透明、触摸穿透的图层

use std::ffi::{ CString, c_char, c_int, c_void };
use std::ptr::{ NonNull, null_mut };

use tracing::{ info, warn };

use crate::error::{ Error, Result };
use crate::gui_symbols::{ self, CLIENT_CTOR, Plan, SET_LAYER, SHOW };


const MODULE: &str = "Overlay";
const RTLD_NOW: c_int = 2;


/// 和 cpp/overlay.cpp 的 OverlaySymbols 一一对应
#[repr(C)]
struct OverlaySymbols {
    parent_is_sp: u32,
    client_ctor: *mut c_void,
    create_surface: *mut c_void,
    metadata_ctor: *mut c_void,
    set_layer: *mut c_void,
    show: *mut c_void,
    /// 可以为空
    set_trusted: *mut c_void,
    get_surface: *mut c_void,
    string8_ctor: *mut c_void,
    inc_strong: *mut c_void,
    transaction_create: *mut c_void,
    transaction_apply: *mut c_void,
}

#[repr(C)]
struct DlInfo {
    fname: *const c_char,
    fbase: *mut c_void,
    sname: *const c_char,
    saddr: *mut c_void,
}

unsafe extern "C" {
    /// 定义在 cpp/overlay.cpp，由 build.rs 编译并静态链接进来。失败时返回空指针，原因打印在 stderr
    fn overlay_create(w: u32, h: u32, symbols: *const OverlaySymbols) -> *mut c_void;
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(lib: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
}


pub(crate) fn open(name: &str) -> Result<*mut c_void> {
    let c = CString::new(name).expect("library name has no NUL");
    let lib = unsafe { dlopen(c.as_ptr(), RTLD_NOW) };
    if lib.is_null() { return Err(Error(MODULE, format!("dlopen {name} failed").into())); }
    Ok(lib)
}

pub(crate) fn symbol(lib: *mut c_void, name: &str) -> Result<*mut c_void> {
    let c = CString::new(name).expect("symbol name has no NUL");
    let p = unsafe { dlsym(lib, c.as_ptr()) };
    if p.is_null() { return Err(Error(MODULE, format!("dlsym {name} failed").into())); }
    Ok(p)
}

/// 已加载的 `addr` 所在的 .so 文件路径
fn library_path(addr: *mut c_void) -> Result<String> {
    let mut info = DlInfo { fname: std::ptr::null(), fbase: null_mut(), sname: std::ptr::null(), saddr: null_mut() };
    let found = unsafe { dladdr(addr, &mut info) };
    if found == 0 || info.fname.is_null() {
        return Err(Error(MODULE, "dladdr failed".into()));
    }
    Ok(unsafe { std::ffi::CStr::from_ptr(info.fname) }.to_string_lossy().into_owned())
}

/// 扫描已加载的 libgui.so 的导出函数，确定调用方式
fn scan_libgui(gui: *mut c_void) -> Result<Plan> {
    let path = library_path(symbol(gui, CLIENT_CTOR)?)?;
    let elf = std::fs::read(&path).map_err(|e| Error(MODULE, format!("read {path}: {e}").into()))?;
    let names = gui_symbols::exported_functions(&elf)
        .ok_or_else(|| Error(MODULE, format!("cannot read the dynamic symbols of {path}").into()))?;
    info!("{path}: {} exported functions", names.len());
    gui_symbols::plan(&names)
}


/// 创建图层，返回它的 ANativeWindow*（不透明指针，交给 Vulkan 用）
///
/// `w`、`h` 是图层在逻辑显示坐标里的尺寸，之后的绘制坐标也是这个坐标系。超出屏幕的部分会被裁掉。
/// 图层一直存活到进程结束，没有对应的销毁函数。
pub(crate) fn create_window(w: u32, h: u32) -> Result<NonNull<c_void>> {
    let gui = open("libgui.so")?;
    let utils = open("libutils.so")?;
    let android = open("libandroid.so")?;

    let plan = scan_libgui(gui)?;
    info!("createSurface: {} (parent {:?})", plan.create_surface, plan.parent);
    if plan.set_trusted.is_none() {
        // Android 12 之前没有这个接口，也不需要；之后的版本如果走到这里，下面的应用可能收不到触摸
        warn!("no setTrustedOverlay(bool), the layer is not marked as a trusted overlay; \
               on Android 12+ apps below it may not receive touches");
    }

    let symbols = OverlaySymbols {
        parent_is_sp: plan.parent as u32,
        client_ctor: symbol(gui, CLIENT_CTOR)?,
        create_surface: symbol(gui, &plan.create_surface)?,
        metadata_ctor: symbol(gui, plan.metadata_ctor)?,
        set_layer: symbol(gui, SET_LAYER)?,
        show: symbol(gui, SHOW)?,
        set_trusted: match plan.set_trusted {
            Some(name) => symbol(gui, name)?,
            None => null_mut(),
        },
        get_surface: symbol(gui, plan.get_surface)?,
        string8_ctor: symbol(utils, "_ZN7android7String8C1EPKc")?,
        inc_strong: symbol(utils, "_ZNK7android7RefBase9incStrongEPKv")?,
        transaction_create: symbol(android, "ASurfaceTransaction_create")?,
        transaction_apply: symbol(android, "ASurfaceTransaction_apply")?,
    };

    let window = unsafe { overlay_create(w, h, &symbols) };
    NonNull::new(window).ok_or(Error(MODULE, "overlay_create failed, see stderr.".into()))
}
