//! 查询屏幕尺寸
//!
//! 用 libgui 的私有接口问 SurfaceFlinger，具体的调用在 cpp/overlay.cpp。
//! 这里只决定用哪些符号，并检查读出来的值：结构体布局不像函数签名那样能从符号名里看出来，
//! 只能写死，所以一定要确认结果合理，不合理就报错。

use std::ffi::c_void;
use std::ptr::null_mut;

use crate::error::{ Error, Result };
use crate::window::{ open, symbol };


const MODULE: &str = "Display";
/// 合理的屏幕边长上限。超过它说明结构体布局和预想的不一样
const MAX_SIDE: u32 = 16384;

const PHYSICAL_IDS: &str = "_ZN7android21SurfaceComposerClient21getPhysicalDisplayIdsEv";
/// Android 11 起参数是 PhysicalDisplayId，之前是 uint64_t。两者都放在 x0
const PHYSICAL_TOKEN: [&str; 2] = [
    "_ZN7android21SurfaceComposerClient23getPhysicalDisplayTokenENS_17PhysicalDisplayIdE",
    "_ZN7android21SurfaceComposerClient23getPhysicalDisplayTokenEm",
];
const DISPLAY_STATE: &str = "_ZN7android21SurfaceComposerClient15getDisplayStateERKNS_2spINS_7IBinderEEEPNS_2ui12DisplayStateE";
/// Android 10 没有 getDisplayState，只有这个
const DISPLAY_INFO: &str = "_ZN7android21SurfaceComposerClient14getDisplayInfoERKNS_2spINS_7IBinderEEEPNS_11DisplayInfoE";


/// 和 cpp/overlay.cpp 的 DisplaySymbols 一一对应
#[repr(C)]
struct DisplaySymbols {
    physical_ids: *mut c_void,
    physical_token: *mut c_void,
    /// 下面两个正好有一个不为空
    display_state: *mut c_void,
    display_info: *mut c_void,
}

unsafe extern "C" {
    /// 定义在 cpp/overlay.cpp。成功时写入 (宽, 高) 并返回 true，失败原因打印在 stderr
    fn overlay_display_size(symbols: *const DisplaySymbols, out: *mut u32) -> bool;
}


/// 横屏下的屏幕逻辑尺寸 (宽, 高)，宽 ≥ 高
///
/// 图层的位置和大小用的是“逻辑显示坐标”：它跟着屏幕旋转。查询结果是当前方向的尺寸，
/// 这里直接取长边作为宽。这样即使启动时手机还是竖屏，之后进入横屏应用时图层也是对的。
pub(crate) fn landscape_size() -> Result<(u32, u32)> {
    let gui = open("libgui.so")?;
    let optional = |name: &str| symbol(gui, name).unwrap_or(null_mut());

    let symbols = DisplaySymbols {
        physical_ids: symbol(gui, PHYSICAL_IDS)?,
        physical_token: PHYSICAL_TOKEN.iter().map(|n| optional(n)).find(|p| !p.is_null())
            .ok_or_else(|| Error(MODULE, "libgui has no getPhysicalDisplayToken".into()))?,
        display_state: optional(DISPLAY_STATE),
        display_info: optional(DISPLAY_INFO),
    };
    if symbols.display_state.is_null() && symbols.display_info.is_null() {
        return Err(Error(MODULE, "libgui has neither getDisplayState nor getDisplayInfo".into()));
    }

    let mut size = [0u32; 2];
    if !unsafe { overlay_display_size(&symbols, size.as_mut_ptr()) } {
        return Err(Error(MODULE, "cannot query the display size, see stderr.".into()));
    }
    to_landscape(size[0], size[1])
        .ok_or_else(|| Error(MODULE, format!("implausible display size {}x{}", size[0], size[1]).into()))
}

/// 检查尺寸是否合理，并把长边作为宽
fn to_landscape(a: u32, b: u32) -> Option<(u32, u32)> {
    let valid = |side: u32| (1..=MAX_SIDE).contains(&side);
    (valid(a) && valid(b)).then_some((a.max(b), a.min(b)))
}


#[cfg(test)]
mod tests {
    use super::to_landscape;

    #[test]
    fn long_side_becomes_width() {
        assert_eq!(to_landscape(1080, 2400), Some((2400, 1080)));
        assert_eq!(to_landscape(2400, 1080), Some((2400, 1080)));
    }

    #[test]
    fn rejects_implausible_sizes() {
        assert_eq!(to_landscape(0, 2400), None);
        assert_eq!(to_landscape(1080, 0), None);
        assert_eq!(to_landscape(u32::MAX, 1080), None);   // 负数读成 u32
        assert_eq!(to_landscape(16385, 1080), None);
    }
}
