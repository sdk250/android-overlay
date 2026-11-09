//! 查询屏幕尺寸
//!
//! 用 libgui 的私有接口问 SurfaceFlinger，具体的调用在 cpp/overlay.cpp。
//! 这里只决定用哪些符号，并检查读出来的值：结构体布局不像函数签名那样能从符号名里看出来，
//! 只能写死，所以一定要确认结果合理，不合理就报错。

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::mpsc::{ self, Receiver };
use std::time::Duration;

use crate::error::{ Error, Result };
use crate::window::{ open, symbol };


const MODULE: &str = "Display";
/// 合理的屏幕边长上限。超过它说明结构体布局和预想的不一样
const MAX_SIDE: u32 = 16384;
/// 多久查询一次屏幕尺寸。屏幕旋转后，绘制坐标最多晚这么久才更新
const WATCH_INTERVAL: Duration = Duration::from_millis(250);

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
#[derive(Clone, Copy)]
struct DisplaySymbols {
    physical_ids: *mut c_void,
    physical_token: *mut c_void,
    /// 下面两个正好有一个不为空
    display_state: *mut c_void,
    display_info: *mut c_void,
}

// 只是几个函数地址，libgui 一直加载着，任何线程都能用
unsafe impl Send for DisplaySymbols {}
unsafe impl Sync for DisplaySymbols {}

unsafe extern "C" {
    /// 定义在 cpp/overlay.cpp。成功时写入 [宽, 高, 旋转] 并返回 true，失败原因打印在 stderr
    fn overlay_display_size(symbols: *const DisplaySymbols, out: *mut u32) -> bool;
}


/// 屏幕当前的状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct State {
    /// 当前方向的逻辑尺寸
    pub width: u32,
    pub height: u32,
    /// 相对自然方向的旋转，0~3，每级 90°
    pub rotation: u32,
}


/// 启动监视线程，屏幕尺寸和 `size` 不同时把新尺寸发出来。线程一直运行到进程结束
///
/// 查询要走 binder，放在单独的线程里，不占用绘制线程的时间。查询失败时当作没有变化。
pub(crate) fn watch(mut size: (u32, u32)) -> Result<Receiver<(u32, u32)>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("display".into())
        .spawn(move || loop {
            std::thread::sleep(WATCH_INTERVAL);
            let Ok(state) = query() else { continue };
            let current = (state.width, state.height);
            if current != size {
                size = current;
                if tx.send(current).is_err() { break; }
            }
        })
        .map_err(|e| Error(MODULE, format!("spawn thread: {e}").into()))?;
    Ok(rx)
}

/// 向 SurfaceFlinger 查询屏幕当前的状态
///
/// 监视线程每 250 ms、触摸线程每次按下都会调用，所以符号只解析一次
pub(crate) fn query() -> Result<State> {
    static SYMBOLS: OnceLock<Result<DisplaySymbols>> = OnceLock::new();
    let symbols = SYMBOLS.get_or_init(resolve).clone()?;

    let mut out = [0u32; 3];
    if !unsafe { overlay_display_size(&symbols, out.as_mut_ptr()) } {
        return Err(Error(MODULE, "cannot query the display state, see stderr.".into()));
    }
    validate(out).ok_or_else(|| Error(MODULE, format!("implausible display state {out:?}").into()))
}

/// 查找查询屏幕要用的符号
fn resolve() -> Result<DisplaySymbols> {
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
    Ok(symbols)
}

/// 检查读出来的值是否合理
fn validate([width, height, rotation]: [u32; 3]) -> Option<State> {
    let side = |v: u32| (1..=MAX_SIDE).contains(&v);
    (side(width) && side(height) && rotation <= 3).then_some(State { width, height, rotation })
}


#[cfg(test)]
mod tests {
    use super::{ State, validate };

    #[test]
    fn accepts_plausible_states() {
        assert_eq!(validate([2400, 1080, 1]), Some(State { width: 2400, height: 1080, rotation: 1 }));
    }

    #[test]
    fn rejects_implausible_states() {
        assert_eq!(validate([0, 2400, 0]), None);
        assert_eq!(validate([1080, 0, 0]), None);
        assert_eq!(validate([u32::MAX, 1080, 0]), None);   // 负数读成 u32
        assert_eq!(validate([16385, 1080, 0]), None);
        assert_eq!(validate([1080, 2400, 4]), None);
    }
}
