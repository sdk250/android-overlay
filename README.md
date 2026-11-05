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

## 屏幕尺寸

启动时运行一次 `cmd window size`，优先使用 `Override size`，其次是 `Physical size`，并取长边作为宽。字号按屏幕高度缩放，线宽由调用方决定。

- 覆盖层固定为横屏，不支持竖屏。
- 运行中改变系统分辨率后，要重启程序才会更新。

## 兼容性

图层依赖 `libgui.so` 的私有接口，不同系统版本的函数签名不同。`cpp/overlay.cpp` 按符号是否存在选择调用方式。

| 系统 | 架构 | 验证环境 |
|---|---|---|
| Android 17（SDK 37） | arm64 | SDK 模拟器（真机只验证过拆分前的代码） |
| Android 10（SDK 29） | arm64 | SDK 模拟器 |

其他版本没有适配，也可能符号名相同但行为不同。换系统版本或厂商 ROM 后，最可能失效的是 `createSurface` 和 `apply` 的签名，可以用 `llvm-nm -D libgui.so` 重新核对。

## 构建和测试

```sh
cargo ndk -t arm64-v8a -P 29 build --release   # 在 Android 目标上构建
cargo test --lib                               # 在开发机上运行屏幕尺寸解析的单元测试
```

`examples/test_pattern.rs` 用来检查图层是否铺满屏幕：贴着四边画红框，对角线从四个角出发，正中显示屏幕尺寸。

```sh
cargo ndk -t arm64-v8a -P 29 build --release --example test_pattern
adb push target/aarch64-linux-android/release/examples/test_pattern /data/local/tmp/
adb shell /data/local/tmp/test_pattern 10        # 显示 10 秒，shell 权限不够时用 su 0
```

竖屏下图层超出屏幕的部分会被裁掉，这是预期行为。
