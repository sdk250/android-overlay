# android-overlay

在 Android 最顶层画透明、触摸穿透的 2D 图形。只负责把图形显示出来，不包含任何业务逻辑。需要 root，或者有 `ACCESS_SURFACE_FLINGER` 权限的 shell 用户。

结构：SurfaceFlinger 图层（`cpp/overlay.cpp`）+ Vulkan（`src/renderer.rs`）+ Dear ImGui（生成绘制数据）。

## 用法

```rust
use android_overlay::{ Overlay, Shape };

let mut overlay = Overlay::fullscreen(120.0)?;   // 参数是后备帧率

loop {
    overlay.frame(|frame| {                      // 等完垂直同步才执行，结束后自动提交并显示
        let (w, h) = frame.size();               // 绘制坐标系的尺寸，跟着屏幕旋转
        let shapes = [/* Rect / Line / Quad / Circle / Text */];
        frame.draw(&shapes);
    })?;
}
```

## ImGui 窗口和触摸

`Frame::ui` 可以画 ImGui 窗口和控件，`Overlay::enable_touch` 让它们响应手指：

```rust
overlay.enable_touch()?;

overlay.frame(|frame| {
    frame.draw(&shapes);                         // 图形总是在窗口下面
    let ui = frame.ui();
    ui.window("Menu").build(|| {
        if ui.button("Click me") { /* ... */ }
    });
})?;
```

触摸是直接读 `/dev/input` 得到的，只监听、不拦截：图层仍然是触摸穿透的，按在 ImGui 窗口上时，下面的应用同样会收到这次触摸。只支持第一根手指，以及有 `ABS_MT_SLOT` 的触摸屏。

## 屏幕尺寸

向 SurfaceFlinger 查询（`getDisplayState` 的 `layerStackSpaceRect`，Android 10 上是 `getDisplayInfo` 的 `viewportW`、`viewportH`），它已经反映了 `wm size` 的设置。结构体布局是写死的，启动时读到不合理的值就报错退出。字号按屏幕短边缩放，线宽由调用方决定。

覆盖层跟着屏幕旋转，横屏和竖屏都能用：后台线程每 250 ms 查询一次，所以转屏后绘制坐标最多晚这么久更新，每帧要用 `Frame::size` 取当前尺寸。

- 图层是边长等于屏幕长边的正方形，超出屏幕的部分由系统裁掉。这样不用重建图层和交换链，代价是每帧要清空和合成的面积比屏幕大（1080x2400 的屏幕约 2.2 倍），交换链的内存也一样。
- 运行中把系统分辨率调得比启动时的长边还大，超出图层的部分画不到，要重启程序。

## 兼容性

图层依赖 `libgui.so` 的私有接口，不同系统版本的函数签名不同。运行时会扫描 `libgui.so` 的导出符号，从 `createSurface` 的 mangled 参数列表确定调用方式（`src/gui_symbols.rs`）。只接受完全认识的形状，否则报错退出并列出候选符号。

| 系统 | 架构 | 验证环境 |
|---|---|---|
| Android 17（SDK 37） | arm64 | SDK 模拟器；Pixel 7 Pro 真机 |
| Android 16（SDK 36） | arm64 | SDK 模拟器 |
| Android 13（SDK 33） | arm64 | SDK 模拟器 |
| Android 10（SDK 29） | arm64 | SDK 模拟器 |

跟随旋转（正方形图层）只在 Android 17 上验证过；Android 10、13、16 验证的是之前固定横屏的版本。

其他版本没有验证过，也可能符号名相同但行为不同。可以把设备上的 `libgui.so` 拉下来，不运行程序先看扫描结果：

```sh
GUI_SO=/path/libgui.so cargo test --lib offline -- --ignored --nocapture
```

## 构建和测试

```sh
cargo ndk -t arm64-v8a build --release         # 在 Android 目标上构建
cargo test --lib                               # 在开发机上运行单元测试
```

不需要指定 `-P`：用到的 API 29 接口（`ASurfaceTransaction`、`AChoreographer_postFrameCallback64`）都在运行时查找。运行时要求 Android 10 及以上，更低的版本会在 `Overlay::fullscreen` 返回错误。

`examples/test_pattern.rs` 用来检查图层是否铺满屏幕：贴着四边画红框，对角线从四个角出发，正中显示屏幕尺寸。

```sh
cargo ndk -t arm64-v8a build --release --example test_pattern
adb push target/aarch64-linux-android/release/examples/test_pattern /data/local/tmp/
adb shell /data/local/tmp/test_pattern 10        # 显示 10 秒，shell 权限不够时用 su 0
```
