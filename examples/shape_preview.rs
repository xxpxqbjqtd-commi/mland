//! 独立验证程序：设置窗的超椭圆圆角矩形（n=4.6）vs 标准圆弧（n=2）。
//!
//! 本程序不链接 windows crate、不依赖窗口状态，可单独编译运行：
//!
//! ```text
//! cargo run --example shape_preview
//! ```
//!
//! 输出 `verify/shape-preview.bmp`（320×320，24bpp），再用 Pillow 转 PNG：
//!
//! ```text
//! python -c "from PIL import Image; Image.open('verify/shape-preview.bmp').save('verify/shape-preview.png')"
//! ```
//!
//! 图面内容：
//! - 上半部：外框 R=24 / n=4.6（亮青）、内框 R=14 / n=4.6（浅青，内边距 10，
//!   即 `concentric_inner(24, 10)`）、同尺寸 R=24 / n=2 圆弧对照（品红）。
//! - 下半部：左上角同一区域 4.5× 放大；左 = n=4.6，右 = n=2，角部曲率差异一眼可见。
//! - 标注 n=4.6 / n=2（内置 3×5 点阵字，不依赖系统字体）。
//!
//! 形状一律来自 `src/settings_shape.rs`，与主程序使用的是同一份几何代码。

#[path = "../src/settings_shape.rs"]
mod settings_shape;

use std::f32::consts::FRAC_1_SQRT_2;
use std::path::Path;

use settings_shape::{concentric_inner, corner_centers, superellipse_rect_path, ShapeSpec};

const W: usize = 320;
const H: usize = 320;

// ---- 配色（RGB）----
const BG: [u8; 3] = [14, 14, 18];
const INSET_BG: [u8; 3] = [20, 20, 28];
const BORDER: [u8; 3] = [48, 48, 60];
const CYAN: [u8; 3] = [56, 196, 255];
const CYAN_DIM: [u8; 3] = [128, 208, 255];
const MAGENTA: [u8; 3] = [255, 62, 150];
const MAGENTA_DIM: [u8; 3] = [196, 58, 118];
const LABEL_SQ: [u8; 3] = [176, 226, 255];
const LABEL_ARC: [u8; 3] = [255, 152, 196];
const LABEL_BOTH: [u8; 3] = [216, 216, 228];

// ---------------------------------------------------------------- 光栅画布

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<[u8; 3]>,
    /// 当前裁剪矩形 `(x0, y0, x1, y1)`，`None` 表示铺满画布。
    clip: Option<(i32, i32, i32, i32)>,
}

impl Canvas {
    fn new(w: usize, h: usize, bg: [u8; 3]) -> Self {
        Self { w, h, px: vec![bg; w * h], clip: None }
    }

    /// 按覆盖率把颜色混到像素上（覆盖率 1 即覆盖）。
    fn blend(&mut self, x: i32, y: i32, color: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        if let Some((x0, y0, x1, y1)) = self.clip {
            if x < x0 || y < y0 || x >= x1 || y >= y1 {
                return;
            }
        }
        let a = alpha.clamp(0.0, 1.0);
        let p = &mut self.px[y as usize * self.w + x as usize];
        for (dst, src) in p.iter_mut().zip(color.iter()) {
            *dst = (*dst as f32 * (1.0 - a) + *src as f32 * a)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    /// 实心矩形填充（坐标取整到像素边界）。
    fn fill_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3]) {
        let xa = x0.min(x1).round() as i32;
        let xb = x0.max(x1).round() as i32;
        let ya = y0.min(y1).round() as i32;
        let yb = y0.max(y1).round() as i32;
        for y in ya..yb {
            for x in xa..xb {
                self.blend(x, y, color, 1.0);
            }
        }
    }

    /// 抗锯齿线段（按到线段的距离估算覆盖率）。
    fn stroke_segment(&mut self, a: (f32, f32), b: (f32, f32), color: [u8; 3], half_w: f32) {
        let (ax, ay) = a;
        let (bx, by) = b;
        let margin = half_w + 1.0;
        let xa = (ax.min(bx) - margin).floor() as i32;
        let xb = (ax.max(bx) + margin).ceil() as i32;
        let ya = (ay.min(by) - margin).floor() as i32;
        let yb = (ay.max(by) + margin).ceil() as i32;
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        for y in ya..=yb {
            for x in xa..=xb {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                let t = if len2 > 1e-12 {
                    (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let qx = ax + t * dx;
                let qy = ay + t * dy;
                let d = ((px - qx).powi(2) + (py - qy).powi(2)).sqrt();
                let cov = (half_w + 0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 画闭合折线（最后一点自动与第一点相连）。
    fn stroke_closed(&mut self, pts: &[(f32, f32)], color: [u8; 3], half_w: f32) {
        if pts.len() < 2 {
            return;
        }
        for i in 0..pts.len() {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            self.stroke_segment(a, b, color, half_w);
        }
    }

    /// 内置 3×5 点阵字（只含本图需要字符），放大 `scale` 倍绘制。
    fn draw_text(&mut self, x: f32, y: f32, text: &str, color: [u8; 3], scale: usize) {
        let x0 = x.round() as i32;
        let y0 = y.round() as i32;
        let s = scale as i32;
        let mut cx = x0;
        for ch in text.chars() {
            let rows = glyph(ch);
            for (row, bits) in rows.iter().enumerate() {
                for col in 0..3i32 {
                    if bits & (1 << (2 - col)) != 0 {
                        let px = (cx + col * s) as f32;
                        let py = (y0 + row as i32 * s) as f32;
                        self.fill_rect(px, py, px + s as f32, py + s as f32, color);
                    }
                }
            }
            cx += 3 * s + s;
        }
    }
}

/// 3×5 点阵字模：每行一个 3 位掩码（bit2 = 最左列），自上而下 5 行。
fn glyph(ch: char) -> [u8; 5] {
    match ch {
        'n' => [0b000, 0b110, 0b101, 0b101, 0b101],
        '=' => [0b000, 0b111, 0b000, 0b111, 0b000],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b001],
        '6' => [0b110, 0b100, 0b110, 0b101, 0b110],
        '2' => [0b110, 0b001, 0b010, 0b100, 0b111],
        'b' => [0b100, 0b100, 0b110, 0b101, 0b110],
        'o' => [0b000, 0b110, 0b101, 0b101, 0b110],
        't' => [0b010, 0b111, 0b010, 0b010, 0b011],
        'h' => [0b100, 0b100, 0b110, 0b101, 0b101],
        _ => [0b000, 0b000, 0b000, 0b000, 0b000],
    }
}

fn text_width(text: &str, scale: usize) -> f32 {
    let n = text.chars().count() as f32;
    let char_w = (3 * scale) as f32;
    let gap = scale as f32;
    n * char_w + (n - 1.0).max(0.0) * gap
}

/// 把一条形状路径映射后描边；`map` 负责缩放/平移。
fn draw_shape<F: Fn((f32, f32)) -> (f32, f32)>(
    cv: &mut Canvas,
    spec: &ShapeSpec,
    segments_per_corner: usize,
    color: [u8; 3],
    half_w: f32,
    map: F,
) {
    let pts = superellipse_rect_path(spec, segments_per_corner);
    let mapped: Vec<(f32, f32)> = pts.iter().map(|&p| map(p)).collect();
    cv.stroke_closed(&mapped, color, half_w);
}

/// 画一个角部放大镜：把源区域 `src` 起、边长 `size` 的方块按 `zoom` 放大到 `(ox, oy)`。
fn draw_corner_inset(
    cv: &mut Canvas,
    ox: f32,
    oy: f32,
    src: (f32, f32),
    size: f32,
    zoom: f32,
    items: &[(&ShapeSpec, [u8; 3], f32)],
    label: &str,
    label_color: [u8; 3],
) {
    let x1 = ox + size * zoom;
    let y1 = oy + size * zoom;
    cv.fill_rect(ox - 2.0, oy - 2.0, x1 + 2.0, y1 + 2.0, INSET_BG);
    // 1px 边框
    cv.fill_rect(ox - 2.0, oy - 2.0, x1 + 2.0, oy - 1.0, BORDER);
    cv.fill_rect(ox - 2.0, y1 + 1.0, x1 + 2.0, y1 + 2.0, BORDER);
    cv.fill_rect(ox - 2.0, oy - 1.0, ox - 1.0, y1 + 1.0, BORDER);
    cv.fill_rect(x1 + 1.0, oy - 1.0, x1 + 2.0, y1 + 1.0, BORDER);

    // 只在本面板内画形状，避免角部曲线溢出到画布其他位置。
    cv.clip = Some((
        ox.round() as i32,
        oy.round() as i32,
        x1.round() as i32,
        y1.round() as i32,
    ));
    for &(spec, color, half_w) in items {
        draw_shape(cv, spec, 96, color, half_w, |(px, py)| {
            (ox + (px - src.0) * zoom, oy + (py - src.1) * zoom)
        });
    }
    cv.clip = None;

    let scale = 3;
    let tw = text_width(label, scale);
    cv.draw_text(ox + (size * zoom - tw) / 2.0, y1 + 6.0, label, label_color, scale);
}

// ---------------------------------------------------------------- 输出 BMP

fn write_bmp(path: &Path, cv: &Canvas) -> std::io::Result<()> {
    let row_bytes = (cv.w * 3 + 3) & !3;
    let data_size = row_bytes * cv.h;
    let file_size = 54 + data_size;
    let mut out: Vec<u8> = Vec::with_capacity(file_size);

    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // 保留
    out.extend_from_slice(&54u32.to_le_bytes()); // 像素数据偏移
    out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
    out.extend_from_slice(&(cv.w as i32).to_le_bytes());
    out.extend_from_slice(&(cv.h as i32).to_le_bytes()); // 正数 = 自下而上
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(data_size as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 DPI
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    for y in (0..cv.h).rev() {
        for x in 0..cv.w {
            let p = cv.px[y * cv.w + x];
            out.extend_from_slice(&[p[2], p[1], p[0]]); // BGR
        }
        for _ in (cv.w * 3)..row_bytes {
            out.push(0);
        }
    }
    std::fs::write(path, out)
}

// ---------------------------------------------------------------- main

fn main() -> std::io::Result<()> {
    // 设置窗设计值：外圆角 R=24、内边距 P=10 → 内圆角 14（同指数 n=4.6）。
    let outer_r = 24.0f32;
    let pad = 10.0f32;
    let inner_r = concentric_inner(outer_r, pad);
    let n_sq = settings_shape::SETTINGS_EXPONENT; // 4.6
    let n_arc = 2.0f32;
    let seg = 32usize;

    let rect = (96.0f32, 24.0f32, 128.0f32, 128.0f32);
    let inner_rect = (rect.0 + pad, rect.1 + pad, rect.2 - 2.0 * pad, rect.3 - 2.0 * pad);

    let outer_sq = ShapeSpec { rect, radius: outer_r, exponent: n_sq };
    let inner_sq = ShapeSpec { rect: inner_rect, radius: inner_r, exponent: n_sq };
    let outer_arc = ShapeSpec { rect, radius: outer_r, exponent: n_arc };
    let inner_arc = ShapeSpec { rect: inner_rect, radius: inner_r, exponent: n_arc };

    let mut cv = Canvas::new(W, H, BG);

    // 上半部：三个形状同心叠放。品红 = n=2 圆弧对照，青 = n=4.6 超椭圆。
    draw_shape(&mut cv, &inner_sq, seg, CYAN_DIM, 1.3, |p| p);
    draw_shape(&mut cv, &outer_sq, seg, CYAN, 1.5, |p| p);
    draw_shape(&mut cv, &outer_arc, seg, MAGENTA, 1.5, |p| p);

    // 下半部：左上角同一区域放大成三块：n=4.6 / n=2 / 两者叠放。
    let zoom = 3.2f32;
    let src = (93.0f32, 21.0f32);
    let size = 30.0f32;
    let top = 168.0f32;
    draw_corner_inset(
        &mut cv,
        8.0,
        top,
        src,
        size,
        zoom,
        &[(&outer_sq, CYAN, 1.5), (&inner_sq, CYAN_DIM, 1.2)],
        "n=4.6",
        LABEL_SQ,
    );
    draw_corner_inset(
        &mut cv,
        112.0,
        top,
        src,
        size,
        zoom,
        &[(&outer_arc, MAGENTA, 1.5), (&inner_arc, MAGENTA_DIM, 1.2)],
        "n=2",
        LABEL_ARC,
    );
    draw_corner_inset(
        &mut cv,
        216.0,
        top,
        src,
        size,
        zoom,
        &[
            (&outer_sq, CYAN, 1.5),
            (&inner_sq, CYAN_DIM, 1.2),
            (&outer_arc, MAGENTA, 1.5),
            (&inner_arc, MAGENTA_DIM, 1.2),
        ],
        "both",
        LABEL_BOTH,
    );

    // ---- 拟合数据（终稿截图/报告直接引用）----
    let path = superellipse_rect_path(&outer_sq, seg);
    let centers = corner_centers(&outer_sq);
    let r = outer_sq.radius;
    let mut max_dev = 0.0f32;
    for (i, &(cx, cy)) in centers.iter().enumerate() {
        for k in 0..=seg {
            let (px, py) = path[i * (seg + 1) + k];
            let dev = (((px - cx) / r).abs().powf(n_sq) + ((py - cy) / r).abs().powf(n_sq) - 1.0).abs();
            max_dev = max_dev.max(dev);
        }
    }
    // 45° 方向（角平分线）上的坐标：|u| = r · 2^(-1/n)。
    let diag_sq = r * 0.5f32.powf(1.0 / n_sq);
    let diag_arc = r * FRAC_1_SQRT_2;
    println!(
        "superellipse n={n_sq}: max | |u/r|^n + |v/r|^n - 1 | = {max_dev:.3e} (segments/corner={seg}, points={})",
        path.len()
    );
    println!(
        "45deg corner offset: n={n_sq} u=v={diag_sq:.3}px vs arc {diag_arc:.3}px (delta {:.3}px)",
        diag_sq - diag_arc
    );
    println!("inner radius = concentric_inner({outer_r}, {pad}) = {inner_r}");

    let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("verify");
    std::fs::create_dir_all(&out_dir)?;
    let bmp_path = out_dir.join("shape-preview.bmp");
    write_bmp(&bmp_path, &cv)?;
    println!("wrote {}", bmp_path.display());
    Ok(())
}
