//! v0.22 多插件槽：插件 PNG 图标解码 + 可选「自动主题适配」。
//!
//! 数据契约：`media_card::CoverBitmap` 为 **BGRA8、预乘 alpha** 位图。
//! 本模块只消费 `decode_cover` 的输出（输入 PNG 由 `decode_cover` 中心裁方形、短边 ≤320、
//! 四角圆角烘焙）；本模块不修改 `media_card`，只做校验、亮度分析、纯 CPU 主题适配。
//!
//! - **原图模式**（`adapt=false`）：直接把 `decode_cover` 的结果交给调用方（按 24 DIP 显示）。
//! - **自动主题适配模式**（`adapt=true`）：按原图亮度烘焙一个 `ADAPT_PX`×`ADAPT_PX`（96×96）的
//!   圆角底 + 居中缩小图标（`ADAPT_ICON_PX`×`ADAPT_ICON_PX` = 76×76，约 79% 边长），四角透明：
//!     * 原图 luma **> 0.55**（亮图标）→ 黑色底，alpha≈0.42（A=107；预乘 RGB=0）；
//!     * 否则（暗图标 / 全透明 / 空图，luma 中性=0.5）→ 白色底，alpha≈0.88（A=224；预乘 RGB=224）。
//!   即亮图标垫深底、暗图标垫浅底，保证图标在深/浅两种顶部栏上都有对比。
//!
//! `icon_luma` 口径：**alpha 加权平均亮度**（0..1；透明像素忽略；全透明=0.5 中性）。因为
//! `CoverBitmap` 的 RGB 已是预乘 alpha，所以加权亮度可写成
//! `Σ(0.299·R_p + 0.587·G_p + 0.114·B_p) / Σ(A)`（BGRA 顺序；A=0 的像素跳过）。
//!
//! 适配缩放：对 76×76 目标每像素做 4×4 超采样，每个子样本在源图上双线性采样（通道含 alpha
//! 全部按预乘值线性插值——预乘空间插值不会出现透明边发黑/发亮），再以 premultiplied over
//! 合成到圆角底上。底的圆角覆盖率同样用 4×4 超采样抗锯齿；不使用 D2D/D3D，纯 CPU。
//!
//! ⚠ 调用前校验：`decode_cover` 的 `finalize_cover` 对 `min(width,height)==1` 会 panic
//! （`(side*0.2126).clamp(1.0, side*0.5)` 在 side=1 时 min>max）。本模块在调用 `decode_cover`
//! 前自行解析 PNG IHDR：0 尺寸或最短边 <2 的 PNG 直接返回 `Err`，不让插件输入触发 panic。

use crate::media_card::{decode_cover, CoverBitmap};

/// 自动主题适配输出边长（px）。
pub const ADAPT_PX: u32 = 96;
/// 自动适配时居中图标的目标边长（px）；约 79%（规格“约 78%，如 76×76”）。
pub const ADAPT_ICON_PX: u32 = 76;
/// 单个插件图标 PNG 的最大字节数（256KB）。超过直接拒绝（文件先看 metadata，不读入）。
pub const K_PLUGIN_ICON_MAX_BYTES: usize = 256 * 1024;
/// PNG 文件签名（8 字节）。
pub const K_PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// 亮/暗判定阈值：`icon_luma` 严格大于该值 → 深色底，否则浅色底。
const K_LUMA_DARK_BG_THRESHOLD: f32 = 0.55;
/// 深色底（亮图标时）的 alpha（0..255）≈0.42。
const K_DARK_BASE_ALPHA: u8 = 107;
/// 浅色底（暗图标时）的 alpha（0..255）≈0.88。
const K_LIGHT_BASE_ALPHA: u8 = 224;
/// 圆角半径占输出边长的比例（22%）。
const K_BASE_RADIUS_RATIO: f32 = 0.22;
/// 抗锯齿 / 缩放的每轴超采样数。
const K_SUPERSAMPLE: u32 = 4;

/// `load_icon_file` / `load_icon_bytes` 的结果。
#[derive(Clone, Debug)]
pub struct LoadedIcon {
    /// 最终位图：
    /// - `adapted == false`：`decode_cover` 的原图结果（中心裁方形、≤320、圆角烘焙、BGRA 预乘）；
    /// - `adapted == true`：`adapt_icon` 的结果（96×96 圆角底 + 76×76 居中图标，BGRA 预乘）。
    pub bitmap: CoverBitmap,
    /// 是否经过自动主题适配（`adapt=true` 且 `adapt_icon` 成功）。
    pub adapted: bool,
    /// **未适配原图**的 alpha 加权平均亮度（0..1；全透明/空图=0.5 中性）。
    /// 自动适配的“亮→深底 / 暗→浅底”判定即用此值；适配后仍保留原图 luma，便于日志/调试。
    pub luma: f32,
}

/// 读取插件 PNG 文件并解码。
///
/// 先 `metadata` 检查（存在、是文件、≤256KB）再读入；读入后走 `load_icon_bytes` 的
/// 签名/尺寸/`decode_cover` 校验。`adapt=false` 返回原图，`adapt=true` 返回自动主题适配图。
pub fn load_icon_file(path: &std::path::Path, adapt: bool) -> Result<LoadedIcon, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("icon file not readable: {} ({e})", path.display()))?;
    if !meta.is_file() {
        return Err(format!("icon path is not a file: {}", path.display()));
    }
    if meta.len() > K_PLUGIN_ICON_MAX_BYTES as u64 {
        return Err(format!(
            "icon file too large: {} bytes (max {} bytes = 256KB): {}",
            meta.len(),
            K_PLUGIN_ICON_MAX_BYTES,
            path.display()
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("icon file read failed: {} ({e})", path.display()))?;
    // 再在 bytes 层校验一次（防 metadata 后文件增长 / 竞态）。
    load_icon_bytes(&bytes, adapt)
}

/// 从 PNG 字节解码插件图标（≤256KB、PNG 签名、可被 `decode_cover` 解码）。
///
/// - `adapt=false`：`bitmap = decode_cover(bytes)`，`adapted=false`，`luma=icon_luma(&raw)`；
/// - `adapt=true`：`bitmap = adapt_icon(&raw)`，`adapted=true`，`luma` 仍为 **raw** 的 luma。
pub fn load_icon_bytes(bytes: &[u8], adapt: bool) -> Result<LoadedIcon, String> {
    validate_png_bytes(bytes)?;
    let raw = decode_cover(bytes).ok_or_else(|| {
        format!(
            "icon PNG decode failed (invalid/unsupported/too-large image, {} bytes)",
            bytes.len()
        )
    })?;
    validate_bitmap(&raw, "decoded icon")?;
    let luma = icon_luma(&raw);
    if adapt {
        let bitmap = adapt_icon(&raw)?;
        Ok(LoadedIcon { bitmap, adapted: true, luma })
    } else {
        Ok(LoadedIcon { bitmap: raw, adapted: false, luma })
    }
}

/// 自动主题适配（CPU 烘焙，无需 D2D/D3D）：按原图亮度选对比色圆角底 + 居中缩小图标。
///
/// 输出固定 `ADAPT_PX`×`ADAPT_PX`（96×96），BGRA 预乘 alpha：
/// - 圆角正方形底，圆角半径 = 22% 边长（96 → 21.12px），4×4 超采样抗锯齿，四角透明；
/// - 亮图标（`icon_luma(icon) > 0.55`）→ 黑底 A=107（预乘 RGB=0）；
///   否则 → 白底 A=224（预乘 RGB=224）；
/// - 居中 76×76 图标（偏移 10px），4×4 超采样 + 预乘双线性缩放，premultiplied over 合成。
/// 输入必须非空且 `bgra` 长度 ≥ `width*height*4`，否则返回 `Err`。
pub fn adapt_icon(icon: &CoverBitmap) -> Result<CoverBitmap, String> {
    validate_bitmap(icon, "icon")?;
    let luma = icon_luma(icon);
    let (base_bg, base_a): ([f32; 3], f32) = if luma > K_LUMA_DARK_BG_THRESHOLD {
        // 亮图标 → 深色底：黑，alpha≈0.42；预乘 RGB = 0。
        ([0.0, 0.0, 0.0], K_DARK_BASE_ALPHA as f32)
    } else {
        // 暗图标/全透明 → 浅色底：白，alpha≈0.88；预乘 RGB = 255 * 224/255 = 224。
        let a = K_LIGHT_BASE_ALPHA as f32;
        let premul = 255.0 * a / 255.0;
        ([premul, premul, premul], a)
    };
    let side = ADAPT_PX;
    let side_f = side as f32;
    let radius = (side_f * K_BASE_RADIUS_RATIO).min(side_f * 0.5);
    let icon_px = ADAPT_ICON_PX.min(side);
    let icon_off = (side - icon_px) / 2;
    let mut out = vec![0u8; (side * side * 4) as usize];

    for y in 0..side {
        for x in 0..side {
            // 圆角底：cov ∈ 0..=1；底色预乘后乘覆盖率。
            let cov = rounded_square_coverage(x, y, side, radius);
            let mut b = base_bg[0] * cov;
            let mut g = base_bg[1] * cov;
            let mut r = base_bg[2] * cov;
            let mut a = base_a * cov;
            // 居中图标区域（硬矩形；图标自身的圆角/透明由来源位图的 alpha 提供）。
            if x >= icon_off
                && y >= icon_off
                && x < icon_off + icon_px
                && y < icon_off + icon_px
            {
                let s = sample_icon_supersampled(
                    icon,
                    (x - icon_off) as f32,
                    (y - icon_off) as f32,
                    icon_px,
                );
                // premultiplied over: src + dst * (1 - src_a)
                let src_a = (s[3] / 255.0).clamp(0.0, 1.0);
                let keep = 1.0 - src_a;
                b = s[0] + b * keep;
                g = s[1] + g * keep;
                r = s[2] + r * keep;
                a = s[3] + a * keep;
            }
            let i = ((y * side + x) * 4) as usize;
            out[i] = clamp_u8(b);
            out[i + 1] = clamp_u8(g);
            out[i + 2] = clamp_u8(r);
            out[i + 3] = clamp_u8(a);
        }
    }
    Ok(CoverBitmap { width: side, height: side, bgra: out })
}

/// 图标平均亮度（alpha 加权；0..1；透明像素忽略；全透明=0.5 中性）。
///
/// 按 `CoverBitmap` 契约 RGB 为预乘 alpha；详见模块文档的公式。数据长度不足/零尺寸时
/// 不 panic，按“全透明”返回 0.5。
pub fn icon_luma(icon: &CoverBitmap) -> f32 {
    let n = match (icon.width as usize).checked_mul(icon.height as usize) {
        Some(n) if n > 0 => n,
        _ => return 0.5,
    };
    let need = match n.checked_mul(4) {
        Some(v) if icon.bgra.len() >= v => v,
        _ => return 0.5,
    };
    let mut sum_a = 0.0f64;
    let mut sum_l = 0.0f64;
    for px in icon.bgra[..need].chunks_exact(4) {
        // BGRA，预乘 alpha。像素颜色亮度 Y = 0.299R + 0.587G + 0.114B；
        // α 加权平均 = Σ(A/255 · Y) / Σ(A/255) = Σ(Y_p) / Σ(A)，Y_p 为预乘通道算出的亮度。
        // 结果已是 0..1（白/不透明 = 255/255 = 1；半透明白 [128,128,128,128] = 128/128 = 1）。
        let a = px[3] as f64;
        if a <= 0.0 {
            continue;
        }
        sum_l += 0.299 * px[2] as f64 + 0.587 * px[1] as f64 + 0.114 * px[0] as f64;
        sum_a += a;
    }
    if sum_a <= 0.0 {
        0.5
    } else {
        (sum_l / sum_a).clamp(0.0, 1.0) as f32
    }
}

// ---------------------------------------------------------------- 内部：校验

/// PNG 字节校验：大小、签名、PNG IHDR 尺寸（0 或最短边 <2 拒绝，避免 decode_cover 的 panic）。
fn validate_png_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > K_PLUGIN_ICON_MAX_BYTES {
        return Err(format!(
            "icon PNG too large: {} bytes (max {} bytes = 256KB)",
            bytes.len(),
            K_PLUGIN_ICON_MAX_BYTES
        ));
    }
    if bytes.is_empty() {
        return Err("icon PNG is empty".to_string());
    }
    if !bytes.starts_with(K_PNG_SIGNATURE) {
        return Err("icon is not a PNG (bad PNG signature)".to_string());
    }
    if let Some((w, h)) = png_ihdr_dimensions(bytes) {
        if w == 0 || h == 0 {
            return Err(format!("icon PNG has zero dimensions ({w}x{h})"));
        }
        if w.min(h) < 2 {
            return Err(format!(
                "icon PNG too small ({w}x{h}); need at least 2x2 pixels (decode_cover requires side >= 2)"
            ));
        }
    }
    Ok(())
}

/// 解析 PNG 的 IHDR 宽高（大端 u32）。仅当 PNG 签名后紧跟标准 IHDR 时返回 Some；
/// 解析不了就返回 None，由 WIC/`decode_cover` 的 None 兜底（不 panic，不误判）。
fn png_ihdr_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((w, h))
}

/// `CoverBitmap` 形状/长度校验：零尺寸 / 数据不足都拒绝（不 panic）。
fn validate_bitmap(icon: &CoverBitmap, what: &str) -> Result<(), String> {
    if icon.width == 0 || icon.height == 0 {
        return Err(format!(
            "{what}: zero-size bitmap ({}x{})",
            icon.width, icon.height
        ));
    }
    let need = (icon.width as usize)
        .checked_mul(icon.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("{what}: bitmap size overflow ({}x{})", icon.width, icon.height))?;
    if icon.bgra.len() < need {
        return Err(format!(
            "{what}: bitmap data too short ({} < {} bytes for {}x{})",
            icon.bgra.len(),
            need,
            icon.width,
            icon.height
        ));
    }
    Ok(())
}

fn clamp_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

// ---------------------------------------------------------------- 内部：圆角底 / 缩放 / 合成

/// 圆角正方形在目标像素 `(px, py)` 的覆盖率（0..=1）：每像素 4×4 子样本，点在圆角矩形内计数。
fn rounded_square_coverage(px: u32, py: u32, side: u32, radius: f32) -> f32 {
    let ss = K_SUPERSAMPLE;
    let inv = 1.0 / ss as f32;
    let side_f = side as f32;
    let r = radius.clamp(0.0, side_f * 0.5);
    let mut inside = 0u32;
    for sy in 0..ss {
        for sx in 0..ss {
            let x = px as f32 + (sx as f32 + 0.5) * inv;
            let y = py as f32 + (sy as f32 + 0.5) * inv;
            // 最近角心：把点夹到 [r, side-r]×[r, side-r]（中间区域 dx=dy=0 → 必在内部）。
            let cx = x.clamp(r, side_f - r);
            let cy = y.clamp(r, side_f - r);
            let dx = x - cx;
            let dy = y - cy;
            if dx * dx + dy * dy <= r * r {
                inside += 1;
            }
        }
    }
    inside as f32 / (ss * ss) as f32
}

/// 预乘 alpha 的双线性采样（`fx/fy` 为源图连续坐标；像素中心在整数坐标）。
/// 返回 premultiplied BGRA（0..255 浮点）。越界按边缘夹取（clamp-to-edge）。
fn sample_bilinear_premul(icon: &CoverBitmap, fx: f32, fy: f32) -> [f32; 4] {
    let w = icon.width as i32;
    let h = icon.height as i32;
    let x = fx.clamp(0.0, (w - 1) as f32);
    let y = fy.clamp(0.0, (h - 1) as f32);
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = x - x0 as f32;
    let ty = y - y0 as f32;
    let at = |xi: i32, yi: i32| -> [f32; 4] {
        let i = ((yi as usize) * icon.width as usize + xi as usize) * 4;
        let a = icon.bgra[i + 3] as f32;
        // 预乘数据应满足 RGB ≤ A。防御：PNG straight-alpha 解码/坏数据可能在 alpha=0 的
        // 像素里残留 RGB；若不在采样前夹到 A，缩放/合成时这些透明区的颜色会“冒出来”。
        // 对合法预乘位图这是 no-op（a=0 → RGB=0）。
        [
            (icon.bgra[i] as f32).min(a),
            (icon.bgra[i + 1] as f32).min(a),
            (icon.bgra[i + 2] as f32).min(a),
            a,
        ]
    };
    let p00 = at(x0, y0);
    let p10 = at(x1, y0);
    let p01 = at(x0, y1);
    let p11 = at(x1, y1);
    let mut out = [0.0f32; 4];
    for c in 0..4 {
        let top = p00[c] + (p10[c] - p00[c]) * tx;
        let bot = p01[c] + (p11[c] - p01[c]) * tx;
        out[c] = top + (bot - top) * ty;
    }
    out
}

/// 将图标缩到 `dst`×`dst`：目标每像素 4×4 超采样，每个子样本用预乘双线性采样后取平均。
/// `local_x/local_y` 是目标像素在图标目标区域内的整数索引（0..dst）。
fn sample_icon_supersampled(
    icon: &CoverBitmap,
    local_x: f32,
    local_y: f32,
    dst: u32,
) -> [f32; 4] {
    let ss = K_SUPERSAMPLE;
    let inv = 1.0 / ss as f32;
    let sx_scale = icon.width as f32 / dst as f32;
    let sy_scale = icon.height as f32 / dst as f32;
    let mut acc = [0.0f32; 4];
    for sy in 0..ss {
        for sx in 0..ss {
            let dx = local_x + (sx as f32 + 0.5) * inv;
            let dy = local_y + (sy as f32 + 0.5) * inv;
            // 连续坐标 → 像素中心为整数的源坐标（+0.5 取目标像素中心，再 -0.5 对齐源像素中心）。
            let fx = dx * sx_scale - 0.5;
            let fy = dy * sy_scale - 0.5;
            let c = sample_bilinear_premul(icon, fx, fy);
            for k in 0..4 {
                acc[k] += c[k];
            }
        }
    }
    let n = (ss * ss) as f32;
    [acc[0] / n, acc[1] / n, acc[2] / n, acc[3] / n]
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;

    /// 2×2 纯白不透明 RGBA PNG（由 Pillow 校验；用于走通 WIC/decode_cover 的真实路径）。
    /// 注：1×1 不能作为有效样本——decode_cover 的 finalize_cover 在 side==1 会 panic，
    /// 本模块会先按 IHDR 拒绝（见 `load_icon_bytes_rejects_1x1_png_before_decode_cover_panics`）。
    const MIN_PNG_2X2_WHITE: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72,
        0xB6, 0x0D, 0x24, 0x00, 0x00, 0x00, 0x0E, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0xF8,
        0x0F, 0x05, 0x0C, 0x30, 0x06, 0x00, 0x8F, 0x82, 0x0F, 0xF1, 0x21, 0xCD, 0x18, 0x27, 0x00,
        0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    /// 1×1 纯白 RGBA PNG（仅用于验证“过小”被拒绝；不可传入 decode_cover，会 panic）。
    const MIN_PNG_1X1_WHITE: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0B, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0xF8,
        0x0F, 0x04, 0x00, 0x09, 0xFB, 0x03, 0xFD, 0x68, 0xFA, 0x1C, 0xCC, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn bmp(w: u32, h: u32, px: &[[u8; 4]]) -> CoverBitmap {
        assert_eq!(px.len() as u32, w * h, "test bitmap pixel count");
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for p in px {
            bgra.extend_from_slice(p);
        }
        CoverBitmap { width: w, height: h, bgra }
    }

    fn solid(w: u32, h: u32, bgra: [u8; 4]) -> CoverBitmap {
        CoverBitmap {
            width: w,
            height: h,
            bgra: vec![bgra[0], bgra[1], bgra[2], bgra[3]].repeat((w * h) as usize),
        }
    }

    fn px_at(icon: &CoverBitmap, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * icon.width + x) * 4) as usize;
        [icon.bgra[i], icon.bgra[i + 1], icon.bgra[i + 2], icon.bgra[i + 3]]
    }

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "mland_plugin_icons_test_{}_{}_{}.tmp",
            std::process::id(),
            tag,
            nanos
        ))
    }

    // ---------------------------------------------------------------- icon_luma

    #[test]
    fn luma_deep_and_light_and_transparent() {
        assert!((icon_luma(&solid(4, 4, [255, 255, 255, 255])) - 1.0).abs() < 1e-4);
        assert!(icon_luma(&solid(4, 4, [0, 0, 0, 255])) < 1e-4);
        // 全透明 → 0.5 中性。
        assert!((icon_luma(&solid(4, 4, [0, 0, 0, 0])) - 0.5).abs() < 1e-4);
        // 零尺寸 / 数据不足 → 不 panic，0.5。
        let zero = CoverBitmap { width: 0, height: 0, bgra: Vec::new() };
        assert!((icon_luma(&zero) - 0.5).abs() < 1e-4);
        let short = CoverBitmap { width: 2, height: 2, bgra: vec![255; 3] };
        assert!((icon_luma(&short) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn luma_uses_bgra_channel_order() {
        // 纯蓝 B=255 → 0.114；纯绿 G=255 → 0.587；纯红 R=255 → 0.299。
        assert!((icon_luma(&solid(2, 2, [255, 0, 0, 255])) - 0.114).abs() < 1e-3);
        assert!((icon_luma(&solid(2, 2, [0, 255, 0, 255])) - 0.587).abs() < 1e-3);
        assert!((icon_luma(&solid(2, 2, [0, 0, 255, 255])) - 0.299).abs() < 1e-3);
    }

    #[test]
    fn luma_is_alpha_weighted_and_ignores_transparent_pixels() {
        // 1 个不透明白 + 3 个全透明 → 仍是 1.0（透明像素被忽略）。
        let mixed = bmp(
            4,
            1,
            &[
                [255, 255, 255, 255],
                [0, 0, 0, 0],
                [0, 0, 0, 0],
                [0, 0, 0, 0],
            ],
        );
        assert!((icon_luma(&mixed) - 1.0).abs() < 1e-4);
        // 1 个不透明黑 + 1 个不透明白 → 0.5。
        let half = bmp(2, 1, &[[0, 0, 0, 255], [255, 255, 255, 255]]);
        assert!((icon_luma(&half) - 0.5).abs() < 1e-3);
        // alpha 加权：白 A=255 与黑 A=128 → 255 / (255+128) ≈ 0.6658（不是 0.5）。
        let weighted = bmp(2, 1, &[[255, 255, 255, 255], [0, 0, 0, 128]]);
        assert!((icon_luma(&weighted) - 255.0 / 383.0).abs() < 1e-3);
        // 预乘契约：50% 透明白（预乘 BGRA=128,128,128,128）仍是白色亮度 1.0。
        let premul_white = solid(2, 2, [128, 128, 128, 128]);
        assert!((icon_luma(&premul_white) - 1.0).abs() < 1e-3);
    }

    // ---------------------------------------------------------------- adapt_icon

    #[test]
    fn adapt_bright_icon_gets_dark_base_and_keeps_center_color() {
        // 亮黄图标 luma≈0.80 > 0.55 → 深色底。
        let icon = solid(12, 12, [0, 230, 255, 255]);
        assert!(icon_luma(&icon) > 0.55);
        let out = adapt_icon(&icon).expect("adapt bright");
        assert_eq!((out.width, out.height), (ADAPT_PX, ADAPT_PX));
        assert_eq!(out.bgra.len(), (ADAPT_PX * ADAPT_PX * 4) as usize);
        // 图标外、底内部的像素 = 黑底 A=107（预乘 RGB=0）。
        assert_eq!(px_at(&out, 3, 48), [0, 0, 0, K_DARK_BASE_ALPHA]);
        // 图标区域内（偏移 10..86）中心保留图标颜色。
        assert_eq!(px_at(&out, 48, 48), [0, 230, 255, 255]);
        assert_eq!(px_at(&out, 10, 48), [0, 230, 255, 255]);
        // 顶边中点仍在圆角底内（只有四角透明）。
        assert_eq!(px_at(&out, 48, 0), [0, 0, 0, K_DARK_BASE_ALPHA]);
    }

    #[test]
    fn adapt_dark_icon_gets_light_base_and_keeps_center_color() {
        // 深蓝图标 luma≈0.057 < 0.55 → 浅色底。
        let icon = solid(12, 12, [128, 0, 0, 255]);
        assert!(icon_luma(&icon) < 0.55);
        let out = adapt_icon(&icon).expect("adapt dark");
        assert_eq!(
            px_at(&out, 3, 48),
            [K_LIGHT_BASE_ALPHA, K_LIGHT_BASE_ALPHA, K_LIGHT_BASE_ALPHA, K_LIGHT_BASE_ALPHA]
        );
        assert_eq!(px_at(&out, 48, 48), [128, 0, 0, 255]);
    }

    #[test]
    fn adapt_threshold_is_strictly_greater_than_point_55() {
        // 灰 r=g=b=140：140/255≈0.549 → 浅底；141/255≈0.553 → 深底。
        let dark_enough = solid(12, 12, [140, 140, 140, 255]);
        let bright_enough = solid(12, 12, [141, 141, 141, 255]);
        assert!(icon_luma(&dark_enough) < 0.55);
        assert!(icon_luma(&bright_enough) > 0.55);
        assert_eq!(
            px_at(&adapt_icon(&dark_enough).unwrap(), 3, 48),
            [K_LIGHT_BASE_ALPHA, K_LIGHT_BASE_ALPHA, K_LIGHT_BASE_ALPHA, K_LIGHT_BASE_ALPHA]
        );
        assert_eq!(
            px_at(&adapt_icon(&bright_enough).unwrap(), 3, 48),
            [0, 0, 0, K_DARK_BASE_ALPHA]
        );
    }

    #[test]
    fn adapt_corners_are_transparent_and_edge_is_antialiased() {
        let icon = solid(8, 8, [0, 230, 255, 255]);
        let out = adapt_icon(&icon).unwrap();
        for &(x, y) in &[
            (0u32, 0u32),
            (ADAPT_PX - 1, 0),
            (0, ADAPT_PX - 1),
            (ADAPT_PX - 1, ADAPT_PX - 1),
        ] {
            assert_eq!(
                px_at(&out, x, y),
                [0, 0, 0, 0],
                "corner ({x},{y}) must be transparent"
            );
        }
        // 圆角边缘的过渡像素：alpha 在 (0, 深底 alpha) 之间（4×4 超采样 → 抗锯齿）。
        let edge = px_at(&out, 6, 6);
        assert!(
            edge[3] > 0 && edge[3] < K_DARK_BASE_ALPHA,
            "edge alpha should be partial: {edge:?}"
        );
        // 边缘 RGB 也必须按预乘清零/压低（黑底 → R=G=B=0）。
        assert_eq!([edge[0], edge[1], edge[2]], [0, 0, 0]);
    }

    #[test]
    fn adapt_transparent_icon_falls_back_to_light_base() {
        // 全透明 → luma=0.5 → 浅底；图标区域透明 → 露出底（不 panic）。
        let icon = solid(4, 4, [0, 0, 0, 0]);
        let out = adapt_icon(&icon).unwrap();
        assert_eq!(px_at(&out, 48, 48), [224, 224, 224, 224]);
        assert_eq!(px_at(&out, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn adapt_ignores_stale_rgb_in_fully_transparent_pixels() {
        // PNG straight-alpha 的透明像素可能留着 RGB=255（预乘契约下应为 0）。
        // 图标区域全透明 → 不能把颜色“冒”到浅底上；中心应仍只是浅色底。
        let icon = solid(8, 8, [255, 255, 255, 0]);
        let out = adapt_icon(&icon).unwrap();
        assert_eq!(px_at(&out, 48, 48), [224, 224, 224, 224]);
        assert_eq!(px_at(&out, 3, 48), [224, 224, 224, 224]);
    }

    #[test]
    fn adapt_icon_resizes_up_and_down_and_preserves_center() {
        // 2×2 与 320×320 两种尺寸都能缩到 76×76 并完成 96×96。
        for side in [2u32, 320u32] {
            // 亮色（luma≈0.84）→ 深色底。
            let icon = solid(side, side, [30, 230, 255, 255]);
            let out = adapt_icon(&icon).unwrap();
            assert_eq!((out.width, out.height), (ADAPT_PX, ADAPT_PX));
            // 纯色图标的中心像素应保持颜色与不透明（双线性/超采样对常量不变）。
            assert_eq!(px_at(&out, 48, 48), [30, 230, 255, 255], "side={side}");
            assert_eq!(px_at(&out, 3, 48)[3], K_DARK_BASE_ALPHA, "side={side} base");
        }
    }

    #[test]
    fn adapt_rejects_zero_and_short_bitmaps() {
        let zero = CoverBitmap { width: 0, height: 0, bgra: Vec::new() };
        assert!(adapt_icon(&zero).is_err());
        let zero_h = CoverBitmap { width: 4, height: 0, bgra: Vec::new() };
        assert!(adapt_icon(&zero_h).is_err());
        let short = CoverBitmap { width: 2, height: 2, bgra: vec![0u8; 15] };
        assert!(adapt_icon(&short).is_err());
    }

    // ---------------------------------------------------------------- load_icon_* / 校验

    #[test]
    fn load_icon_bytes_accepts_minimal_png_and_adapts() {
        // 2×2 白色 PNG → decode_cover 走 WIC（既有测试已依赖 WIC 可用）。
        let raw = load_icon_bytes(MIN_PNG_2X2_WHITE, false).expect("2x2 PNG should load");
        assert!(!raw.adapted);
        assert_eq!((raw.bitmap.width, raw.bitmap.height), (2, 2));
        assert!(
            (raw.luma - 1.0).abs() < 1e-3,
            "white PNG luma≈1, got {}",
            raw.luma
        );

        let adapted = load_icon_bytes(MIN_PNG_2X2_WHITE, true).expect("2x2 PNG should adapt");
        assert!(adapted.adapted);
        assert_eq!(
            (adapted.bitmap.width, adapted.bitmap.height),
            (ADAPT_PX, ADAPT_PX)
        );
        assert_eq!(
            adapted.bitmap.bgra.len(),
            (ADAPT_PX * ADAPT_PX * 4) as usize
        );
        // luma 始终是 raw luma（结构体文档约定）。
        assert!((adapted.luma - raw.luma).abs() < 1e-6);
    }

    #[test]
    fn load_icon_bytes_rejects_non_png_empty_and_oversize() {
        assert!(load_icon_bytes(b"", false).unwrap_err().contains("empty"));
        assert!(load_icon_bytes(b"not a png at all", false)
            .unwrap_err()
            .contains("not a PNG"));
        // 有 PNG 签名但后面不是 PNG → decode_cover None → Err（不是 panic）。
        let mut bogus = K_PNG_SIGNATURE.to_vec();
        bogus.extend_from_slice(&[0u8; 32]);
        assert!(load_icon_bytes(&bogus, false).is_err());
        // 超过 256KB：在解码前就被拒。
        let too_big = vec![0u8; K_PLUGIN_ICON_MAX_BYTES + 1];
        assert!(load_icon_bytes(&too_big, false)
            .unwrap_err()
            .contains("too large"));
    }

    #[test]
    fn load_icon_bytes_rejects_1x1_png_before_decode_cover_panics() {
        // decode_cover 会在 side==1 的 clamp(1.0, 0.5) 处 panic；本模块必须在这之前 Err。
        let r = load_icon_bytes(MIN_PNG_1X1_WHITE, false);
        assert!(
            r.is_err(),
            "1x1 PNG must be rejected (not passed to decode_cover)"
        );
        assert!(r.unwrap_err().contains("too small"));
    }

    #[test]
    fn load_icon_bytes_rejects_zero_dimension_ihdr() {
        // 把 2×2 PNG 的 IHDR 宽高改成 0（CRC 不再有效也没关系：本模块在 WIC 之前按 IHDR 拒绝）。
        let mut zero = MIN_PNG_2X2_WHITE.to_vec();
        zero[16..24].fill(0);
        let err = load_icon_bytes(&zero, false).unwrap_err();
        assert!(err.contains("zero dimensions"), "unexpected error: {err}");
    }

    #[test]
    fn load_icon_file_rejects_missing_non_png_and_oversize() {
        // 不存在。
        let missing = temp_path("missing");
        assert!(load_icon_file(&missing, false).is_err());
        // 非 PNG 小文件。
        let nonpng = temp_path("nonpng");
        std::fs::write(&nonpng, b"hello").unwrap();
        let r = load_icon_file(&nonpng, false);
        let _ = std::fs::remove_file(&nonpng);
        assert!(r.unwrap_err().contains("not a PNG"));
        // 超过 256KB：metadata 阶段直接拒绝（不读入）。
        let big = temp_path("big");
        std::fs::write(&big, vec![0u8; K_PLUGIN_ICON_MAX_BYTES + 1]).unwrap();
        let r = load_icon_file(&big, false);
        let _ = std::fs::remove_file(&big);
        assert!(r.unwrap_err().contains("too large"));
    }

    #[test]
    fn load_icon_file_reads_valid_png() {
        let p = temp_path("valid");
        std::fs::write(&p, MIN_PNG_2X2_WHITE).unwrap();
        let r = load_icon_file(&p, false);
        let _ = std::fs::remove_file(&p);
        let icon = r.expect("valid 2x2 PNG file should load");
        assert_eq!((icon.bitmap.width, icon.bitmap.height), (2, 2));
        assert!(!icon.adapted);
    }
}
