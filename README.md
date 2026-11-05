# android-overlay

在 Android 最顶层画透明、触摸穿透的 2D 图形。只负责把图形显示出来，不包含任何业务逻辑。需要 root，或者有 `ACCESS_SURFACE_FLINGER` 权限的 shell 用户。

结构：SurfaceFlinger 图层（`cpp/overlay.cpp`）+ Vulkan（`src/renderer.rs`）+ Dear ImGui（生成绘制数据）。

## 用法

```rust
use android_overlay::{ Overlay, Shape };

let mut overlay = Overlay::fullscreen(120.0)?;   // 参数是后备帧率
let (w, h) = overlay.size();                     // 绘制坐标系的尺寸

loop {
    let frame = overlay.begin_frame()?;          // 等垂直同步、拿交换链图像
    let shapes = [/* Rect / Line / Quad / Circle / Text */];
    overlay.end_frame(frame, &shapes)?;          // begin_frame 成功后必须调用
}
```

## ImGui 窗口和触摸

`Overlay::end_frame_with` 可以画 ImGui 窗口和控件，`Overlay::enable_touch` 让它们响应手指：

```rust
overlay.enable_touch()?;

let frame = overlay.begin_frame()?;
overlay.end_frame_with(frame, &shapes, |ui| {
    ui.window("Menu").build(|| {
        if ui.button("Click me") { /* ... */ }
    });
})?;
```

触摸是直接读 `/dev/input` 得到的，只监听、不拦截：图层仍然是触摸穿透的，按在 ImGui 窗口上时，下面的应用同样会收到这次触摸。只支持第一根手指，以及有 `ABS_MT_SLOT` 的触摸屏。

## 屏幕尺寸

启动时向 SurfaceFlinger 查询一次（`getDisplayState` 的 `layerStackSpaceRect`，Android 10 上是 `getDisplayInfo` 的 `viewportW`、`viewportH`），它已经反映了 `wm size` 的设置。结构体布局是写死的，读到不合理的值就报错退出。取长边作为宽。字号按屏幕高度缩放，线宽由调用方决定。

- 覆盖层固定为横屏，不支持竖屏。
- 运行中改变系统分辨率后，要重启程序才会更新。

## 兼容性

图层依赖 `libgui.so` 的私有接口，不同系统版本的函数签名不同。运行时会扫描 `libgui.so` 的导出符号，从 `createSurface` 的 mangled 参数列表确定调用方式（`src/gui_symbols.rs`）。只接受完全认识的形状，否则报错退出并列出候选符号。

| 系统 | 架构 | 验证环境 |
|---|---|---|
| Android 17（SDK 37） | arm64 | SDK 模拟器；真机只测过 ImGui 示例 |
| Android 16（SDK 36） | arm64 | SDK 模拟器 |
| Android 13（SDK 33） | arm64 | SDK 模拟器 |
| Android 10（SDK 29） | arm64 | SDK 模拟器 |

其他版本没有验证过，也可能符号名相同但行为不同。可以把设备上的 `libgui.so` 拉下来，不运行程序先看扫描结果：

```sh
GUI_SO=/path/libgui.so cargo test --lib offline -- --ignored --nocapture
```

## 构建和测试

```sh
cargo ndk -t arm64-v8a -P 29 build --release   # 在 Android 目标上构建
cargo test --lib                               # 在开发机上运行单元测试
```

`examples/test_pattern.rs` 用来检查图层是否铺满屏幕：贴着四边画红框，对角线从四个角出发，正中显示屏幕尺寸。

```sh
cargo ndk -t arm64-v8a -P 29 build --release --example test_pattern
adb push target/aarch64-linux-android/release/examples/test_pattern /data/local/tmp/
adb shell /data/local/tmp/test_pattern 10        # 显示 10 秒，shell 权限不够时用 su 0
```

竖屏下图层超出屏幕的部分会被裁掉，这是预期行为。
