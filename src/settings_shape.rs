//! 设置窗几何：超椭圆（squircle）圆角矩形。
//!
//! 设置窗的容器/卡片不再是 `DrawRoundedRectangle` 的标准圆弧，而是指数
//! **n = 4.6** 的超椭圆圆角矩形（见 [`SETTINGS_EXPONENT`]），四角是超椭圆的
//! 四分之一弧、四条边是直线。n = 2 时退化为标准圆弧，正好作为对照。
//!
//! 角部参数化（每角 `t ∈ [0, π/2]`，`(cx, cy)` 为该角的圆心）：
//!
//! ```text
//! x = cx + r · sign(cos t) · |cos t|^(2/n)
//! y = cy + r · sign(sin t) · |sin t|^(2/n)
//! ```
//!
//! 代入可得 `|(x-cx)/r|^n + |(y-cy)/r|^n = |cos t|^2 + |sin t|^2 = 1`，
//! 即采样点严格落在超椭圆上；n = 2 时 `|·|^(2/2) = |·|`，退化为圆弧。
//!
//! 本模块是纯数学：不依赖 windows / Direct2D / 窗口状态，便于单测与独立示例验证。
//! 内外同心时内圆角 = 外圆角 − 内边距（同一指数），见 [`concentric_inner`]。
//!
//! 模块已被 `main.rs` 声明，但当前 UI 集成由后续任务完成，故先整体允许死代码。

use std::f32::consts::FRAC_PI_2;

/// 设置窗使用的超椭圆指数：比圆弧（n=2）更"方"，但不像矩形那样有尖角。
pub const SETTINGS_EXPONENT: f32 = 4.6;

/// 一个超椭圆圆角矩形的规格。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapeSpec {
    /// 矩形 `(x, y, w, h)`，屏幕/DIP 坐标，y 轴向下。
    pub rect: (f32, f32, f32, f32),
    /// 四角圆角半径 r。
    pub radius: f32,
    /// 超椭圆指数 n：2 = 标准圆弧，4.6 = 设置窗用的 squircle。
    pub exponent: f32,
}

/// 生成超椭圆圆角矩形的闭合折线（顺时针，屏幕坐标）。
///
/// - 每角采样 `segments_per_corner + 1` 个点，含两个切点；四条直边由相邻角的
///   端点直接连线（不额外插点）。
/// - 因此返回点数 = `4 * segments_per_corner + 4`，且最后一点到第一点的隐式
///   连线就是顶边的直线段（即路径闭合）。
/// - 半径超过 `min(w, h) / 2` 时按该值截断，保证不出现自交。
/// - `segments_per_corner` 为 0 时按 1 处理（退化为四角直线）。
pub fn superellipse_rect_path(spec: &ShapeSpec, segments_per_corner: usize) -> Vec<(f32, f32)> {
    let (x, y, w, h) = spec.rect;
    let r = clamped_radius(spec);
    let p = 2.0 / normalized_exponent(spec.exponent);
    let seg = segments_per_corner.max(1);
    let seg_f = seg as f32;
    let centers = corner_centers(spec);

    // 每角的方向与参数 t 的走向（t 始终在 [0, π/2] 内变化）：
    //   forward = true  : t 从 0 → π/2，起点是"进入边"的切点；
    //   forward = false : t 从 π/2 → 0，起点是"进入边"的切点。
    // 顺序为顺时针：右上、右下、左下、左上。
    let corners: [(f32, f32, bool); 4] = [
        (1.0, -1.0, false), // 右上：顶边 → 右边
        (1.0, 1.0, true),   // 右下：右边 → 底边
        (-1.0, 1.0, false), // 左下：底边 → 左边
        (-1.0, -1.0, true), // 左上：左边 → 顶边
    ];

    let mut pts = Vec::with_capacity(4 * (seg + 1));
    for (i, &(sx, sy, forward)) in corners.iter().enumerate() {
        let (cx, cy) = centers[i];
        // 两端切点用精确坐标，避免 cos(π/2) 的浮点残差让直边端点抖动。
        let start = if forward {
            (cx + sx * r, cy)
        } else {
            (cx, cy + sy * r)
        };
        let end = if forward {
            (cx, cy + sy * r)
        } else {
            (cx + sx * r, cy)
        };
        pts.push(start);
        for k in 1..seg {
            let u = k as f32 / seg_f;
            let t = if forward { u * FRAC_PI_2 } else { (1.0 - u) * FRAC_PI_2 };
            let (sin_t, cos_t) = t.sin_cos();
            let a = cos_t.abs().powf(p);
            let b = sin_t.abs().powf(p);
            pts.push((cx + sx * r * a, cy + sy * r * b));
        }
        pts.push(end);
    }
    debug_assert_eq!(pts.len(), 4 * seg + 4);
    debug_assert!(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite());
    pts
}

/// 四个角的圆心，顺序与 [`superellipse_rect_path`] 一致：右上、右下、左下、左上。
pub fn corner_centers(spec: &ShapeSpec) -> [(f32, f32); 4] {
    let (x, y, w, h) = spec.rect;
    let r = clamped_radius(spec);
    [
        (x + w - r, y + r),     // 右上
        (x + w - r, y + h - r), // 右下
        (x + r, y + h - r),     // 左下
        (x + r, y + r),         // 左上
    ]
}

/// 四角半径各不相同的超椭圆圆角矩形（task-24）。
///
/// `radii` 顺序与 [`corner_centers`] 一致：**[右上, 右下, 左下, 左上]**。
/// 传入 0 的角就是直角——用在"容器贴到窗口边缘"的场合：那条边由 Windows 自己
/// 的窗口圆角裁切，容器再画自己的大圆角就会露出"两层角"。
pub fn superellipse_rect_path_corners(
    spec: &ShapeSpec,
    segments_per_corner: usize,
    radii: [f32; 4],
) -> Vec<(f32, f32)> {
    let (_, _, w, h) = spec.rect;
    let p = 2.0 / normalized_exponent(spec.exponent);
    let seg = segments_per_corner.max(1);
    let seg_f = seg as f32;
    let lim = w.min(h) * 0.5;
    let r: [f32; 4] = radii.map(|v| v.max(0.0).min(lim));
    let centers = corner_centers_corners(spec, r);

    // 顺时针：右上、右下、左下、左上（与 corner_centers 顺序一致）
    let dirs: [(f32, f32, bool); 4] = [
        (1.0, -1.0, false),
        (1.0, 1.0, true),
        (-1.0, 1.0, false),
        (-1.0, -1.0, true),
    ];

    let mut pts = Vec::with_capacity(4 * (seg + 1));
    for (i, &(sx, sy, forward)) in dirs.iter().enumerate() {
        let (cx, cy) = centers[i];
        let rr = r[i];
        // 半径 0：该角是直角，直接给角点。
        if rr <= f32::EPSILON {
            pts.push((cx, cy));
            continue;
        }
        let start = if forward {
            (cx + sx * rr, cy)
        } else {
            (cx, cy + sy * rr)
        };
        let end = if forward {
            (cx, cy + sy * rr)
        } else {
            (cx + sx * rr, cy)
        };
        pts.push(start);
        for k in 1..seg {
            let u = k as f32 / seg_f;
            let t = if forward { u * FRAC_PI_2 } else { (1.0 - u) * FRAC_PI_2 };
            let (sin_t, cos_t) = t.sin_cos();
            let a = cos_t.abs().powf(p);
            let b = sin_t.abs().powf(p);
            pts.push((cx + sx * rr * a, cy + sy * rr * b));
        }
        pts.push(end);
    }
    pts
}

/// 四角独立半径时的角心（顺序：[右上, 右下, 左下, 左上]）。
pub fn corner_centers_corners(spec: &ShapeSpec, r: [f32; 4]) -> [(f32, f32); 4] {
    let (x, y, w, h) = spec.rect;
    [
        (x + w - r[0], y + r[0]),
        (x + w - r[1], y + h - r[1]),
        (x + r[2], y + h - r[2]),
        (x + r[3], y + r[3]),
    ]
}

/// 同心派生：外圆角 `outer_radius`、内边距 `padding` → 内圆角（同一指数）。
///
/// 外圆角 R=40、内边距 P=12 时内圆角为 28，与 `settings_ui.rs` 的
/// `radius_derived` 完全一致。内边距大于外圆角时截断为 0。
pub fn concentric_inner(outer_radius: f32, padding: f32) -> f32 {
    (outer_radius - padding).max(0.0)
}

/// 实际使用的圆角半径：不小于 0，且不超过短边的一半。
fn clamped_radius(spec: &ShapeSpec) -> f32 {
    let (_, _, w, h) = spec.rect;
    spec.radius.max(0.0).min(w * 0.5).min(h * 0.5)
}

/// 指数容错：非有限值或非正值回落到 2（标准圆弧）。
fn normalized_exponent(exponent: f32) -> f32 {
    if exponent.is_finite() && exponent > 0.0 {
        exponent
    } else {
        2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: f32 = 4.6;
    const TOL: f32 = 1e-3;

    fn sample_spec() -> ShapeSpec {
        // 半径 24 <= min(w,h)/2 = 90，不会被截断，可直接用 spec.radius 归一化。
        ShapeSpec {
            rect: (10.0, 20.0, 300.0, 180.0),
            radius: 24.0,
            exponent: N,
        }
    }

    fn close(a: (f32, f32), b: (f32, f32), tol: f32) -> bool {
        let dx = a.0 - b.0;
        let dy = a.1 - b.1;
        (dx * dx + dy * dy).sqrt() <= tol
    }

    /// 单测 1：n=4.6 时每个采样点都满足 |u/r|^4.6 + |v/r|^4.6 = 1。
    /// （u, v 为相对角心的坐标；同时打印最大偏差供报告引用。）
    #[test]
    fn n_4_6_samples_lie_on_superellipse() {
        let spec = sample_spec();
        let seg = 32usize;
        let path = superellipse_rect_path(&spec, seg);
        let r = spec.radius;
        let centers = corner_centers(&spec);

        let mut max_dev = 0.0f32;
        for (i, &(cx, cy)) in centers.iter().enumerate() {
            for k in 0..=seg {
                let (px, py) = path[i * (seg + 1) + k];
                let u = (px - cx) / r;
                let v = (py - cy) / r;
                let dev = (u.abs().powf(N) + v.abs().powf(N) - 1.0).abs();
                max_dev = max_dev.max(dev);
            }
        }
        println!("n=4.6 采样点对 |x/r|^4.6+|y/r|^4.6=1 的最大偏差: {max_dev:.3e}");
        assert!(
            max_dev < TOL,
            "最大拟合偏差 {max_dev:.3e} 超过 {TOL:.0e}"
        );
    }

    /// 单测 2：同心派生 = 外圆角 − 内边距（设置窗设计值 40/12 → 28）。
    #[test]
    fn concentric_inner_subtracts_padding() {
        assert_eq!(concentric_inner(24.0, 10.0), 14.0);
        assert_eq!(concentric_inner(40.0, 12.0), 28.0);
        assert_eq!(concentric_inner(12.0, 24.0), 0.0, "内边距过大时截断为 0");
    }

    /// 单测 3：路径闭合（最后一点→第一点是顶边直线段），点数 = 4*seg + 4。
    #[test]
    fn path_is_closed_with_expected_point_count() {
        let spec = ShapeSpec {
            rect: (0.0, 0.0, 120.0, 80.0),
            radius: 24.0,
            exponent: N,
        };
        let seg = 8usize;
        let path = superellipse_rect_path(&spec, seg);
        assert_eq!(path.len(), 4 * seg + 4);

        let (x, y, w, h) = spec.rect;
        let r = 24.0f32;
        let step = seg + 1;
        // 四个切点：右上末 / 右下首 / 右下末 / 左下首 / 左下末 / 左上首 / 左上末 / 右上首。
        let tr_end = path[step - 1];
        let br_start = path[step];
        let br_end = path[2 * step - 1];
        let bl_start = path[2 * step];
        let bl_end = path[3 * step - 1];
        let tl_start = path[3 * step];
        let tl_end = path[4 * step - 1];
        let tr_start = path[0];

        assert!(close(tr_end, (x + w, y + r), TOL), "右上末点应在右边切点");
        assert!(close(br_start, (x + w, y + h - r), TOL), "右下首点应在右边切点");
        assert!(close(br_end, (x + w - r, y + h), TOL), "右下末点应在底边切点");
        assert!(close(bl_start, (x + r, y + h), TOL), "左下首点应在底边切点");
        assert!(close(bl_end, (x, y + h - r), TOL), "左下末点应在左边切点");
        assert!(close(tl_start, (x, y + r), TOL), "左上首点应在左边切点");
        assert!(close(tl_end, (x + r, y), TOL), "左上末点应在顶边切点");
        assert!(close(tr_start, (x + w - r, y), TOL), "右上首点应在顶边切点");

        // 闭合：末点 → 首点 = 顶边直线段，长度为 w - 2r。
        let closed_len = ((tr_start.0 - tl_end.0).powi(2) + (tr_start.1 - tl_end.1).powi(2)).sqrt();
        assert!(
            (closed_len - (w - 2.0 * r)).abs() < TOL,
            "闭合段长度 {closed_len} 应等于顶边长 {}",
            w - 2.0 * r
        );

        // 所有点都在矩形内，且相邻点不重合（无零长直边）。
        for (i, &(px, py)) in path.iter().enumerate() {
            assert!(px >= x - TOL && px <= x + w + TOL, "第 {i} 点 x={px} 越界");
            assert!(py >= y - TOL && py <= y + h + TOL, "第 {i} 点 y={py} 越界");
            let next = path[(i + 1) % path.len()];
            assert!(!close((px, py), next, 1e-4), "第 {i} 点与下一点重合");
        }
    }

    /// 单测 4：n=2 时四角退化为标准圆弧（采样点到角心距离 = r）。
    #[test]
    fn n_2_degenerates_to_circular_arc() {
        let spec = ShapeSpec {
            rect: (5.0, 7.0, 200.0, 140.0),
            radius: 24.0,
            exponent: 2.0,
        };
        let seg = 16usize;
        let path = superellipse_rect_path(&spec, seg);
        let centers = corner_centers(&spec);
        let r = spec.radius;

        let mut max_err = 0.0f32;
        for (i, &(cx, cy)) in centers.iter().enumerate() {
            for k in 0..=seg {
                let (px, py) = path[i * (seg + 1) + k];
                let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                max_err = max_err.max((d - r).abs());
            }
        }
        println!("n=2 采样点到角心距离对 r=24 的最大误差: {max_err:.3e}");
        assert!(max_err < TOL, "n=2 与圆弧最大误差 {max_err:.3e} 超过 {TOL:.0e}");
    }
}


