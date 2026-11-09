//! 测试图案：贴着屏幕四边画框，加上对角线、各种图形和屏幕尺寸，用来检查图层是否铺满屏幕
//!
//! 用法：以 root 运行 `test_pattern [秒数]`，默认显示 10 秒后退出

use std::time::{ Duration, Instant };

use android_overlay::{ Overlay, Result, Shape };


fn main() -> Result<()> {
    let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10);

    let mut overlay = Overlay::fullscreen(120.0)?;
    let mut last_size = (0, 0);

    let red = [1.0, 0.0, 0.0, 1.0];
    let green = [0.0, 1.0, 0.0, 1.0];
    let yellow = [1.0, 1.0, 0.0, 1.0];
    let shapes = |width: u32, height: u32| {
        let (w, h) = (width as f32, height as f32);
        [
            // 线宽 8，内缩 4：线的外沿正好贴着屏幕边缘
            Shape::Rect { rect: [4.0, 4.0, w - 4.0, h - 4.0], color: red, thickness: 8.0, fill: None },
            Shape::Line { from: [0.0, 0.0], to: [w, h], color: green, thickness: 3.0 },
            Shape::Line { from: [w, 0.0], to: [0.0, h], color: green, thickness: 3.0 },
            Shape::Circle { center: [w / 2.0, h / 2.0], radius: w.min(h) / 4.0, color: yellow, thickness: 4.0 },
            Shape::Quad {
                points: [[w / 8.0, h / 8.0], [w / 4.0, h / 8.0], [w / 4.0, h / 4.0], [w / 8.0, h / 4.0]],
                color: [0.0, 0.5, 1.0, 0.5],
            },
            Shape::Text { anchor: [w / 2.0, h / 2.0], text: format!("{width}x{height}"), color: yellow },
        ]
    };

    let start = Instant::now();
    let mut frames = 0u32;
    while start.elapsed() < Duration::from_secs(seconds) {
        overlay.frame(|frame| {
            let (width, height) = frame.size();
            if (width, height) != last_size {
                println!("overlay size: {width}x{height}");
                last_size = (width, height);
            }
            frame.draw(&shapes(width, height));
        })?;
        frames += 1;
    }
    println!("{frames} frames, {:.1} fps", frames as f32 / start.elapsed().as_secs_f32());
    Ok(())
}
