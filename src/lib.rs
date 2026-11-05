//! 在 Android 最顶层画透明、触摸穿透的 2D 图形。需要 root，或者有 ACCESS_SURFACE_FLINGER 权限的 shell 用户
//!
//! 只负责“把一组图形显示出来”，不知道这些图形的含义。典型用法：
//!
//! ```no_run
//! use android_overlay::{ Overlay, Shape };
//!
//! let mut overlay = Overlay::fullscreen(120.0)?;
//! let (w, h) = overlay.size();
//! loop {
//!     // 等垂直同步、拿交换链图像。要显示的数据在这之后再准备，才是最新的
//!     let frame = overlay.begin_frame()?;
//!     let shapes = [Shape::Line {
//!         from: [0.0, 0.0], to: [w as f32, h as f32], color: [1.0, 0.0, 0.0, 1.0], thickness: 3.0,
//!     }];
//!     overlay.end_frame(frame, &shapes)?;
//! }
//! # Ok::<(), android_overlay::Error>(())
//! ```

mod display;
mod error;
mod gui_symbols;
mod renderer;
mod vsync;
mod window;

use std::time::Duration;

use ash::vk;
use tracing::info;

pub use error::{ Error, Result };
pub use renderer::{ Frame, Shape };

use renderer::Renderer;
use vsync::Pacer;


/// 一个全屏的覆盖层：图层 + Vulkan 渲染器 + 帧节奏控制
///
/// 图层一直存活到进程结束，所以每个进程只应该创建一个。
/// 只能在创建它的线程上使用（帧节奏依赖线程相关的 ALooper）。
pub struct Overlay {
    renderer: Renderer,
    pacer: Pacer,
}

impl Overlay {
    /// 按当前屏幕的逻辑尺寸创建横屏的全屏覆盖层
    ///
    /// 尺寸只在这里查询一次：运行中改变系统分辨率，或者转成竖屏，画面不会跟着变。
    /// `fallback_fps` 是显示模式为 MAILBOX、又拿不到 AChoreographer 时的后备帧率。
    pub fn fullscreen(fallback_fps: f64) -> Result<Self> {
        let (width, height) = display::landscape_size()?;
        info!("display: {width}x{height}");
        let window = window::create_window(width, height)?;
        let renderer = Renderer::new(window, width, height)?;
        let pacer = Pacer::new(renderer.present_mode == vk::PresentModeKHR::MAILBOX, fallback_fps);
        info!("frame pacing: {}", pacer.describe());
        Ok(Self { renderer, pacer })
    }

    /// 绘制坐标系的尺寸 (宽, 高)，单位像素。原点在左上角，x 向右、y 向下
    pub fn size(&self) -> (u32, u32) {
        (self.renderer.extent.width, self.renderer.extent.height)
    }

    /// 平均每帧的时长
    pub fn frame_interval(&self) -> Duration {
        self.pacer.frame_interval()
    }

    /// 开始一帧：等到下一次垂直同步，再拿一张交换链图像
    ///
    /// 成功后必须调用一次 `end_frame` 把图像交回去，否则交换链会被耗尽
    pub fn begin_frame(&mut self) -> Result<Frame> {
        self.pacer.wait();
        self.renderer.begin_frame()
    }

    /// 结束一帧：整屏清成透明，画出所有图形并显示
    pub fn end_frame(&mut self, frame: Frame, shapes: &[Shape]) -> Result<()> {
        self.renderer.end_frame(frame, shapes)
    }

    /// 画一帧 = `begin_frame` + `end_frame`
    pub fn draw(&mut self, shapes: &[Shape]) -> Result<()> {
        let frame = self.begin_frame()?;
        self.end_frame(frame, shapes)
    }
}
