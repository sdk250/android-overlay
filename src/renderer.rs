//! Vulkan 渲染器：把一组图形（框、线、文字）画到覆盖图层上
//!
//! Vulkan 部分（实例、交换链、RenderPass、同步）自己管理；真正的绘制交给 Dear ImGui：
//! 每帧把 `Shape` 列表写进 ImGui 的背景绘制列表，再由 imgui-rs-vulkan-renderer
//! 用它自带的图形管线（shader + 顶点缓冲 + 字体纹理）录进我们的命令缓冲。
//! 调用方也可以在回调里用 ImGui 画窗口和控件（`Frame::ui`），触摸输入由 lib.rs 喂给 ImGui。
//!
//! 坐标系是图层的坐标系：逻辑显示坐标（横屏时就是游戏画面的坐标），原点在左上角，x 向右、y 向下，单位像素。
//!
//! 有必要说明一下，这部分代码是由 Anthropic 公司的 AI 模型 Claude5.5编写的，我并不具备 Rust 图形开发的经验
//! 更别提这是完全基于底层 Vulkan API 进行渲染，其中有非常多的图形接口的学习成本都是非常高的

use std::ffi::c_void;
use std::ptr::NonNull;

use ash::vk;
use tracing::info;

use crate::error::{ Error, Result };


const MODULE: &str = "Renderer";

/// 交换链图像格式。用 UNORM 而不是 SRGB：写进去的值就是存下的值，不做 gamma 变换
const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;


/// 字号占屏幕高度的比例：1440 像素高的屏幕上是 36 像素。ImGui 默认的 13 像素在高分屏上太小
const FONT_SIZE_RATIO: f32 = 36.0 / 1440.0;
/// 优先使用系统字体，找不到时退回 ImGui 内置的 ProggyClean（只有 ASCII）
const FONT_PATH: &str = "/system/fonts/Roboto-Regular.ttf";


/// 一个要画的图形。坐标都是图层坐标系的像素；颜色都是非预乘的 RGBA，各分量 0.0..=1.0
#[derive(Debug, Clone)]
pub enum Shape {
    /// 矩形边框。rect = 左、上、右、下；fill 为框内的填充色，None 表示不填充
    Rect { rect: [f32; 4], color: [f32; 4], thickness: f32, fill: Option<[f32; 4]> },
    /// 线段
    Line { from: [f32; 2], to: [f32; 2], color: [f32; 4], thickness: f32 },
    /// 实心的凸四边形，用来给 3D 方框的面上色
    Quad { points: [[f32; 2]; 4], color: [f32; 4] },
    /// 空心圆
    Circle { center: [f32; 2], radius: f32, color: [f32; 4], thickness: f32 },
    /// 文字，`anchor` 是文字底边的中点（方便放在框的正上方）。带一圈黑色描边，任何背景上都看得清
    Text { anchor: [f32; 2], text: String, color: [f32; 4] },
}


/// 正在画的一帧，由 `Overlay::frame` 传给回调
pub struct Frame<'a> {
    ui: &'a imgui::Ui,
}

impl<'a> Frame<'a> {
    /// 画一组图形。可以调用多次，后画的盖在先画的上面；所有图形都在 ImGui 窗口下面
    ///
    /// 图形画在 ImGui 的背景绘制列表里。调用方自己通过 `ui().get_background_draw_list()` 拿着它不放时，
    /// 调用这里会 panic（imgui-rs 同一时间只允许存在一个）
    pub fn draw(&self, shapes: &[Shape]) {
        let list = self.ui.get_background_draw_list();
        for shape in shapes {
            record_shape(self.ui, &list, shape);
        }
    }

    /// 这一帧绘制坐标系的尺寸 (宽, 高)，跟着屏幕旋转。每帧都可能和上一帧不同
    pub fn size(&self) -> (u32, u32) {
        let [width, height] = self.ui.io().display_size;
        (width as u32, height as u32)
    }

    /// 用来画 ImGui 窗口和控件
    pub fn ui(&self) -> &'a imgui::Ui {
        self.ui
    }
}


/// 把 vk::Result 转成 Error 错误类型，`what` 写明是哪一步失败
fn vk_err(what: &'static str) -> impl Fn(vk::Result) -> Error {
    move |r| Error(MODULE, format!("{what}: {r:?}").into())
}


/// 持有所有 Vulkan 对象。创建一次，每帧调用 `acquire` + `render`
///
/// 字段顺序就是创建顺序，`Drop` 里按相反顺序销毁。
pub(crate) struct Renderer {
    _entry: ash::Entry,   // 持有 libvulkan.so，必须比所有 Vulkan 对象活得久
    instance: ash::Instance,
    surface_fn: ash::khr::surface::Instance,
    surface: vk::SurfaceKHR,
    device: ash::Device,
    queue: vk::Queue,
    swapchain_fn: ash::khr::swapchain::Device,
    swapchain: vk::SwapchainKHR,
    views: Vec<vk::ImageView>,
    render_pass: vk::RenderPass,
    framebuffers: Vec<vk::Framebuffer>,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    /// acquire 拿到图像时由驱动触发
    image_ready: vk::Semaphore,
    /// 某张图像画完、可以显示时触发。每张图像一个，避免上一次 present 还没用完就被复用
    render_done: Vec<vk::Semaphore>,
    /// GPU 执行完本帧命令时触发，CPU 等它之后才能重录命令缓冲
    in_flight: vk::Fence,
    /// ImGui 上下文：保存字体图集，每帧生成绘制数据
    imgui: imgui::Context,
    /// ImGui 的 Vulkan 后端。必须在 device 之前销毁，所以用 Option，在 Drop 里手动 take
    gui: Option<imgui_rs_vulkan_renderer::Renderer>,
    /// 上一帧的时间，算 ImGui 要求的 delta_time
    last_frame: std::time::Instant,
    /// 交换链图像尺寸，等于图层尺寸。图层是正方形的，屏幕只占它左上角的一部分（ImGui 的 display_size）
    extent: vk::Extent2D,
    /// 实际使用的显示模式。MAILBOX 时 acquire 不会等垂直同步，调用方要自己控制帧率
    pub present_mode: vk::PresentModeKHR,
}

impl Renderer {
    /// 在 `window`（window::create_window 的返回值）上初始化 Vulkan，`side` 是正方形图层的边长，
    /// `size` 是屏幕当前的尺寸 (宽, 高)
    ///
    /// 中途失败时已创建的对象不会被释放；这只发生在启动阶段，进程随后就退出了。
    pub fn new(window: NonNull<c_void>, side: u32, size: (u32, u32)) -> Result<Self> {
        unsafe { Self::init(window, side, size) }
    }

    unsafe fn init(window: NonNull<c_void>, side: u32, size: (u32, u32)) -> Result<Self> { unsafe {
        // ---- Instance：加载驱动，启用“从 ANativeWindow 创建 surface”所需的两个扩展 ----
        let entry = ash::Entry::load()
            .map_err(|e| Error(MODULE, format!("load libvulkan.so: {e}").into()))?;
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
        let instance_exts = [
            ash::khr::surface::NAME.as_ptr(),
            ash::khr::android_surface::NAME.as_ptr(),
        ];
        let instance = entry.create_instance(
            &vk::InstanceCreateInfo::default()
                .application_info(&app)
                .enabled_extension_names(&instance_exts),
            None,
        ).map_err(vk_err("create_instance"))?;

        // ---- Surface：Vulkan 对图层的抽象 ----
        let android_surface = ash::khr::android_surface::Instance::new(&entry, &instance);
        let surface = android_surface.create_android_surface(
            &vk::AndroidSurfaceCreateInfoKHR::default().window(window.as_ptr().cast()),
            None,
        ).map_err(vk_err("create_android_surface"))?;
        let surface_fn = ash::khr::surface::Instance::new(&entry, &instance);

        // ---- 物理设备 + 队列族：找一个能画图、又能 present 到这个 surface 的队列族 ----
        let mut chosen = None;
        for pd in instance.enumerate_physical_devices().map_err(vk_err("enumerate_physical_devices"))? {
            let families = instance.get_physical_device_queue_family_properties(pd);
            for (i, f) in families.iter().enumerate() {
                let present = surface_fn
                    .get_physical_device_surface_support(pd, i as u32, surface)
                    .unwrap_or(false);
                if present && f.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                    chosen = Some((pd, i as u32));
                    break;
                }
            }
            if chosen.is_some() { break; }
        }
        let (pd, qf) = chosen.ok_or(Error(MODULE, "no graphics+present queue family".into()))?;

        // ---- 逻辑设备和队列。交换链是设备级扩展 ----
        let prio = [1.0f32];
        let queue_ci = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(qf)
            .queue_priorities(&prio)];
        let device_exts = [ash::khr::swapchain::NAME.as_ptr()];
        let device = instance.create_device(
            pd,
            &vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue_ci)
                .enabled_extension_names(&device_exts),
            None,
        ).map_err(vk_err("create_device"))?;
        let queue = device.get_device_queue(qf, 0);

        // ---- 交换链 ----
        let caps = surface_fn
            .get_physical_device_surface_capabilities(pd, surface)
            .map_err(vk_err("get_physical_device_surface_capabilities"))?;
        // 交换链图像尺寸用图层尺寸，而不是 current_extent：在 Android 上，当系统给出 90°/270° 的
        // 变换提示（current_transform）时，current_extent 可能是宽高互换后的值
        let extent = vk::Extent2D {
            width: side.clamp(caps.min_image_extent.width, caps.max_image_extent.width),
            height: side.clamp(caps.min_image_extent.height, caps.max_image_extent.height),
        };
        info!(
            "surface: current_extent={}x{}, current_transform={:?}, using {}x{} + IDENTITY",
            caps.current_extent.width, caps.current_extent.height, caps.current_transform,
            extent.width, extent.height
        );
        // 背景要透明：优先 INHERIT（Android 上由 SurfaceFlinger 按预乘 alpha 混合），其次 PRE_MULTIPLIED
        let composite_alpha = [
            vk::CompositeAlphaFlagsKHR::INHERIT,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED
        ]
            .into_iter()
            .find(|&a| caps.supported_composite_alpha.contains(a))
            .ok_or(Error(MODULE, "surface does not support transparent composite alpha".into()))?;

        // 显示模式：优先 MAILBOX——总是显示最新画好的一帧，旧帧直接丢弃，不排队。
        // FIFO 下所有图像要排队依次显示，这台机器的交换链至少 5 张图像，最坏要等 4 帧才轮到最新的画面，
        // 转动视角时框就会明显拖在后面。没有 MAILBOX 时退回 FIFO（所有驱动都必须支持）
        let present_mode = surface_fn
            .get_physical_device_surface_present_modes(pd, surface)
            .map_err(vk_err("get_physical_device_surface_present_modes"))?
            .into_iter()
            .find(|&m| m == vk::PresentModeKHR::MAILBOX)
            .unwrap_or(vk::PresentModeKHR::FIFO);
        info!("present mode: {:?}", present_mode);

        let swapchain_fn = ash::khr::swapchain::Device::new(&instance, &device);
        let swapchain = swapchain_fn.create_swapchain(
            &vk::SwapchainCreateInfoKHR::default()
                .surface(surface)
                .min_image_count(caps.min_image_count)
                .image_format(FORMAT)
                .image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT) // 在 RenderPass 里当颜色附件
                .image_sharing_mode(vk::SharingMode::EXCLUSIVE)     // 只有一个队列族在用
                // IDENTITY：我们按图层坐标画，旋转（如果需要）交给合成器做。
                // 如果改用 current_transform，就得自己把画面预先旋转好
                .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                .composite_alpha(composite_alpha)
                .present_mode(present_mode)
                .clipped(true),
            None,
        ).map_err(vk_err("create_swapchain"))?;
        let images = swapchain_fn.get_swapchain_images(swapchain).map_err(vk_err("get_swapchain_images"))?;

        // ---- 每张交换链图像一个 ImageView ----
        let mut views = Vec::with_capacity(images.len());
        for &image in &images {
            let view = device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(FORMAT)
                    .subresource_range(vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1)),
                None,
            ).map_err(vk_err("create_image_view"))?;
            views.push(view);
        }

        // ---- RenderPass：开始时清成透明，结束时转成可显示的布局 ----
        let attachment = [vk::AttachmentDescription::default()
            .format(FORMAT)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::UNDEFINED)        // 每帧都整屏清掉，不关心旧内容
            .final_layout(vk::ImageLayout::PRESENT_SRC_KHR)];
        let color_ref = [vk::AttachmentReference::default()
            .attachment(0)
            .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
        let subpass = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_ref)];
        // acquire 的信号量在 COLOR_ATTACHMENT_OUTPUT 阶段等待；这个依赖保证布局转换也排在它之后
        let dependency = [vk::SubpassDependency::default()
            .src_subpass(vk::SUBPASS_EXTERNAL)
            .dst_subpass(0)
            .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)];
        let render_pass = device.create_render_pass(
            &vk::RenderPassCreateInfo::default()
                .attachments(&attachment)
                .subpasses(&subpass)
                .dependencies(&dependency),
            None,
        ).map_err(vk_err("create_render_pass"))?;

        // ---- 每个 ImageView 一个 Framebuffer ----
        let mut framebuffers = Vec::with_capacity(views.len());
        for &view in &views {
            let attachments = [view];
            let fb = device.create_framebuffer(
                &vk::FramebufferCreateInfo::default()
                    .render_pass(render_pass)
                    .attachments(&attachments)
                    .width(extent.width)
                    .height(extent.height)
                    .layers(1),
                None,
            ).map_err(vk_err("create_framebuffer"))?;
            framebuffers.push(fb);
        }

        // ---- 命令缓冲：只用一个，每帧重录 ----
        let pool = device.create_command_pool(
            &vk::CommandPoolCreateInfo::default()
                .queue_family_index(qf)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
            None,
        ).map_err(vk_err("create_command_pool"))?;
        let cmd = device.allocate_command_buffers(
            &vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1),
        ).map_err(vk_err("allocate_command_buffers"))?[0];

        // ---- 同步对象 ----
        let sem_ci = vk::SemaphoreCreateInfo::default();
        let image_ready = device.create_semaphore(&sem_ci, None).map_err(vk_err("create_semaphore"))?;
        let mut render_done = Vec::with_capacity(images.len());
        for _ in &images {
            render_done.push(device.create_semaphore(&sem_ci, None).map_err(vk_err("create_semaphore"))?);
        }
        // 初始即为已触发，第一帧的 wait 才不会永远等下去
        let in_flight = device.create_fence(
            &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
            None,
        ).map_err(vk_err("create_fence"))?;

        // ---- ImGui：上下文 + 字体，然后创建 Vulkan 后端（它会在这里把字体图集上传成纹理） ----
        let mut imgui = imgui::Context::create();
        imgui.set_ini_filename(None);   // 不要在当前目录写 imgui.ini
        imgui.io_mut().display_size = [size.0.min(extent.width) as f32, size.1.min(extent.height) as f32];
        imgui.io_mut().display_framebuffer_scale = [1.0, 1.0];
        // 按屏幕的短边算，不能用图层的边长：那是长边。旋转后短边不变，字号也不用变
        let font_size = (size.0.min(size.1) as f32 * FONT_SIZE_RATIO).round();
        match std::fs::read(FONT_PATH) {
            Ok(data) => {
                // 字体图集要在构建纹理时读这块内存，干脆让它活到进程结束
                let data: &'static [u8] = Box::leak(data.into_boxed_slice());
                imgui.fonts().add_font(&[imgui::FontSource::TtfData { data, size_pixels: font_size, config: None }]);
            }
            Err(e) => {
                tracing::warn!("cannot read {FONT_PATH} ({e}), using the built-in font");
                imgui.fonts().add_font(&[imgui::FontSource::DefaultFontData {
                    config: Some(imgui::FontConfig { size_pixels: font_size, ..Default::default() }),
                }]);
            }
        }
        // 一个绘制列表超过 65536 个顶点时，16 位索引不够用，ImGui 会直接 assert 让进程 abort（release 里也是）。
        // 声明后端支持 vtx_offset，ImGui 就会把长列表拆成多段；imgui-rs-vulkan-renderer 的 cmd_draw 用了 vtx_offset。
        // 文字是大头：每个字符带描边要画 5 遍，约 20 个顶点
        imgui.io_mut().backend_flags.insert(imgui::BackendFlags::RENDERER_HAS_VTX_OFFSET);
        // ImGui 窗口的边距、控件尺寸默认是按 13 像素的字号设计的，要跟着字号放大，手指才点得到
        imgui.style_mut().scale_all_sizes(font_size / 13.0);
        // in_flight_frames = 1：我们只有一个命令缓冲和一个 fence，每帧开始前都等上一帧做完，
        // 所以顶点缓冲也只需要一份
        let gui = imgui_rs_vulkan_renderer::Renderer::with_default_allocator(
            &instance, pd, device.clone(), queue, pool, render_pass, &mut imgui,
            Some(imgui_rs_vulkan_renderer::Options { in_flight_frames: 1, ..Default::default() }),
        ).map_err(|e| Error(MODULE, format!("create imgui renderer: {e}").into()))?;

        Ok(Self {
            _entry: entry, instance, surface_fn, surface, device, queue, swapchain_fn, swapchain,
            views, render_pass, framebuffers, pool, cmd, image_ready, render_done, in_flight,
            imgui, gui: Some(gui), last_frame: std::time::Instant::now(), extent, present_mode,
        })
    }}

    /// 等上一帧的 GPU 工作结束，再向交换链要一张空闲图像，返回它的序号
    ///
    /// FIFO 模式下这里可能阻塞到下一次垂直同步。成功后必须调用 `render` 把图像交回去，
    /// 否则交换链会被耗尽
    pub(crate) fn acquire(&mut self) -> Result<u32> { unsafe {
        let d = &self.device;

        // ① 等上一帧的 GPU 工作结束，命令缓冲才能重录
        d.wait_for_fences(&[self.in_flight], true, u64::MAX).map_err(vk_err("wait_for_fences"))?;

        // ② 向交换链要一张空闲图像。fence 要等到马上提交时才重置（见 render），
        //    否则中间任何一步失败，fence 都不会再被触发，下一帧会永远卡在 wait_for_fences
        let (idx, _suboptimal) = self.swapchain_fn
            .acquire_next_image(self.swapchain, u64::MAX, self.image_ready, vk::Fence::null())
            .map_err(vk_err("acquire_next_image"))?;
        Ok(idx)
    }}

    /// 绘制坐标系的尺寸 (宽, 高)
    pub(crate) fn size(&self) -> (u32, u32) {
        let [width, height] = self.imgui.io().display_size;
        (width as u32, height as u32)
    }

    /// 屏幕尺寸变了：ImGui 的视口跟着 display_size，只画图层左上角的这一块。
    /// 分辨率调得比启动时还大时，超出图层的部分画不到
    pub(crate) fn resize(&mut self, (width, height): (u32, u32)) {
        self.imgui.io_mut().display_size = [width.min(self.extent.width) as f32, height.min(self.extent.height) as f32];
    }

    /// ImGui 的输入状态，用来喂触摸事件
    pub(crate) fn io_mut(&mut self) -> &mut imgui::Io {
        self.imgui.io_mut()
    }

    /// 整屏清成透明，画出 `build` 里的内容，提交并显示。返回 `build` 的返回值
    ///
    /// ImGui 后端录制失败（比如引用了不存在的纹理）时，这一帧照样提交、显示，最后再返回错误：
    /// 图像、image_ready 和 fence 都要回到正常状态，调用方忽略这个错误继续画下一帧也不会卡死。
    /// Vulkan 自身的调用失败一般意味着设备丢失，直接返回
    pub(crate) fn render<T>(&mut self, idx: u32, build: impl FnOnce(&Frame) -> T) -> Result<T> { unsafe {
        // ImGui 生成本帧的顶点数据（纯 CPU 工作）
        let now = std::time::Instant::now();
        self.imgui.io_mut().delta_time = (now - self.last_frame).as_secs_f32().max(1e-4);
        self.last_frame = now;
        let output = build(&Frame { ui: self.imgui.new_frame() });
        let draw_data = self.imgui.render();

        let d = &self.device;

        // ③ 录制命令
        d.reset_command_buffer(self.cmd, vk::CommandBufferResetFlags::empty())
            .map_err(vk_err("reset_command_buffer"))?;
        d.begin_command_buffer(self.cmd, &vk::CommandBufferBeginInfo::default())
            .map_err(vk_err("begin_command_buffer"))?;

        let transparent = [vk::ClearValue { color: vk::ClearColorValue { float32: [0.0; 4] } }];
        d.cmd_begin_render_pass(
            self.cmd,
            &vk::RenderPassBeginInfo::default()
                .render_pass(self.render_pass)
                .framebuffer(self.framebuffers[idx as usize])
                .render_area(vk::Rect2D { offset: vk::Offset2D::default(), extent: self.extent })
                .clear_values(&transparent),
            vk::SubpassContents::INLINE,
        );
        let drawn = match self.gui.as_mut() {
            Some(gui) => gui.cmd_draw(self.cmd, draw_data)
                .map_err(|e| Error(MODULE, format!("imgui cmd_draw: {e}").into())),
            None => Ok(()),
        };
        d.cmd_end_render_pass(self.cmd);
        d.end_command_buffer(self.cmd).map_err(vk_err("end_command_buffer"))?;

        // ④ 提交：等 image_ready 后才写颜色；完成后触发 render_done[idx] 和 in_flight
        let wait = [self.image_ready];
        let stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
        let signal = [self.render_done[idx as usize]];
        let cmds = [self.cmd];
        let submit = [vk::SubmitInfo::default()
            .wait_semaphores(&wait)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&cmds)
            .signal_semaphores(&signal)];
        d.reset_fences(&[self.in_flight]).map_err(vk_err("reset_fences"))?;
        d.queue_submit(self.queue, &submit, self.in_flight).map_err(vk_err("queue_submit"))?;

        // ⑤ 显示：等 render_done[idx] 后把图像交给 SurfaceFlinger
        let swapchains = [self.swapchain];
        let indices = [idx];
        self.swapchain_fn.queue_present(
            self.queue,
            &vk::PresentInfoKHR::default()
                .wait_semaphores(&signal)
                .swapchains(&swapchains)
                .image_indices(&indices),
        ).map_err(vk_err("queue_present"))?;
        drawn.map(|()| output)
    }}
}

/// 把一个图形写进 ImGui 的绘制列表
///
/// ImGui 的混合方式是 src×α + dst×(1−α)、alpha 通道 α + dst×(1−α)。从全透明的背景开始画，
/// 结果正好就是预乘 alpha 的像素，和图层的合成方式（INHERIT = 预乘）一致；半透明图形重叠时也能正确叠加
fn record_shape(ui: &imgui::Ui, list: &imgui::DrawListMut, shape: &Shape) {
    match shape {
        Shape::Rect { rect: [l, t, r, b], color, thickness, fill } => {
            if let Some(fill) = fill {
                list.add_rect([*l, *t], [*r, *b], *fill).filled(true).build();
            }
            list.add_rect([*l, *t], [*r, *b], *color).thickness(*thickness).build();
        }
        Shape::Line { from, to, color, thickness } => {
            list.add_line(*from, *to, *color).thickness(*thickness).build();
        }
        Shape::Quad { points, color } => {
            // ImGui 的抗锯齿填充要求顶点按顺时针排列；屏幕 y 向下，顺时针时这个和为正
            let area: f32 = (0..4).map(|i| {
                let (a, b) = (points[i], points[(i + 1) % 4]);
                a[0] * b[1] - b[0] * a[1]
            }).sum();
            let mut points = points.to_vec();
            if area < 0.0 { points.reverse(); }
            list.add_polyline(points, *color).filled(true).build();
        }
        Shape::Circle { center, radius, color, thickness } => {
            list.add_circle(*center, *radius, *color).thickness(*thickness).build();
        }
        Shape::Text { anchor, text, color } => {
            let [tw, th] = ui.calc_text_size(text);
            let (x, y) = (anchor[0] - tw / 2.0, anchor[1] - th);
            // 描边：先在周围 4 个方向各画一遍黑色，再画正文
            let shadow = [0.0, 0.0, 0.0, color[3]];
            for (dx, dy) in [(-2.0, 0.0), (2.0, 0.0), (0.0, -2.0), (0.0, 2.0)] {
                list.add_text([x + dx, y + dy], shadow, text);
            }
            list.add_text([x, y], *color, text);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            // 先等 GPU 把手上的活干完，否则销毁正在使用的对象是未定义行为
            let _ = self.device.device_wait_idle();
            // ImGui 后端持有 device 的克隆，要在 device 销毁之前释放它的缓冲、纹理和管线
            drop(self.gui.take());
            let d = &self.device;
            d.destroy_fence(self.in_flight, None);
            for &s in &self.render_done { d.destroy_semaphore(s, None); }
            d.destroy_semaphore(self.image_ready, None);
            d.destroy_command_pool(self.pool, None);   // 连同从它分配的命令缓冲一起释放
            for &fb in &self.framebuffers { d.destroy_framebuffer(fb, None); }
            d.destroy_render_pass(self.render_pass, None);
            for &v in &self.views { d.destroy_image_view(v, None); }
            self.swapchain_fn.destroy_swapchain(self.swapchain, None);   // 交换链图像归它所有，不用单独销毁
            d.destroy_device(None);
            self.surface_fn.destroy_surface(self.surface, None);
            self.instance.destroy_instance(None);
        }
    }
}
