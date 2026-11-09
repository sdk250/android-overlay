//! 触摸输入：直接读 /dev/input，把第一根手指转换成图层坐标
//!
//! 图层本身是触摸穿透的，收不到事件，所以旁路读取内核的输入设备。只是监听，不会拦截：
//! 手指按在 ImGui 窗口上时，下面的应用同样会收到这次触摸。
//!
//! 只支持 Multi-Touch Protocol B（有 ABS_MT_SLOT 的设备），现在的手机都是这种。

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::mpsc::{ self, Receiver, Sender };

use tracing::info;

use crate::display;
use crate::error::{ Error, Result };


const MODULE: &str = "Touch";

const EV_SYN: u16 = 0;
const EV_ABS: u16 = 3;
const ABS_MT_SLOT: u16 = 0x2F;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;
const INPUT_PROP_DIRECT: usize = 1;
/// 同时跟踪的手指数。超出的手指被忽略
const MAX_SLOTS: usize = 16;
/// 64 位上 struct input_event 的大小：timeval (16) + type (2) + code (2) + value (4)
const EVENT_SIZE: usize = 24;


/// 一个输入事件，坐标是图层坐标
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Touch {
    Move([f32; 2]),
    Down,
    Up,
}

/// 第一根手指的动作，坐标还是触摸设备的原始值
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Move(i32, i32),
    Down,
    Up,
}

#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    down: bool,
    x: i32,
    y: i32,
}

/// 把内核的事件流还原成“第一根手指”的动作。第一根抬起后，要等所有手指都抬起再开始下一次，
/// 否则按着第二根手指时，指针会突然跳过去
#[derive(Debug, Default)]
struct Tracker {
    slots: [Slot; MAX_SLOTS],
    current: usize,
    active: Option<usize>,
    /// 上一次报告的位置
    reported: Option<(i32, i32)>,
    /// 第一根手指抬起了，还有别的手指按着：等它们都抬起
    waiting_for_release: bool,
}

impl Tracker {
    /// 喂一个内核事件。动作只在 SYN_REPORT 时产生：一组事件要读完才是完整的状态
    fn feed(&mut self, ty: u16, code: u16, value: i32, out: &mut Vec<Action>) {
        match (ty, code) {
            (EV_ABS, ABS_MT_SLOT) => self.current = value.max(0) as usize,
            (EV_ABS, _) if self.current >= MAX_SLOTS => {}
            (EV_ABS, ABS_MT_TRACKING_ID) => self.slots[self.current].down = value >= 0,
            (EV_ABS, ABS_MT_POSITION_X) => self.slots[self.current].x = value,
            (EV_ABS, ABS_MT_POSITION_Y) => self.slots[self.current].y = value,
            (EV_SYN, 0) => self.sync(out),
            _ => {}
        }
    }

    fn sync(&mut self, out: &mut Vec<Action>) {
        match self.active {
            Some(i) if !self.slots[i].down => {
                out.push(Action::Up);
                self.active = None;
                self.reported = None;
                self.waiting_for_release = self.slots.iter().any(|s| s.down);
            }
            Some(i) => {
                let s = self.slots[i];
                if self.reported != Some((s.x, s.y)) {
                    out.push(Action::Move(s.x, s.y));
                    self.reported = Some((s.x, s.y));
                }
            }
            None => {
                let first = self.slots.iter().position(|s| s.down);
                if first.is_none() { self.waiting_for_release = false; }
                if let Some(i) = first.filter(|_| !self.waiting_for_release) {
                    let s = self.slots[i];
                    out.push(Action::Move(s.x, s.y));
                    out.push(Action::Down);
                    self.active = Some(i);
                    self.reported = Some((s.x, s.y));
                }
            }
        }
    }
}


/// 触摸设备的原始坐标范围
#[derive(Debug, Clone, Copy)]
struct Range {
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
}

/// 原始坐标 → 图层坐标
///
/// 原始坐标是屏幕自然方向（手机上是竖屏）的，先归一化到 0..=1，再按当前旋转换算。
/// 用归一化值就不需要知道面板的物理尺寸，调低分辨率时也是对的
fn to_layer(x: i32, y: i32, range: Range, state: display::State) -> [f32; 2] {
    let nx = (x - range.min_x) as f32 / (range.max_x - range.min_x).max(1) as f32;
    let ny = (y - range.min_y) as f32 / (range.max_y - range.min_y).max(1) as f32;
    let (u, v) = match state.rotation {
        1 => (ny, 1.0 - nx),
        2 => (1.0 - nx, 1.0 - ny),
        3 => (1.0 - ny, nx),
        _ => (nx, ny),
    };
    [u * state.width as f32, v * state.height as f32]
}


unsafe extern "C" {
    fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
}

/// 对应内核的 _IOC(_IOC_READ, 'E', nr, size)
const fn eviocg(nr: u64, size: u64) -> std::ffi::c_ulong {
    ((2 << 30) | (size << 16) | ((b'E' as u64) << 8) | nr) as std::ffi::c_ulong
}

fn bit(bits: &[u8], index: usize) -> bool {
    bits.get(index / 8).is_some_and(|b| b & (1 << (index % 8)) != 0)
}

/// 如果 `file` 是 Protocol B 的多点触控设备，返回它的坐标范围，以及它是否声明了 INPUT_PROP_DIRECT（触摸屏）
fn probe(file: &File) -> Option<(Range, bool)> {
    let fd = file.as_raw_fd();
    let mut props = [0u8; 8];
    let mut abs = [0u8; 8];
    // EVIOCGPROP、EVIOCGBIT(EV_ABS)：要有 Protocol B 的 slot 和坐标
    let ok = unsafe {
        ioctl(fd, eviocg(0x09, props.len() as u64), props.as_mut_ptr()) >= 0
            && ioctl(fd, eviocg(0x20 + EV_ABS as u64, abs.len() as u64), abs.as_mut_ptr()) >= 0
    };
    let wanted = [ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID];
    if !ok || !wanted.iter().all(|&c| bit(&abs, c as usize)) {
        return None;
    }
    // EVIOCGABS：struct input_absinfo { value, minimum, maximum, fuzz, flat, resolution }
    let abs_info = |code: u16| {
        let mut info = [0i32; 6];
        let r = unsafe { ioctl(fd, eviocg(0x40 + code as u64, size_of_val(&info) as u64), info.as_mut_ptr()) };
        (r >= 0).then_some((info[1], info[2]))
    };
    let (min_x, max_x) = abs_info(ABS_MT_POSITION_X)?;
    let (min_y, max_y) = abs_info(ABS_MT_POSITION_Y)?;
    Some((Range { min_x, max_x, min_y, max_y }, bit(&props, INPUT_PROP_DIRECT)))
}

/// 启动读取线程，返回接收事件的通道。线程一直运行到进程结束
///
/// 有的设备不止一个触摸屏（模拟器有十几个），分不清哪个对应主屏，所以都读，每个设备一个线程。
/// 声明了 INPUT_PROP_DIRECT 的才是触摸屏，别的可能是触摸板；但有的设备（比如模拟器）根本不声明，
/// 这时才退回读所有多点触控设备
pub(crate) fn spawn() -> Result<Receiver<Touch>> {
    let dir = std::fs::read_dir("/dev/input")
        .map_err(|e| Error(MODULE, format!("read /dev/input: {e}").into()))?;
    let devices: Vec<_> = dir.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
        .filter_map(|e| {
            let file = File::open(e.path()).ok()?;
            let (range, direct) = probe(&file)?;
            Some((e.path(), file, range, direct))
        })
        .collect();
    let any_direct = devices.iter().any(|d| d.3);

    let (tx, rx) = mpsc::channel();
    let mut count = 0;
    for (path, file, range, direct) in devices {
        if any_direct && !direct { continue; }
        info!("touch: {} {range:?}", path.display());
        let tx = tx.clone();
        std::thread::Builder::new()
            .name("touch".into())
            .spawn(move || read_device(file, range, tx))
            .map_err(|e| Error(MODULE, format!("spawn thread: {e}").into()))?;
        count += 1;
    }
    if count == 0 {
        return Err(Error(MODULE, "no readable multi-touch screen in /dev/input".into()));
    }
    Ok(rx)
}

/// 读一个触摸设备，直到读失败或者接收方不在了
fn read_device(mut file: File, range: Range, tx: Sender<Touch>) {
    let mut tracker = Tracker::default();
    let mut buf = [0u8; EVENT_SIZE * 64];
    let mut actions = Vec::new();
    // 按下时查询一次屏幕状态，这根手指抬起之前都用它
    let mut state = None;
    // 按下时没查到屏幕状态：这根手指的事件全部丢掉。只丢 Move 的话，Down 会落在上一根手指的位置，可能误触按钮
    let mut skipping = false;
    while let Ok(n) = file.read(&mut buf) {
        for e in buf[..n].chunks_exact(EVENT_SIZE) {
            let ty = u16::from_le_bytes([e[16], e[17]]);
            let code = u16::from_le_bytes([e[18], e[19]]);
            let value = i32::from_le_bytes([e[20], e[21], e[22], e[23]]);
            tracker.feed(ty, code, value, &mut actions);
        }
        for action in actions.drain(..) {
            let touch = match action {
                Action::Move(x, y) => {
                    if state.is_none() && !skipping {
                        state = display::query().ok();
                        skipping = state.is_none();
                    }
                    let Some(s) = state else { continue };
                    Touch::Move(to_layer(x, y, range, s))
                }
                Action::Down if skipping => continue,
                Action::Down => Touch::Down,
                Action::Up => {
                    state = None;
                    if std::mem::take(&mut skipping) { continue; }
                    Touch::Up
                }
            };
            if tx.send(touch).is_err() { return; }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[(u16, u16, i32)]) -> Vec<Action> {
        let mut t = Tracker::default();
        let mut out = Vec::new();
        for &(ty, code, value) in events { t.feed(ty, code, value, &mut out); }
        out
    }
    const SYN: (u16, u16, i32) = (EV_SYN, 0, 0);
    const fn abs(code: u16, value: i32) -> (u16, u16, i32) { (EV_ABS, code, value) }

    #[test]
    fn press_move_release() {
        let actions = run(&[
            abs(ABS_MT_TRACKING_ID, 7), abs(ABS_MT_POSITION_X, 10), abs(ABS_MT_POSITION_Y, 20), SYN,
            abs(ABS_MT_POSITION_X, 30), SYN,
            abs(ABS_MT_TRACKING_ID, -1), SYN,
        ]);
        assert_eq!(actions, [Action::Move(10, 20), Action::Down, Action::Move(30, 20), Action::Up]);
    }

    #[test]
    fn position_is_kept_between_touches() {
        // 坐标没变时内核不会再发，要沿用这个 slot 上一次的值
        let actions = run(&[
            abs(ABS_MT_TRACKING_ID, 1), abs(ABS_MT_POSITION_X, 5), abs(ABS_MT_POSITION_Y, 6), SYN,
            abs(ABS_MT_TRACKING_ID, -1), SYN,
            abs(ABS_MT_TRACKING_ID, 2), SYN,
        ]);
        assert_eq!(actions, [Action::Move(5, 6), Action::Down, Action::Up, Action::Move(5, 6), Action::Down]);
    }

    #[test]
    fn second_finger_is_ignored() {
        let actions = run(&[
            abs(ABS_MT_TRACKING_ID, 1), abs(ABS_MT_POSITION_X, 1), abs(ABS_MT_POSITION_Y, 1), SYN,
            abs(ABS_MT_SLOT, 1), abs(ABS_MT_TRACKING_ID, 2), abs(ABS_MT_POSITION_X, 9), abs(ABS_MT_POSITION_Y, 9), SYN,
            abs(ABS_MT_POSITION_X, 8), SYN,
            abs(ABS_MT_SLOT, 0), abs(ABS_MT_POSITION_X, 2), SYN,
        ]);
        assert_eq!(actions, [Action::Move(1, 1), Action::Down, Action::Move(2, 1)]);
    }

    #[test]
    fn remaining_finger_does_not_start_a_new_touch() {
        let actions = run(&[
            abs(ABS_MT_TRACKING_ID, 1), abs(ABS_MT_POSITION_X, 1), abs(ABS_MT_POSITION_Y, 1), SYN,
            abs(ABS_MT_SLOT, 1), abs(ABS_MT_TRACKING_ID, 2), abs(ABS_MT_POSITION_X, 9), abs(ABS_MT_POSITION_Y, 9), SYN,
            abs(ABS_MT_SLOT, 0), abs(ABS_MT_TRACKING_ID, -1), SYN,      // 第一根抬起
            abs(ABS_MT_SLOT, 1), abs(ABS_MT_POSITION_X, 8), SYN,        // 第二根还在动
            abs(ABS_MT_TRACKING_ID, -1), SYN,                           // 都抬起了
            abs(ABS_MT_TRACKING_ID, 3), SYN,                            // 新的一次
        ]);
        assert_eq!(actions, [Action::Move(1, 1), Action::Down, Action::Up, Action::Move(8, 9), Action::Down]);
    }

    #[test]
    fn two_fingers_landing_together() {
        let actions = run(&[
            abs(ABS_MT_TRACKING_ID, 1), abs(ABS_MT_POSITION_X, 1), abs(ABS_MT_POSITION_Y, 1),
            abs(ABS_MT_SLOT, 1), abs(ABS_MT_TRACKING_ID, 2), abs(ABS_MT_POSITION_X, 9), abs(ABS_MT_POSITION_Y, 9), SYN,
        ]);
        assert_eq!(actions, [Action::Move(1, 1), Action::Down]);
    }

    #[test]
    fn slots_beyond_the_limit_do_not_panic() {
        run(&[abs(ABS_MT_SLOT, 99), abs(ABS_MT_TRACKING_ID, 1), abs(ABS_MT_POSITION_X, 1), SYN]);
    }

    #[test]
    fn rotation_mapping() {
        let range = Range { min_x: 0, max_x: 1000, min_y: 0, max_y: 2000 };
        let at = |rotation, width, height| to_layer(250, 500, range, display::State { width, height, rotation });
        assert_eq!(at(0, 1080, 2400), [270.0, 600.0]);
        assert_eq!(at(1, 2400, 1080), [600.0, 810.0]);
        assert_eq!(at(2, 1080, 2400), [810.0, 1800.0]);
        assert_eq!(at(3, 2400, 1080), [1800.0, 270.0]);
    }

    #[test]
    fn range_with_nonzero_minimum() {
        let range = Range { min_x: 100, max_x: 300, min_y: 0, max_y: 100 };
        let s = display::State { width: 200, height: 100, rotation: 0 };
        assert_eq!(to_layer(200, 50, range, s), [100.0, 50.0]);
    }
}
