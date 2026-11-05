//! 查询屏幕尺寸
//!
//! 用系统命令 `cmd window size`（也就是 `wm size`），而不是 libgui 的私有接口：
//! 命令的输出格式多年没变，不需要处理 ABI，也不依赖具体的系统版本。

use std::process::{ Command, Stdio };

use crate::error::{ Error, Result };


const MODULE: &str = "Display";


/// 横屏下的屏幕逻辑尺寸 (宽, 高)，宽 ≥ 高
///
/// 图层的位置和大小用的是“逻辑显示坐标”：它跟着屏幕旋转。命令报告的是自然方向的尺寸（手机上是竖屏），
/// 所以直接取长边作为宽。这样即使启动时手机还是竖屏，之后进入横屏应用时图层也是对的。
pub fn landscape_size() -> Result<(u32, u32)> {
    let output = Command::new("/system/bin/cmd")
        .args(["window", "size"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error(MODULE, format!("run cmd window size: {e}").into()))?;
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error(MODULE, format!("cmd window size failed ({}): {stderr}", output.status).into()));
    }
    let (a, b) = parse_size(&text)
        .ok_or_else(|| Error(MODULE, format!("unexpected output of cmd window size: {text:?}").into()))?;
    Ok((a.max(b), a.min(b)))
}

/// 解析 `cmd window size` 的输出。在系统设置里调低过分辨率时，还会多一行 Override size，
/// 它才是实际的逻辑尺寸，优先使用
fn parse_size(text: &str) -> Option<(u32, u32)> {
    let find = |label: &str| {
        text.lines().find_map(|line| {
            let (w, h) = line.trim().strip_prefix(label)?.trim().split_once('x')?;
            let size = (w.parse().ok()?, h.parse().ok()?);
            (size.0 > 0 && size.1 > 0).then_some(size)
        })
    };
    find("Override size:").or_else(|| find("Physical size:"))
}


#[cfg(test)]
mod tests {
    use super::parse_size;

    #[test]
    fn physical_only() {
        assert_eq!(parse_size("Physical size: 1440x3120\n"), Some((1440, 3120)));
    }

    #[test]
    fn override_wins() {
        assert_eq!(parse_size("Physical size: 1440x3120\nOverride size: 1080x2340\n"), Some((1080, 2340)));
    }

    #[test]
    fn bad_override_falls_back_to_physical() {
        assert_eq!(parse_size("Physical size: 1440x3120\nOverride size: oops\n"), Some((1440, 3120)));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse_size(""), None);
        assert_eq!(parse_size("Physical size: unknown\n"), None);
        assert_eq!(parse_size("Physical size: 0x0\n"), None);
    }
}
