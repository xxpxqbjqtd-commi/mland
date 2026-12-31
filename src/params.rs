//! island-v3/params/params.h 的逐项移植：液态玻璃「定稿参数」唯一注入点。
//!
//! 单位约定（与 params.h 顶部注释一致，别搞错）：
//!   CSS px ── × dpiScale ──▶ device px
//!   band / strength 是 CSS px，上传前乘 dpiScale；
//!   radius 的参考值也是 CSS px，但先按面板高比例换算再乘 dpiScale；
//!   其余材质标量（0..1 / 纯数 / 倍率）不乘 dpi。
//!
//! 比例模型：s = 当前面板高 / 参考面板高
//!   展开参考 780×250 → radius 55 / band 45 / strength 60
//!   收起参考 430×78  → radius 34 / band 31.5 / strength 42
//!   radius 额外夹到当前面板高的一半（否则 sdSquircle 半径大于半高，形状塌掉变透明）。

#![allow(dead_code)]

// ---------------------------------------------------------------- 定稿标量（材质）

/// 带宽 band：CSS px（参考面板 780×250 上的值）。
pub const K_BAND_CSS: f32 = 45.0;
/// 位移 strength：CSS px。60 = 带宽 45 × 1.33。
pub const K_STRENGTH_CSS: f32 = 60.0;
/// strength / band 的比例（用户在 1.33 / 1.7 里选了 1.33）。
pub const K_STRENGTH_RATIO: f32 = 1.33;
/// 圆角 radius：参考面板（780×250）上的 CSS px。
pub const K_RADIUS_CSS: f32 = 55.0;
/// 折射率 IOR。
pub const K_IOR: f32 = 1.5;
/// 倒角剖面指数 bevelPow，p=4 凸超椭圆。
pub const K_BEVEL_POW: f32 = 4.0;
/// 色散× ca：v0.26.19 起为三有效波长 Cauchy 色散的强度倍率（ca → 材料色散系数 D）。
pub const K_CA: f32 = 7.0;
/// v0.26.14（待发布）：色散的空间范围——只在外缘这一比例的倒角带内（逆向规格 aberrationBand/backdropBevel = 8.8/36）。
pub const K_DISP_BAND_RATIO: f32 = 8.8 / 36.0;
/// v0.26.21：按 iPadOS 27.3 真机实测标定的通道位移模型（取代 Cauchy 三波长 IOR）。
/// 强度映射 s=sqrt(clamp(ca,0,24)/13)：ca=13为实测标定参考→1；默认7→0.7338；24→1.3587，滑块全段有效。
pub const K_DISP_REF_CA: f32 = 13.0;
/// R 向内比例 a(L)=A0−A1·L：暗底0.034，白亮L=1→0.020（真机黑底R明显在内，白条饱和时R-G差反而较小）。
pub const K_DISP_R_IN_DARK: f32 = 0.034;
pub const K_DISP_R_IN_LIGHT_RELIEF: f32 = 0.014;
/// B 向外比例 b(L)=B0+B1·L：暗底0.004（≈G，真机黑底G/B峰同位），白亮L=1→0.090（真机白条蓝尾最长）。
pub const K_DISP_B_OUT_DARK: f32 = 0.004;
pub const K_DISP_B_OUT_LIGHT_GAIN: f32 = 0.086;
/// v0.26.21：大玻璃门控（物理px，uSize.y）。相册普通工具栏胶囊实测≤1–2/255，不参与明显色散。
/// 展开大面板341/474/948px→1；收起胶囊53px、宽扁控件105px→0；120..280px平滑过渡。
pub const K_DISP_FORM_MIN_H: f32 = 120.0;
pub const K_DISP_FORM_FULL_H: f32 = 280.0;
/// 垂直渐变指数 gradPow。
pub const K_GRAD_POW: f32 = 0.43;
/// 连续圆角 squircle 指数 n = 2^1.6 = 3.0314331330207964（苹果连续圆角）。
pub const K_SQUIRCLE: f32 = 3.031_433_133_020_796_4;

/// v0.20.0：与 `shader.hlsl` 的玻璃轮廓同源的超椭圆指数（文字层圆角裁剪必须与玻璃形状
/// 完全一致，不能只按圆角矩形裁）。`radius_dev` / `height_dev` 是 device px；
/// 当半径接近半高（胶囊/细线）时从 `n` 平滑过渡到 2（真胶囊），与 shader 的 capsule 混合一致。
pub fn glass_shape_n(radius_dev: f32, height_dev: f32, n: f32) -> f32 {
    let ratio = (radius_dev / (height_dev * 0.5).max(1.0)).clamp(0.0, 1.0);
    let t = ((ratio - 0.82) / (1.0 - 0.82)).clamp(0.0, 1.0);
    let capsule = t * t * (3.0 - 2.0 * t);
    n + (2.0 - n) * capsule
}

/// v0.26.14（待发布）：色散边缘遮罩（与 `shader.hlsl` 同式）：最外缘 = 1，向内按
/// `smoothstep(0, band × 8.8/36, depth)` 平滑衰减到 0；到带内界及其内侧（倒角带内深处/中心）恒为 0。
pub fn dispersion_edge_mask(depth: f32, band: f32) -> f32 {
    let edge = (band * K_DISP_BAND_RATIO).max(0.001);
    let x = (depth / edge).clamp(0.0, 1.0);
    1.0 - x * x * (3.0 - 2.0 * x)
}

/// v0.26.21：强度映射 `sqrt(clamp(ca,0,24)/13)`（shader 同式；shader 再乘 dispMask×formGate）。
/// ca=0→0（分支跳过）；ca13→1（实测标定参考）；默认ca7→0.7338；ca24→1.3587，滑块全段单调有效。
pub fn dispersion_strength(ca: f32) -> f32 {
    (ca.clamp(0.0, 24.0) / K_DISP_REF_CA).sqrt()
}

/// v0.26.21：实测标定的 R/G/B 通道采样位移倍率（相对几何 lensOffset；G恒1）。
/// `channel=0` 红：`1 − s(0.034−0.014L)`，只向内；`channel=1` 绿：1（基准，不额外采样）；
/// `channel=2` 蓝：`1 + s(0.004+0.086L)`，只向外。L=luma(sharp)∈[0,1]来自实际采到的背景。
/// ca13,L=0：R0.966 / G1 / B1.004（暗底红内、G/B几乎同位）；
/// ca13,L=1：R0.980 / G1 / B1.090（白条饱和：蓝尾明显更长，红内移收敛）。
/// ca=0：三路倍率=1（shader还跳过分支→严格单次采样）。纯色背景三路同色→无论倍率都同色，无彩边。
pub fn dispersion_channel_weight(channel: u8, ca: f32, luma: f32) -> f32 {
    let s = dispersion_strength(ca);
    let l = luma.clamp(0.0, 1.0);
    match channel {
        0 => 1.0 - s * (K_DISP_R_IN_DARK - K_DISP_R_IN_LIGHT_RELIEF * l),
        2 => 1.0 + s * (K_DISP_B_OUT_DARK + K_DISP_B_OUT_LIGHT_GAIN * l),
        _ => 1.0,
    }
}

/// v0.26.21：大玻璃门控（与 shader.hlsl `smoothstep(120.0, 280.0, uSize.y)` 同式）。
pub fn dispersion_form_gate(height_dev: f32) -> f32 {
    let t = ((height_dev - K_DISP_FORM_MIN_H) / (K_DISP_FORM_FULL_H - K_DISP_FORM_MIN_H))
        .clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
/// 边缘高光 rim。
pub const K_RIM: f32 = 0.2;
/// uRefract：1 = 在倒角处弯折背景。
pub const K_REFRACT: f32 = 1.0;
/// uMaterialize：1 = 完整材质。
pub const K_MATERIALIZE: f32 = 1.0;
/// uRimSpread = 1.3（当前着色器只声明、未参与计算，但必须与定稿一致）。
pub const K_RIM_SPREAD: f32 = 1.3;

// ---------------------------------------------------------------- 色调（通透 = 定稿）

/// 「通透」= light pane：uTint = 0、uLight = 1。
pub const K_TINT_CLEAR: f32 = 0.0;
pub const K_LIGHT_CLEAR: f32 = 1.0;
/// 「深色玻璃」备选：uTint = 1.05、uLight = 0。
pub const K_TINT_DARK: f32 = 1.05;
pub const K_LIGHT_DARK: f32 = 0.0;

// ---------------------------------------------------------------- 参考几何

pub const K_REF_PANEL_W: f32 = 780.0;
pub const K_REF_PANEL_H: f32 = 250.0;
pub const K_REF_PANEL_RADIUS: f32 = 55.0;
pub const K_REF_PANEL_BAND: f32 = 45.0;
pub const K_REF_PANEL_STRENGTH: f32 = 60.0;

pub const K_REF_PILL_W: f32 = 430.0;
pub const K_REF_PILL_H: f32 = 78.0;
pub const K_REF_PILL_RADIUS: f32 = 34.0;
pub const K_REF_PILL_BAND: f32 = 31.5;
pub const K_REF_PILL_STRENGTH: f32 = 42.0;

/// 30 帧：预览页定稿值。它是抓屏/渲染节流，不是材质参数、不进 uniform。
pub const K_FRAME_RATE: i32 = 30;

// ---------------------------------------------------------------- 结构体

/// 与 main.cpp FrameConstants 的材质字段一一对应（帧/几何字段由渲染器每帧自己填）。
///
/// 注意：这里用 GlassUniforms 作为"含 radius/band/strength 的完整材质档"，
/// 与 params.h 中同名的 GlassUniforms 一致；渲染时另按 spring 进度插值。
#[derive(Clone, Copy, Debug, Default)]
pub struct GlassUniforms {
    pub radius: f32,
    pub band: f32,
    pub strength: f32,
    pub tint: f32,
    pub grad_pow: f32,
    pub n: f32,
    pub ca: f32,
    pub ior: f32,
    pub bevel_pow: f32,
    pub rim: f32,
    pub light: f32,
    pub refract: f32,
    pub materialize: f32,
    pub rim_spread: f32,
}

/// 材质标量（不随面板尺寸变的部分）。
pub fn make_base_uniforms(light_tone: bool) -> GlassUniforms {
    GlassUniforms {
        radius: 0.0,
        band: 0.0,
        strength: 0.0,
        tint: if light_tone { K_TINT_CLEAR } else { K_TINT_DARK },
        grad_pow: K_GRAD_POW,
        n: K_SQUIRCLE,
        ca: K_CA,
        ior: K_IOR,
        bevel_pow: K_BEVEL_POW,
        rim: K_RIM,
        light: if light_tone { K_LIGHT_CLEAR } else { K_LIGHT_DARK },
        refract: K_REFRACT,
        materialize: K_MATERIALIZE,
        rim_spread: K_RIM_SPREAD,
    }
}

/// 展开态：按「当前展开面板高 / 参考面板高」等比缩放，radius 夹到半高，最后 ×dpiScale。
pub fn make_expanded_for(panel_height_css: f32, dpi_scale: f32) -> GlassUniforms {
    let mut u = make_base_uniforms(true);
    let s = if K_REF_PANEL_H > 0.0 { panel_height_css / K_REF_PANEL_H } else { 1.0 };
    let mut radius_css = K_REF_PANEL_RADIUS * s;
    let max_css = panel_height_css * 0.5;
    if radius_css > max_css {
        radius_css = max_css;
    }
    u.radius = radius_css * dpi_scale;
    u.band = K_REF_PANEL_BAND * s * dpi_scale;
    u.strength = K_REF_PANEL_STRENGTH * s * dpi_scale;
    u
}

/// 收起态：按「当前胶囊高 / 参考胶囊高」等比缩放，radius 夹到半高。
pub fn make_pill_for(pill_height_css: f32, dpi_scale: f32) -> GlassUniforms {
    let mut u = make_base_uniforms(true);
    let s = if K_REF_PILL_H > 0.0 { pill_height_css / K_REF_PILL_H } else { 1.0 };
    let mut radius_css = K_REF_PILL_RADIUS * s;
    let max_css = pill_height_css * 0.5;
    if radius_css > max_css {
        radius_css = max_css;
    }
    u.radius = radius_css * dpi_scale;
    u.band = K_REF_PILL_BAND * s * dpi_scale;
    u.strength = K_REF_PILL_STRENGTH * s * dpi_scale;
    u
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanded_reference_values() {
        // --size 780x250 --scale 1 --expanded 必须打印 55 / 45 / 60。
        let u = make_expanded_for(250.0, 1.0);
        assert!((u.radius - 55.0).abs() < 1e-4);
        assert!((u.band - 45.0).abs() < 1e-4);
        assert!((u.strength - 60.0).abs() < 1e-4);
        assert_eq!(u.light, 1.0);
        assert!((u.rim_spread - 1.3).abs() < 1e-6);
    }

    #[test]
    fn pill_reference_values() {
        let u = make_pill_for(78.0, 1.0);
        assert!((u.radius - 34.0).abs() < 1e-4);
        assert!((u.band - 31.5).abs() < 1e-4);
        assert!((u.strength - 42.0).abs() < 1e-4);
    }

    #[test]
      fn radius_scales_with_panel_height() {
        // 默认展开高 320 CSS、150% 缩放：s=1.28 → device radius 105.6 / band 86.4 / strength 115.2
        let u = make_expanded_for(320.0, 1.5);
        assert!((u.radius - 105.6).abs() < 1e-3);
        assert!((u.band - 86.4).abs() < 1e-3);
        assert!((u.strength - 115.2).abs() < 1e-3);
        // 极扁面板：radius 仍按比例缩小（55 × 20/250 = 4.4，低于半高 → 不触发夹取）。
        let u = make_expanded_for(20.0, 1.0);
        assert!((u.radius - 4.4).abs() < 1e-4);
        assert!((u.band - 3.6).abs() < 1e-4);
          assert!((u.strength - 4.8).abs() < 1e-4);
      }

      #[test]
      fn glass_shape_n_matches_capsule_blend() {
          // 普通面板（r / halfH < 0.82）→ 保持 n（squircle）；半径≈半高 → 过渡到 2（真胶囊）。
          assert!((glass_shape_n(40.0, 320.0, K_SQUIRCLE) - K_SQUIRCLE).abs() < 1e-6);
          assert!((glass_shape_n(160.0, 320.0, K_SQUIRCLE) - 2.0).abs() < 1e-6);
          // 过渡中点（ratio=0.91）→ smoothstep 0.5 → n 与 2 的中点。
          let mid = glass_shape_n(0.91 * 160.0, 320.0, K_SQUIRCLE);
          assert!((mid - (K_SQUIRCLE + 2.0) * 0.5).abs() < 1e-3, "mid={mid}");
          // 半径被夹到 [0,1]（无 NaN）；0 半径 → n。
          assert!((glass_shape_n(0.0, 0.0, K_SQUIRCLE) - K_SQUIRCLE).abs() < 1e-6);
      }

      /// v0.26.14（待发布）：色散只在外缘窄条带（8.8/36 ≈ 24.4% 倒角带）；边缘最强 → 平滑衰减 → 带内恒 0。
      #[test]
      fn dispersion_only_in_thin_rim_band() {
          assert!((K_DISP_BAND_RATIO - 8.8 / 36.0).abs() < 1e-7);
          // 展开 227 CSS @1.5×：uBand=62.65 px → 外缘条带约 15.3 px（10.2 DIP）
          let band = 62.65_f32;
          let edge = band * K_DISP_BAND_RATIO;
          assert!((edge - 15.31).abs() < 0.05, "expanded edge band={edge}");
          assert_eq!(dispersion_edge_mask(0.0, band), 1.0, "最外缘最强");
          let half = dispersion_edge_mask(edge * 0.5, band);
          assert!((half - 0.5).abs() < 1e-4, "条带中点 0.5；mid={half}");
          assert!(dispersion_edge_mask(edge * 0.25, band) > 0.8, "靠外仍强");
          assert!(dispersion_edge_mask(edge * 0.75, band) < 0.2, "靠内很弱");
          assert_eq!(dispersion_edge_mask(edge, band), 0.0, "条带内界为 0");
          assert_eq!(dispersion_edge_mask(edge * 2.0, band), 0.0, "更内侧（倒角带深处/中心）无色散");
          assert_eq!(dispersion_edge_mask(30.0, band), 0.0, "旧版此时仍有色散；新版恒 0");
          let mut prev = 1.0_f32;
          for i in 1..=200 {
              let d = edge * i as f32 / 200.0;
              let m = dispersion_edge_mask(d, band);
              assert!(m <= prev + 1e-6, "mask 单调递减 d={d} m={m}");
              prev = m;
          }
          // 收起胶囊（35 CSS @1.5×：uBand=21.67 px）→ 条带约 5.3 px
          let pill_edge = 21.67_f32 * K_DISP_BAND_RATIO;
          assert!((pill_edge - 5.297).abs() < 0.05, "pill edge band={pill_edge}");
          // band=0 不能 NaN
          assert!(dispersion_edge_mask(1.0, 0.0).is_finite());
      }

      /// v0.26.21：实测标定的通道位移权重+大玻璃门控（取代 v26.19/20 的 Cauchy 蓝主导单点模型）。
      /// 黑底：R在内且>弱蓝外出；白亮：B外移显著增大；G恒基准；ca0恒等；胶囊/小控件无采样；镜像shader。
      #[test]
      fn dispersion_weights_follow_ipad_measurements() {
          // 强度映射：ca13为实测标定参考，默认7较弱但非0，24更强（无20–24死区）。
          assert!((dispersion_strength(13.0) - 1.0).abs() < 1e-6);
          assert!((dispersion_strength(7.0) - 0.73379939).abs() < 1e-6);
          assert!((dispersion_strength(24.0) - 1.35873244).abs() < 1e-6);
          assert_eq!(dispersion_strength(0.0), 0.0);
          assert_eq!(dispersion_strength(-5.0), 0.0);
          assert!(dispersion_strength(24.0) > dispersion_strength(20.0));
          assert!(dispersion_strength(20.0) > dispersion_strength(13.0));
          // G恒为基准；R只向内(<1)；B只向外(>1)。
          for l in [0.0_f32, 0.5, 1.0] {
              assert_eq!(dispersion_channel_weight(1, 13.0, l), 1.0, "G=基准");
          }
          let rd = dispersion_channel_weight(0, 13.0, 0.0);
          let bd = dispersion_channel_weight(2, 13.0, 0.0);
          let rb = dispersion_channel_weight(0, 13.0, 1.0);
          let bb = dispersion_channel_weight(2, 13.0, 1.0);
          assert!((rd - 0.966).abs() < 1e-6, "ca13暗底R={rd}");
          assert!((bd - 1.004).abs() < 1e-6, "ca13暗底B={bd}");
          assert!((rb - 0.980).abs() < 1e-6, "ca13亮底R={rb}");
          assert!((bb - 1.090).abs() < 1e-6, "ca13亮底B={bb}");
          // 实测结构：黑底红内移远大于弱蓝外移；白亮时蓝外尾压过红内移；亮时红内移反而收敛。
          assert!((1.0 - rd) > (bd - 1.0), "暗底 R向内 > B向外（黑底G≈B）");
          assert!((1.0 - rd) > 8.0 * (bd - 1.0));
          assert!((bb - 1.0) > (1.0 - rb), "白亮 B长尾主导");
          assert!(rb > rd, "亮时红内移收敛");
          assert!(bb > bd + 0.08, "亮蓝尾显著增强");
          // L夹到[0,1]（来自实际采到的sharp亮度，不来自坐标）。
          for ch in [0u8, 2] {
              assert_eq!(dispersion_channel_weight(ch, 13.0, -1.0), dispersion_channel_weight(ch, 13.0, 0.0));
              assert_eq!(dispersion_channel_weight(ch, 13.0, 2.0), dispersion_channel_weight(ch, 13.0, 1.0));
          }
          // ca=0/负：三通道倍率恒等1；纯色任何L三路仍同色。
          for ch in 0..=2 {
              for l in [0.0_f32, 0.5, 1.0] {
                  assert_eq!(dispersion_channel_weight(ch, 0.0, l), 1.0, "ca0恒等");
                  assert_eq!(dispersion_channel_weight(ch, -5.0, l), 1.0, "负ca恒等");
              }
          }
          // 默认7较弱（仍有效）；24更强但只作手动上限；滑块全段单调。
          let r7 = dispersion_channel_weight(0, 7.0, 0.0);
          let b7 = dispersion_channel_weight(2, 7.0, 0.0);
          let r24 = dispersion_channel_weight(0, 24.0, 0.0);
          let b24 = dispersion_channel_weight(2, 24.0, 0.0);
          assert!((r7 - 0.97505082).abs() < 1e-5 && (b7 - 1.00293520).abs() < 1e-5);
          assert!((r24 - 0.95380310).abs() < 1e-5 && (b24 - 1.00543493).abs() < 1e-5);
          assert!(r7 > rd && rd > r24, "越强红内移越多");
          assert!(b7 < bd && bd < b24, "越强蓝外移越多");
          assert!((dispersion_channel_weight(2, 24.0, 1.0) - 1.12228592).abs() < 1e-5);
          // 大玻璃门控：实测普通工具栏胶囊近中性→小玻璃0；展开大面板全量；单调平滑。
          assert_eq!(dispersion_form_gate(53.0), 0.0, "收起胶囊53px无采样");
          assert_eq!(dispersion_form_gate(105.0), 0.0, "宽扁控件105px无采样");
          assert_eq!(dispersion_form_gate(119.0), 0.0);
          assert_eq!(dispersion_form_gate(0.0), 0.0);
          assert_eq!(dispersion_form_gate(-10.0), 0.0);
          let mid = dispersion_form_gate(200.0);
          assert!((mid - 0.5).abs() < 1e-6, "mid={mid}");
          assert_eq!(dispersion_form_gate(280.0), 1.0);
          assert_eq!(dispersion_form_gate(341.0), 1.0, "展开高341px全量");
          assert_eq!(dispersion_form_gate(474.0), 1.0);
          assert_eq!(dispersion_form_gate(948.0), 1.0);
          let mut prev = 0.0_f32;
          for i in 0..=400 {
              let g = dispersion_form_gate(i as f32);
              assert!(g >= prev - 1e-7, "gate 单调 h={i}");
              prev = g;
          }
          // shader.hlsl 源串镜像（防单边改）；模型全来自背景采样，无硬编码色相/加色。
          let src = include_str!("shader.hlsl");
          assert!(src.contains("uBand * 0.24444444"), "条带比例8.8/36不变");
          assert!(src.contains("float gain = clamp(uCa, 0.0, 24.0);"), "ca夹0..24");
          assert!(src.contains("float formGate = smoothstep(120.0, 280.0, uSize.y);"), "大玻璃门控");
          assert!(src.contains("if (gain > 0.001 && dispMask > 0.001 && formGate > 0.001 && dot(lensOffset, lensOffset) > 1e-12) {"), "小玻璃/ca0/遮罩外必须单采样");
          assert!(src.contains("float s = sqrt(gain / 13.0) * dispMask * formGate;"), "强度sqrt映射×mask×gate");
          assert!(src.contains("float lum = saturate(dot(sharp, float3(0.2126, 0.7152, 0.0722)));"), "L来自实采中心亮度");
          assert!(src.contains("float rIn = 0.034 - 0.014 * lum;"), "R内移随L减小");
          assert!(src.contains("float bOut = 0.004 + 0.086 * lum;"), "B外移随L增大");
          assert!(src.contains("float2 offR = lensOffset * (1.0 - s * rIn);"), "R取内移真实样本");
          assert!(src.contains("float2 offB = lensOffset * (1.0 + s * bOut);"), "B取外移真实样本");
          assert!(src.contains("float3 sR = SampleGlass(uvBlur + offR);"), "R采样");
          assert!(src.contains("float3 sB = SampleGlass(uvBlur + offB);"), "B采样");
          assert!(src.contains("sharp = float3(sR.r, sharp.g, sB.b);"), "R/G/B来自各自采样，G基准");
          assert!(!src.contains("dispD") && !src.contains("thRr") && !src.contains("invG2"), "旧Cauchy块已移除");
          assert!(!src.contains("sheenAmt") && !src.contains("sheenBand") && !src.contains("K_DISP_SHEEN"), "v26.18 sheen彻底移除");
          assert!(!src.contains("236.0") && !src.contains("gain * 0.022"), "无按坐标色相");
          assert!(!src.contains("gain * 0.0042") && !src.contains("gain * 0.028"), "旧扇开公式不在");
      }
  }
