//! ImGui 测试程序：显示一个能拖动的浮窗，里面有按钮和拖动条
//!
//! 用法：以 root 运行 `imgui_window [秒数]`，默认显示 60 秒后退出。
//! 触摸是旁路读取的，不会拦截：按在浮窗上时，下面的应用同样会收到这次触摸。

use std::time::{ Duration, Instant };

use android_overlay::imgui::Condition;
use android_overlay::{ Overlay, Result };


fn main() -> Result<()> {
    let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(60);

    let mut overlay = Overlay::fullscreen(120.0)?;
    overlay.enable_touch()?;
    let (width, height) = overlay.size();
    println!("overlay size: {width}x{height}");

    // 窗口的初始位置和大小按短边算，横屏和竖屏都放得下
    let side = width.min(height) as f32;
    let mut clicks = 0u32;
    let mut value = 0.5f32;

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        overlay.frame(|frame| {
            let ui = frame.ui();
            ui.window("ImGui Test")
                .position([side * 0.1, side * 0.1], Condition::FirstUseEver)
                .size([side * 0.7, side * 0.4], Condition::FirstUseEver)
                .build(|| {
                    if ui.button("Click me") {
                        clicks += 1;
                        println!("clicks: {clicks}");
                    }
                    ui.same_line();
                    ui.text(format!("{clicks} clicks"));
                    if ui.slider("Value", 0.0, 1.0, &mut value) {
                        println!("value: {value:.3}");
                    }
                    let (width, height) = frame.size();
                    ui.text(format!("screen: {width}x{height}"));
                    // 还没有触摸过时，ImGui 的坐标是 -f32::MAX
                    let [x, y] = ui.io().mouse_pos;
                    if x > -1e6 {
                        ui.text(format!("touch: {x:.0}, {y:.0}"));
                    } else {
                        ui.text("touch: none");
                    }
                });
        })?;
    }
    Ok(())
}
