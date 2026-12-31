//! v0.11.5 液态玻璃滑块头：**超椭圆（岛式连续圆角，n=2.1 两头圆）+ 纯扁平蓝槽 + 真实背景采样 + Snell 折射 + 方向光**。
//!
//! 用户口径（v0.11.4 覆盖 v0.11.2/0.11.3）：
//! 1. 滑块头 36×22 DIP、按下 1.5×（54×33，OutBack 170/180ms）；**形状 = 岛式圆角超椭圆**：
//!    `r=THUMB_R=11`、`n=SQUIRCLE_N=2.1`（v0.11.5 按参考图实测轮廓回调；平顶/平底 14 DIP + 超椭圆端头，C2 接平边），
//!    两头圆：45° 半径 14.87 DIP≈胶囊 14.77、肩部 13.62≈胶囊 13.32（旧 n=3.0314 为 15.34/15.49 偏方）；不再用 `sd_rounded_rect` 画头；
//! 2. **静止 = 白色磨砂玻璃**（真实背景模糊 7 DIP + 白覆层主体 0.992 + 最外 1–1.5 DIP 0.86 极轻透色 +
//!    底部微降 #F3F4F6 + 底/右下暗发丝 + 轻投影；中线近纯白 1.000、中心≥250、不显蓝轨）；
//! 3. **按下 = 玻璃气泡**：真实背景（DIB 回读）→ 半分辨率 5-tap 模糊 `7*(1−press)` → Snell/bevel lens（IOR 1.5，
//!    BEVEL_BAND=10×press，REACH=13.8 → 峰值≈13.7 DIP）+ 7 采样色散 ×0.22 → 暗/浅玻璃体（dark 压暗 44% 内部≈行底；
//!    light 不压黑）→ 方向光（岛 lightDir：受光侧亮弧加权 + spec 小高光 + fresnel 边光；暗弧保留；不做整圈 contour）→
//!    局部发丝弧（亮 48.3% / 暗 35.8% / gap 10%；σ press 0.52、rest 0.42）→ 投影（dark 3/4.5/0.22；light 3.5/6.5/0.22）；
//!    rest↔pressed 前 30% press 内白→玻璃；无整圈白边/无青粉环/无外扩 glow；
//! 4. **蓝色槽纯扁平**（v0.11.4）：填充 = 单一 `#0091FF`（参考图中心实测 (0,145,255)），无三停渐变/无顶内高光/
//!    无蓝色内高光/无描边/无内阴影/无发光；圆头端保留（填充=轨道圆角矩形，终点=头中心）；解析 `background_at`
//!    与真实 DIB 同步；轨道仍深灰胶囊（底色 + 极轻顶/底内阴影，无外扩光）；
//! 5. 行程内缩 20 DIP、填充终点=头中心；`value_from_x`/命中/落盘/`row_fit`/缓存 key（含 bg 哈希）不变；
//! 6. 高 DPI（dpi≥2.5，如 300%）大位图启用**行分带并行**（std::thread::scope，≤4 线程；每像素独立、结果逐字节
//!    确定）；150% 小位图走单线程；无降采样/无降质量。模糊/网格/哈希均确定性。
//!
//! 纯函数模块（无 Win32 依赖）：squircle SDF/法线/折射/色散/发丝弧/合成/缓存 key 全部可单测。

/// 轨道高度（DIP；v0.11.0 由 4 → 6，对齐 feiyu）。
pub(crate) const TRACK_H: f32 = 6.0;
/// 滑块头尺寸（DIP）：36×22（v0.11.2 由 40×24 缩到 90%）；超椭圆角半径 r = THUMB_R = 11（=半高）。
pub(crate) const THUMB_W: f32 = 36.0;
pub(crate) const THUMB_H: f32 = 22.0;
pub(crate) const THUMB_R: f32 = 11.0;
/// v0.11.5：岛式圆角超椭圆指数。参考图1 白头实测归一化轮廓（a=55,b=35.5）拟合：参考≈胶囊态（r45/半对角 0.713）；
/// 岛式（r=11=半高，平顶/平底 14 DIP + 超椭圆端头）拟合最贴参考的 **n=2.1**（RMS 0.0257；胶囊 0.0238；v0.11.4 旧 n=3.0314 0.0585），
/// 45° 半径 14.87 DIP、肩部 x@y=9=13.62（胶囊 13.32 / 旧 15.49）→ 两头圆、不方；n=2 即胶囊。
/// （岛面板 K_SQUIRCLE=3.0314 为面板连续圆角；滑块头按参考 profile 回调到 2.1。）
pub(crate) const SQUIRCLE_N: f32 = 2.1;
/// 行程内缩（DIP）：thumb 中心 = tx + INSET + (tw − 2*INSET) * t；v0.11.2 = **20 DIP**。
/// t=0 → 中心 tx+20（静止胶囊 433..469）、t=1 → 中心 tx+tw−20（533..569，轨道 431..571）；
/// 按下 54 宽（半宽 27）→ 424..478 / 524..578：左不压最长描述（416，余 8）、右不压值槽（最宽值 ≥580，余 2）。
pub(crate) const THUMB_INSET: f32 = 20.0;
/// 按压缩放增量：`scale = 1 + PRESS_SCALE * press`（press=1 → 1.5×：36×22 → 54×33）。
pub(crate) const PRESS_SCALE: f32 = 0.5;
/// v0.11.3 Snell/bevel lens（移植岛 `shader.hlsl` 的 bevel/thinShift 思路：`uIor=1.5`、`bevelPow=4`；形状系数按参考 profile 拟合 n=2.1）：
/// `bevel = clamp(depth/BAND)`；`bf=(1−(1−bx)^p)^(1/p)`；`bdf=(1−bx)^(p−1)/bf^(p−1)`；
/// `thS=atan(bdf)`；`thR=asin(sin(thS)/IOR)`；`fresnelBevel=0.04+0.96(1−cos thS)^5`；
/// `thinShift=REACH·2.844·bf·tan(thS−thR)·(1−fresnelBevel)`；位移 = −nrm·thinShift·press。
/// 岛面板 reach=uStrength=60 / band=45 DIP；滑块头仅 54×33 → 按「峰值位移 ≈14 DIP」标定 REACH；
/// v0.11.4 超椭圆角更饱满，REACH 14.2→**13.8**（峰值≈13.7 DIP，略收防角部过弯）。
pub(crate) const BEVEL_BAND: f32 = 10.0;
pub(crate) const SNELL_IOR: f32 = 1.5;
pub(crate) const SNELL_BEVEL_POW: f32 = 4.0;
pub(crate) const SNELL_REACH: f32 = 13.8;
/// 色散强度系数（v0.11.3）：7 采样 R/G/B 分离量按此缩放；真实背景 + Snell 边缘强位移下，
/// 0.55 会在左上/左下出现黄绿/蓝紫彩带（彩虹环观感）；降到 0.22 → 仅边缘细蓝紫/青边，参考图2 的克制彩边。
pub(crate) const DISPERSION_SCALE: f32 = 0.22;
/// v0.11.4 Apple 风味微调：发丝线宽 σ（press 0.52 → FWHM≈0.87 DIP；rest 0.42 → ≈0.70 DIP）；
/// 亮/暗弧 ramp 幅度（0.70/0.66）；方向光 spec 0.34 / fresnel 0.26；BAND 10 保持。
pub(crate) const HAIR_SIGMA_PRESS: f32 = 0.52;
pub(crate) const HAIR_SIGMA_REST: f32 = 0.42;
pub(crate) const ARC_BRIGHT_AMP: f32 = 0.70;
pub(crate) const ARC_DARK_AMP: f32 = 0.66;
pub(crate) const SPEC_AMP: f32 = 0.34;
pub(crate) const FRESNEL_AMP: f32 = 0.26;
/// v0.11.4：高 DPI 并行阈值（dpi ≥ 2.5 且位图面积 ≥ 8000 px → ≤4 线程行分带；150% 全走单线程）。
pub(crate) const PAR_MIN_DPI: f32 = 2.5;
pub(crate) const PAR_MIN_PIXELS: usize = 8_000;
pub(crate) const PAR_MAX_THREADS: usize = 4;
/// 轨道底色：`#787880`，暗色 36% / 浅色 32%（"rgba(120,120,128,.36) 等效"）。
pub(crate) const TRACK_RGB: [f32; 3] = [120.0 / 255.0, 120.0 / 255.0, 128.0 / 255.0];
/// v0.11.4：填充 = 纯扁平单一蓝 `#0091FF`（参考图2 填充中心实测 (0,145,255)；feiyu accent；无渐变/无高光/无描边）。
pub(crate) const FILL_RGB: [f32; 3] = [0.0, 145.0 / 255.0, 1.0];
/// 静止白胶囊：底色纯白（1.0），底部 25% 微降到 `#F3F4F6`（让顶部读作微高光；纯白上无法再叠更亮）。
pub(crate) const REST_BOTTOM: [f32; 3] = [0xF3 as f32 / 255.0, 0xF4 as f32 / 255.0, 0xF6 as f32 / 255.0];
/// 投影强度 / σ（DIP）/ 下移（DIP）：静止轻投影；按下加深加大。
pub(crate) const REST_SHADOW_DARK: f32 = 0.14;
pub(crate) const REST_SHADOW_LIGHT: f32 = 0.20;
/// v0.11.2 调整：投影收紧（参考图2 深色阴影很轻且紧）——dark 按下 offset 3 / σ4.5 / α0.22；
/// light 略收（offset 3.5 / σ6.5 / α0.22）；静止仍 3 / 3.5。
pub(crate) const PRESS_SHADOW_DARK: f32 = 0.22;
pub(crate) const PRESS_SHADOW_LIGHT: f32 = 0.22;
pub(crate) const SHADOW_SIGMA_REST: f32 = 3.5;
pub(crate) const SHADOW_SIGMA_PRESS_DARK: f32 = 4.5;
pub(crate) const SHADOW_SIGMA_PRESS_LIGHT: f32 = 6.5;
pub(crate) const SHADOW_OFF_REST: f32 = 3.0;
pub(crate) const SHADOW_OFF_PRESS_DARK: f32 = 3.0;
pub(crate) const SHADOW_OFF_PRESS_LIGHT: f32 = 3.5;

// ---------------------------------------------------------------- 基础数学

/// 圆角矩形 SDF（feiyu shader `sdRoundedRect`；`half` = 半宽/半高，`radius` = 圆角）。
pub(crate) fn sd_rounded_rect(coord: (f32, f32), half: (f32, f32), radius: f32) -> f32 {
    let cx = coord.0.abs() - (half.0 - radius);
    let cy = coord.1.abs() - (half.1 - radius);
    let outside = (cx.max(0.0).powi(2) + cy.max(0.0).powi(2)).sqrt() - radius;
    let inside = cx.max(cy).min(0.0);
    outside + inside
}

/// 圆角矩形 SDF 梯度（feiyu `gradSdRoundedRect`；返回指向外侧的单位向量）。
/// v0.11.4 起仅用于轨道/填充（胶囊）与单测；滑块头改用 [`grad_sd_squircle`]。
#[cfg(test)]
pub(crate) fn grad_sd_rounded_rect(coord: (f32, f32), half: (f32, f32), radius: f32) -> (f32, f32) {
    let sx = if coord.0 >= 0.0 { 1.0 } else { -1.0 };
    let sy = if coord.1 >= 0.0 { 1.0 } else { -1.0 };
    let ax = coord.0.abs() - (half.0 - radius);
    let ay = coord.1.abs() - (half.1 - radius);
    if ax >= 0.0 || ay >= 0.0 {
        let gx = ax.max(0.0) + 1e-6;
        let gy = ay.max(0.0) + 1e-6;
        let len = (gx * gx + gy * gy).sqrt();
        (sx * gx / len, sy * gy / len)
    } else {
        // 直边区域：x 方向 or y 方向（与 shader 的 step 等价）。
        let gx = if ax >= ay { 1.0 } else { 0.0 };
        (sx * gx, sy * (1.0 - gx))
    }
}

/// v0.11.5：超椭圆幂函数 LUT（n=2.1；`q^2.1` 与 `x^(1/2.1)`）——角区每像素 3 次 powf → 3 次查表+插值。
/// q 表：0..4 步长 0.02（201 点）+ 4..20 步长 0.1（160 点）共 361 点；和表：0..840 步长 2（421 点）；越界回退 powf。
/// 精度：边界/角区 SDF 误差 <0.02 DIP（单测 `perf_optimizations_are_visually_equivalent` 断言 <0.06）。
struct Pow21Tables {
    q: [f32; 361],
    n: [f32; 421],
}

fn pow21_tables() -> &'static Pow21Tables {
    static T: std::sync::OnceLock<Pow21Tables> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut q = [0.0f32; 361];
        for (i, v) in q.iter_mut().enumerate() {
            let x = if i <= 200 { i as f32 * 0.02 } else { 4.0 + (i - 200) as f32 * 0.1 };
            *v = x.powf(2.1);
        }
        let mut n = [0.0f32; 421];
        for (i, v) in n.iter_mut().enumerate() {
            *v = (i as f32 * 2.0).powf(1.0 / 2.1);
        }
        Pow21Tables { q, n }
    })
}

#[inline]
fn q_pow21(t: &Pow21Tables, q: f32) -> f32 {
    if q <= 0.0 {
        return 0.0;
    }
    if q >= 20.0 {
        return q.powf(2.1);
    }
    if q < 4.0 {
        let f = q / 0.02;
        let i = (f.floor() as usize).min(199);
        let d = f - i as f32;
        t.q[i] + (t.q[i + 1] - t.q[i]) * d
    } else {
        let f = (q - 4.0) / 0.1;
        let i = (f.floor() as usize).min(159);
        let d = f - i as f32;
        let (a, b) = (t.q[200 + i], t.q[201 + i]);
        a + (b - a) * d
    }
}

#[inline]
fn sum_pow_inv21(t: &Pow21Tables, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 840.0 {
        return x.powf(1.0 / 2.1);
    }
    let f = x * 0.5;
    let i = (f.floor() as usize).min(419);
    let d = f - i as f32;
    t.n[i] + (t.n[i + 1] - t.n[i]) * d
}

/// v0.11.5：岛式圆角超椭圆 SDF（连续圆角；`r ≤ min(hx,hy)`）+ 解析外法线。
///
/// 公式（岛 `sdSquircle` 的圆角超椭圆形式；滑块头 `n=SQUIRCLE_N=2.1`、`r=11`）：`q = |p| − (half − r)`；
/// - 平边：`qx≤0` → 顶/底 `d=qy−r`，法线 `(0,±1)`；`qy≤0` → 端 `d=qx−r`，法线 `(±1,0)`；
/// - 角区（`qx>0 && qy>0`）：`norm=(qx^n+qy^n)^(1/n)`，`raw=norm−r`；
///   `∇norm=(qx^{n−1}/norm^{n−1}, qy^{n−1}/norm^{n−1})`，`gmag=|∇norm|`；
///   **距离归一化** `d=raw/gmag`（补回 p-norm 梯度模，AA/bevel/深度更准）；**法线** `=(sx·gx/gmag, sy·gy/gmag)`。
/// 返回 `(d, nrm)`：`d` 单位 DIP、内部为负、边界 0；`nrm` 单位向外（中心退化处 `(0,0)`）。
/// 与平边 C2 连续（超椭圆在轴点曲率 0）；`r=half.y` 时顶/底平边 2*(hx−hy)、端头为完整超椭圆四分之一。
pub(crate) fn squircle_sd_grad(coord: (f32, f32), half: (f32, f32), r: f32, n: f32) -> (f32, (f32, f32)) {
    let r = r.clamp(0.0, half.0.min(half.1).max(0.0));
    let n = n.max(2.0);
    let sx = if coord.0 >= 0.0 { 1.0 } else { -1.0 };
    let sy = if coord.1 >= 0.0 { 1.0 } else { -1.0 };
    let qx = coord.0.abs() - (half.0 - r);
    let qy = coord.1.abs() - (half.1 - r);
    if qx <= 0.0 && qy <= 0.0 {
        let d = qx.max(qy) - r;
        let nrm = if coord.0 * coord.0 + coord.1 * coord.1 < 1e-12 {
            (0.0, 0.0)
        } else if qx > qy {
            (sx, 0.0)
        } else {
            (0.0, sy)
        };
        return (d, nrm);
    }
    if qx <= 0.0 {
        return (qy - r, (0.0, sy));
    }
    if qy <= 0.0 {
        return (qx - r, (sx, 0.0));
    }
    // v0.11.5：n=2.1 通用公式（角区 3 次幂 → LUT 查表；n=2 退化为胶囊）。
    // 非 2.1 的 n（单测/扩展）走精确 powf；渲染只传 SQUIRCLE_N=2.1。
    let (qxn, qyn, norm) = if (n - 2.1).abs() < 1e-4 {
        let t = pow21_tables();
        let qxn = q_pow21(t, qx);
        let qyn = q_pow21(t, qy);
        (qxn, qyn, sum_pow_inv21(t, qxn + qyn))
    } else {
        let qxn = qx.powf(n);
        let qyn = qy.powf(n);
        (qxn, qyn, (qxn + qyn).powf(1.0 / n))
    };
    let rsum = qxn + qyn;
    let np = (rsum / norm).max(1e-9);
    let (gx, gy) = ((qxn / qx) / np, (qyn / qy) / np);
    let gmag = (gx * gx + gy * gy).sqrt().max(0.5);
    let d = (norm - r) / gmag;
    (d, (sx * gx / gmag, sy * gy / gmag))
}

/// 岛式圆角超椭圆 SDF（见 [`squircle_sd_grad`]）。
#[cfg(test)]
pub(crate) fn sd_squircle(coord: (f32, f32), half: (f32, f32), r: f32, n: f32) -> f32 {
    squircle_sd_grad(coord, half, r, n).0
}

/// 投影/内阴影用的**胶囊（n=2）廉价 SDF**（纯 sqrt，免 powf）：n=2.1 超椭圆与胶囊在角部只差 ≈0.2–0.6 DIP，
/// 仅用于柔和阴影的 σ 衰减（阴影 alpha 差单测断言 <0.06）；主 SDF/轮廓/bevel/发丝/方向光仍用精确 `squircle_sd_grad`。
pub(crate) fn sd_squircle_shadow(coord: (f32, f32), half: (f32, f32), r: f32) -> f32 {
    let r = r.clamp(0.0, half.0.min(half.1).max(0.0));
    let qx = coord.0.abs() - (half.0 - r);
    let qy = coord.1.abs() - (half.1 - r);
    if qx <= 0.0 && qy <= 0.0 {
        return qx.max(qy) - r;
    }
    if qx <= 0.0 {
        return qy - r;
    }
    if qy <= 0.0 {
        return qx - r;
    }
    (qx * qx + qy * qy).sqrt() - r
}

/// 岛式圆角超椭圆外法线（单位、向外；见 [`squircle_sd_grad`]）。
#[cfg(test)]
pub(crate) fn grad_sd_squircle(coord: (f32, f32), half: (f32, f32), r: f32, n: f32) -> (f32, f32) {
    squircle_sd_grad(coord, half, r, n).1
}

/// 滑块头中心 x（DIP）：轨道内缩 22 DIP（见 [`THUMB_INSET`]）。
pub(crate) fn thumb_center_x(track_x: f32, track_w: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    track_x + THUMB_INSET + (track_w - 2.0 * THUMB_INSET).max(0.0) * t
}

/// 按压缓动：ease-out-back（轻微过冲；t=0→0、t=1→1；c1=1.4 时峰值 ≈1.06）。
pub(crate) fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.4;
    const C3: f32 = C1 + 1.0;
    let t = t.clamp(0.0, 1.0);
    let x = t - 1.0;
    1.0 + C3 * x * x * x + C1 * x * x
}

// ---------------------------------------------------------------- 颜色工具

pub(crate) fn mix_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if (e1 - e0).abs() < 1e-9 {
        return if x >= e1 { 1.0 } else { 0.0 };
    }
    let t = clamp01((x - e0) / (e1 - e0));
    t * t * (3.0 - 2.0 * t)
}

/// 轨道底色：行底 + `#787880` 按 alpha 混合（feiyu `rgba(120,120,128,.36)` 等效）。
pub(crate) fn track_color(row_bg: [f32; 3], base_alpha: f32) -> [f32; 3] {
    mix_rgb(row_bg, TRACK_RGB, base_alpha)
}

/// v0.11.4：填充纯扁平单色（`FILL_RGB`）；`t` 保留仅为签名兼容（0=顶/1=底，结果相同）。
#[cfg(test)]
pub(crate) fn fill_color(_t: f32) -> [f32; 3] {
    FILL_RGB
}

// ---------------------------------------------------------------- 参数 / key

/// v0.11.3：真实背景采样（当前帧 layered DIB 回读；区域 = thumb 位图包围盒，设备像素 RGB 0..255）。
/// `origin` 为区域左上角设备坐标（窗口客户区）；`rgb` 行优先。
#[derive(Clone, Debug)]
pub(crate) struct BgSample {
    pub origin: (i32, i32),
    pub w: i32,
    pub h: i32,
    pub rgb: Vec<[u8; 3]>,
}

/// 背景采样哈希（FNV-1a；并入 `thumb_key` → 真实背景任何变化都会失效缓存；回退解析背景时 = 0）。
pub(crate) fn bg_sample_hash(s: &BgSample) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |b: u8| {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for v in [s.w as u32, s.h as u32, s.origin.0 as u32, s.origin.1 as u32] {
        for b in v.to_le_bytes() {
            mix(b);
        }
    }
    for p in &s.rgb {
        mix(p[0]);
        mix(p[1]);
        mix(p[2]);
    }
    if h == 0 {
        1
    } else {
        h
    }
}

/// 滑块头合成参数（全部 DIP / 0..1 颜色；纯数据）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ThumbParams {
    pub dark: bool,
    /// 设备像素 / DIP（150% → 1.5）。
    pub dpi: f32,
    /// thumb 中心（DIP，窗口坐标）。
    pub center: (f32, f32),
    /// 按压进度（0..≈1.06；>1 来自 ease-out-back 过冲，仅影响缩放）。
    pub press: f32,
    /// 控件 hover 进度（0..1；仅影响阴影/描边微亮）。
    pub hover: f32,
    /// 轨道：(x, width, cy) DIP。
    pub track: (f32, f32, f32),
    /// 填充宽（DIP；0 = 无填充）。
    pub fill_w: f32,
    /// 行底（已含 hover/焦点混合；0..1 RGB）。
    pub bg: [f32; 3],
    /// v0.11.3：真实背景采样哈希（`bg_sample_hash`；回退解析背景时 0）——并入缓存 key。
    pub bg_hash: u64,
}

/// 静态缓存 key：量化后的「影响像素结果的全部输入」。
/// 静止帧完全相同 → 命中；按压/拖动 tween 期间 press/中心/填充变化 → 逐帧未命中重算。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct ThumbKey {
    pub dark: bool,
    pub press_q: u16,
    pub hover_q: u8,
    pub dpi_q: u16,
    pub center_x_q: i32,
    pub center_y_q: i32,
    pub track_x_q: i32,
    pub track_w_q: i32,
    pub fill_w_q: i32,
    /// 行底颜色量化（1/255 精度 → 用 0..255 三个字节；hover/focus 混合后可能非整数）。
    pub bg_q: [u8; 3],
    /// v0.11.3：真实背景采样哈希（0 = 解析回退）；背景像素任何变化 → key 变。
    pub bg_hash: u64,
}

pub(crate) fn thumb_key(p: &ThumbParams) -> ThumbKey {
    let q = |v: f32, s: f32| (v * s).round() as i32;
    ThumbKey {
        dark: p.dark,
        press_q: (p.press.clamp(0.0, 1.1) * 64.0).round() as u16,
        hover_q: (p.hover.clamp(0.0, 1.0) * 16.0).round() as u8,
        dpi_q: (p.dpi * 10.0).round() as u16,
        center_x_q: q(p.center.0, p.dpi),
        center_y_q: q(p.center.1, p.dpi),
        track_x_q: q(p.track.0, p.dpi),
        track_w_q: q(p.track.1, p.dpi),
        fill_w_q: q(p.fill_w, p.dpi),
        bg_q: [
            (clamp01(p.bg[0]) * 255.0).round() as u8,
            (clamp01(p.bg[1]) * 255.0).round() as u8,
            (clamp01(p.bg[2]) * 255.0).round() as u8,
        ],
        bg_hash: p.bg_hash,
    }
}

/// 合成结果：BGRA 预乘位图 + 设备像素尺寸 + 左上角设备坐标（窗口客户区）。
#[derive(Clone, Debug)]
pub(crate) struct ThumbImage {
    pub w: u32,
    pub h: u32,
    pub origin_dev: (i32, i32),
    pub pixels: Vec<u8>,
}

/// 位图区域（设备像素）：thumb 最大 60×36 + 投影/色散余量。
pub(crate) fn thumb_image_size(p: &ThumbParams) -> (i32, i32, (i32, i32)) {
    let s = 1.0 + PRESS_SCALE * p.press.clamp(0.0, 1.1);
    // 投影：静止 offset 3/σ3.5；按下 dark offset 3/σ4.5、light offset 3.5/σ6.5；按 2σ 截断。
    // 余量 = offset + 2σ + 1 → dark 静止 88×66 / 按下 120×90；light 按下 134×102（@150%）。
    let pc = p.press.clamp(0.0, 1.0);
    let (po, ps) = if p.dark {
        (SHADOW_OFF_PRESS_DARK, SHADOW_SIGMA_PRESS_DARK)
    } else {
        (SHADOW_OFF_PRESS_LIGHT, SHADOW_SIGMA_PRESS_LIGHT)
    };
    let off = SHADOW_OFF_REST + (po - SHADOW_OFF_REST) * pc;
    let sig = SHADOW_SIGMA_REST + (ps - SHADOW_SIGMA_REST) * pc;
    let pad = off + 2.0 * sig + 1.0;
    let hw_dip = THUMB_W * 0.5 * s + pad;
    let hh_dip = THUMB_H * 0.5 * s + pad;
    let hw = ((hw_dip * p.dpi).ceil() as i32).max(12);
    let hh = ((hh_dip * p.dpi).ceil() as i32).max(12);
    let w = hw * 2;
    let h = hh * 2;
    let cxd = (p.center.0 * p.dpi).round() as i32;
    let cyd = (p.center.1 * p.dpi).round() as i32;
    (w, h, (cxd - hw, cyd - hh))
}

// ---------------------------------------------------------------- 采样 / 模糊

fn sample_bilinear(buf: &[[f32; 3]], w: usize, h: usize, x: f32, y: f32) -> [f32; 3] {
    if w == 0 || h == 0 {
        return [0.0; 3];
    }
    // 像素中心在 (i+0.5)。
    let fx = x - 0.5;
    let fy = y - 0.5;
    let ix = fx.floor() as i32;
    let iy = fy.floor() as i32;
    let tx = fx - ix as f32;
    let ty = fy - iy as f32;
    let cx = |i: i32| i.clamp(0, w as i32 - 1) as usize;
    let cy = |i: i32| i.clamp(0, h as i32 - 1) as usize;
    let c00 = buf[cy(iy) * w + cx(ix)];
    let c10 = buf[cy(iy) * w + cx(ix + 1)];
    let c01 = buf[cy(iy + 1) * w + cx(ix)];
    let c11 = buf[cy(iy + 1) * w + cx(ix + 1)];
    let mut out = [0.0f32; 3];
    for k in 0..3 {
        let a = c00[k] + (c10[k] - c00[k]) * tx;
        let b = c01[k] + (c11[k] - c01[k]) * tx;
        out[k] = a + (b - a) * ty;
    }
    out
}

/// 可分离高斯模糊（半径以设备像素计；2 趟 5-tap 稀疏高斯，覆盖 ≈2σ，等价视觉柔和度）。
/// `radius_px < 0.5` 时原样返回（按下到 0 时不糊 → 折射看到清晰轨道/填充）。
fn blur_rgb(buf: &[[f32; 3]], w: usize, h: usize, radius_px: f32) -> Vec<[f32; 3]> {
    if radius_px < 0.5 || w == 0 || h == 0 {
        return buf.to_vec();
    }
    let sigma = (radius_px * 0.55).max(0.4);
    let step = (radius_px * 0.55).max(1.0);
    let mut offs = [0i32; 5];
    let mut kw = [0.0f32; 5];
    let mut sum = 0.0f32;
    for k in -2i32..=2 {
        let o = (k as f32 * step).round() as i32;
        offs[(k + 2) as usize] = o;
        let wt = (-0.5 * (o as f32 / sigma).powi(2)).exp();
        kw[(k + 2) as usize] = wt;
        sum += wt;
    }
    for wt in kw.iter_mut() {
        *wt /= sum;
    }
    let mut tmp = vec![[0.0f32; 3]; w * h];
    // 水平
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 3];
            for k in 0..5 {
                let sx = (x as i32 + offs[k]).clamp(0, w as i32 - 1) as usize;
                let c = buf[y * w + sx];
                acc[0] += c[0] * kw[k];
                acc[1] += c[1] * kw[k];
                acc[2] += c[2] * kw[k];
            }
            tmp[y * w + x] = acc;
        }
    }
    // 垂直
    let mut out = vec![[0.0f32; 3]; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 3];
            for k in 0..5 {
                let sy = (y as i32 + offs[k]).clamp(0, h as i32 - 1) as usize;
                let c = tmp[sy * w + x];
                acc[0] += c[0] * kw[k];
                acc[1] += c[1] * kw[k];
                acc[2] += c[2] * kw[k];
            }
            out[y * w + x] = acc;
        }
    }
    out
}

/// 色散采样（照搬 feiyu shader 的 7 点 R/G/B 权重）。
/// `refr` = 折射后的设备像素坐标；`disp` = 色散位移向量（设备像素）。
pub(crate) fn dispersion_sample(
    buf: &[[f32; 3]],
    w: usize,
    h: usize,
    refr: (f32, f32),
    disp: (f32, f32),
) -> [f32; 3] {
    let at = |k: f32| {
        sample_bilinear(buf, w, h, refr.0 + disp.0 * k, refr.1 + disp.1 * k)
    };
    let c1 = at(1.0);
    let c2 = at(2.0 / 3.0);
    let c3 = at(1.0 / 3.0);
    let c4 = at(0.0);
    let c5 = at(-1.0 / 3.0);
    let c6 = at(-2.0 / 3.0);
    let c7 = at(-1.0);
    [
        c1[0] / 3.5 + c2[0] / 3.5 + c3[0] / 3.5 + c7[0] / 7.0,
        c2[1] / 7.0 + c3[1] / 3.5 + c4[1] / 3.5 + c5[1] / 3.5,
        c5[2] / 3.0 + c6[2] / 3.0 + c7[2] / 3.0,
    ]
}

/// Snell/bevel 位移因子（bx = bevel = depth/band ∈ 0..1）：`REACH·2.844·bf·tan(thS−thR)·(1−fresnelBevel)`。
/// 仅依赖 bx 与常量 → 渲染时用 257 点 LUT（`build_snell_table`）线性插值，省去每像素 atan/sin/asin/tan/powf。
pub(crate) fn snell_thin_factor(bx: f32) -> f32 {
    let bx = bx.clamp(0.0, 1.0);
    let bp = SNELL_BEVEL_POW;
    let bf = (1.0 - (1.0 - bx).powf(bp)).powf(1.0 / bp);
    let bdf = (1.0 - bx).powf(bp - 1.0) / bf.powf(bp - 1.0).max(1e-4);
    let th_s = bdf.atan();
    let th_r = (th_s.sin() / SNELL_IOR).clamp(-1.0, 1.0).asin();
    let fresnel_bevel = 0.04 + 0.96 * (1.0 - th_s.cos()).powi(5);
    SNELL_REACH * 2.844 * bf * (th_s - th_r).tan() * (1.0 - fresnel_bevel)
}

/// 257 点 Snell 位移因子表（bx = i/256；i=0 处因子→0；峰值在 bx≈0.05；边缘陡变区也足够密，线性插值误差 <0.05 DIP）。
pub(crate) fn build_snell_table() -> [f32; 257] {
    let mut t = [0.0f32; 257];
    for (i, v) in t.iter_mut().enumerate() {
        *v = snell_thin_factor(i as f32 / 256.0);
    }
    t
}

#[inline]
fn snell_lookup(table: &[f32; 257], bx: f32) -> f32 {
    let f = bx.clamp(0.0, 1.0) * 256.0;
    let i = (f.floor() as usize).min(255);
    let f = f - i as f32;
    table[i] + (table[i + 1] - table[i]) * f
}

/// 折射：按 SDF 深度/法线给出「采样点相对当前点的偏移」（DIP）与色散偏移（DIP）。
/// 返回 `(refr_delta, disp_delta)`；`depth >= BEVEL_BAND*press` 或 `press<=0` → 零。
#[cfg(test)]
pub(crate) fn refraction_delta(
    local: (f32, f32),
    half: (f32, f32),
    radius: f32,
    press: f32,
) -> ((f32, f32), (f32, f32)) {
    // v0.11.4：超椭圆 SDF + 解析法线（岛式圆角超椭圆；不再用 sd_rounded_rect 画头）
    let (sd, g) = squircle_sd_grad(local, half, radius, SQUIRCLE_N);
    let table = build_snell_table();
    refraction_delta_sd(local, half, press, sd, g, &table)
}

/// 折射（复用已算好的 SDF 深度/法线，避免渲染时重复 powf；渲染主循环用此入口，单测用 [`refraction_delta`]）。
pub(crate) fn refraction_delta_sd(
    local: (f32, f32),
    half: (f32, f32),
    press: f32,
    sd: f32,
    g: (f32, f32),
    snell_table: &[f32; 257],
) -> ((f32, f32), (f32, f32)) {
    let p = press.clamp(0.0, 1.0);
    if p <= 0.0 {
        return ((0.0, 0.0), (0.0, 0.0));
    }
    let depth = -sd;
    // 岛 shader：bevel = saturate(depth / uBand)（band 随 press：10 DIP × press；materialize=press）
    let band = BEVEL_BAND * p;
    if depth <= 0.0 || depth >= band {
        return ((0.0, 0.0), (0.0, 0.0));
    }
    let bevel = (depth / band).clamp(0.0, 1.0);
    // 位移因子查表（65 点线性插值；等价于直接公式，误差 <0.02 DIP）——免每像素 atan/sin/asin/tan/powf
    let thin_shift = snell_lookup(snell_table, bevel);
    let shift = (thin_shift * p).max(0.0);
    let disp = (local.0 * local.1) / (half.0 * half.1).max(1e-6);
    // 向内（−nrm）位移；色散 = 位移 × 归一化对角位置 × 系数
    let refr = (-g.0 * shift, -g.1 * shift);
    let dispv = (
        refr.0 * disp * DISPERSION_SCALE,
        refr.1 * disp * DISPERSION_SCALE,
    );
    (refr, dispv)
}

/// v0.11.3：岛 shader 方向光经验（`lightDir = normalize(-0.55, -0.75, 0.42)`，屏幕坐标 y 向下）。
/// 返回 `(facing, dir_boost, spec, fresnel, rim_line)`：
/// - `facing = saturate(dot(nrm, normalize(lightDir.xy)))`；`dir_boost = 0.55 + 0.45*facing`；
/// - `spec = pow(max(dot(nrm*0.6 + (0,0,1), lightDir), 0), 2.8)`（左上小高光）；
/// - `fresnel = 0.04 + 0.96*(1 − cosT2)^5`，`cosT2 = sqrt(bevel*(2−bevel))`；
/// - `rim_line = smoothstep(2, 0, depth)`（边缘 2 DIP 内）。
pub(crate) fn directional_light(nx: f32, ny: f32, depth: f32, band: f32) -> (f32, f32, f32, f32, f32) {
    let len = (nx * nx + ny * ny).sqrt().max(1e-6);
    let (nx, ny) = (nx / len, ny / len);
    // 归一化 lightDir（岛 shader：normalize(float3(-0.55, -0.75, 0.42))）
    const LX: f32 = -0.55;
    const LY: f32 = -0.75;
    const LZ: f32 = 0.42;
    // facing/dirBoost 用 2D 归一化 lightDir.xy（岛 shader 同式）；spec 用 3D 归一化光向。
    let l2 = (LX * LX + LY * LY).sqrt();
    let (l2x, l2y) = (LX / l2, LY / l2);
    let facing = (nx * l2x + ny * l2y).clamp(0.0, 1.0);
    let dir_boost = 0.55 + 0.45 * facing;
    let ll = (LX * LX + LY * LY + LZ * LZ).sqrt();
    let (lx, ly, lz) = (LX / ll, LY / ll, LZ / ll);
    let d = (0.6 * nx * lx + 0.6 * ny * ly + lz).max(0.0);
    let spec = d.powf(2.8);
    let bevel = (depth / band.max(1e-3)).clamp(0.0, 1.0);
    let cos_t2 = (bevel * (2.0 - bevel)).max(0.0).sqrt();
    let fresnel = 0.04 + 0.96 * (1.0 - cos_t2).powi(5);
    let rim_line = (1.0 - depth / 2.0).clamp(0.0, 1.0);
    (facing, dir_boost, spec, fresnel, rim_line)
}

// ---------------------------------------------------------------- 合成

/// 解析背景（真实 DIB 采样失败时的回退 / 单测基准）：行底 → 轨道（6 DIP 胶囊，底色+极轻顶高光/底内阴影）→
/// 填充（**v0.11.4 纯扁平单色 `#0091FF`**：无渐变/无高光/无描边/无内阴影；圆头端保留）。**无外扩光晕**。
/// `x/y` 为 DIP。
fn background_at(p: &ThumbParams, x: f32, y: f32, track_base_alpha: f32) -> [f32; 3] {
    let (tx, tw, cy) = p.track;
    let th = TRACK_H * 0.5;
    let mut c = p.bg;
    // 轨道 6 DIP 胶囊：底色 + 顶 1px 内高光 + 底内阴影（干净槽，无外扩）
    let sd_track = sd_rounded_rect((x - (tx + tw * 0.5), y - cy), (tw * 0.5, th), th);
    if sd_track < 0.0 {
        let ty = ((y - (cy - th)) / TRACK_H).clamp(0.0, 1.0);
        let mut t = track_color(p.bg, track_base_alpha);
        t = mix_rgb(t, [1.0, 1.0, 1.0], 0.18 * clamp01(1.0 - ty / 0.32));
        t = mix_rgb(t, [0.0, 0.0, 0.0], 0.35 * clamp01((ty - 0.55) / 0.45));
        c = t;
    }
    // 填充：纯扁平单色（#0091FF；无渐变/无高光/无描边；圆头端=圆角矩形；填充终点=滑块头中心）
    let fw = p.fill_w.max(0.0);
    if fw > 0.0 {
        let fill_cx = tx + fw * 0.5;
        let sd_fill = sd_rounded_rect((x - fill_cx, y - cy), (fw * 0.5, th), th);
        if sd_fill < 0.0 {
            c = FILL_RGB;
        }
    }
    c
}

/// 角度弧窗：中心 `center`（弧度）、半宽 `half`（弧度），中心=1、边界=0（smoothstep）。
pub(crate) fn arc_weight(a: f32, center: f32, half: f32) -> f32 {
    let mut d = a - center;
    let two_pi = std::f32::consts::TAU;
    while d > std::f32::consts::PI {
        d -= two_pi;
    }
    while d < -std::f32::consts::PI {
        d += two_pi;
    }
    let x = (d.abs() / half.max(1e-4)).clamp(0.0, 1.0);
    let t = 1.0 - x;
    t * t * (3.0 - 2.0 * t)
}

/// 按下态局部发丝弧权重（按外法线角度；返回 `(亮弧, 暗弧)`，均 0..1）。
///
/// 参考图2：受光侧（左上→左→左下→底部偏右）亮弧；背光侧（顶中右→右上→右→右下）暗弧；
/// **不是整圈**：右下（≈38°–58°）与顶中（≈-128°–-88°）留 gap（两弧都 ≈0）。
/// 单测按 64 个角度采样验证：亮弧覆盖 45–55%、暗弧 35–45%、并集 <100%、存在 gap。
pub(crate) fn hairline_weights(nx: f32, ny: f32) -> (f32, f32) {
    let len = (nx * nx + ny * ny).sqrt();
    if len < 1e-6 {
        return (0.0, 0.0);
    }
    let a = (ny / len).atan2(nx / len);
    // 亮弧：中心 157.5°（左下偏左），半宽 110° → 覆盖约 70°..245°（≈48%；峰：左/左下）
    let light = arc_weight(a, 157.5f32.to_radians(), 110.0f32.to_radians());
    // 暗弧：中心 -20°（右偏上），半宽 82° → 覆盖约 -85°..45°（≈36%；峰：右/右上/右下）
    let dark = arc_weight(a, -20.0f32.to_radians(), 82.0f32.to_radians());
    (light, dark)
}

/// 静止白胶囊的局部暗发丝权重：仅底部→右下（弧段，约 36% 周长；非整圈）。
pub(crate) fn rest_dark_weight(nx: f32, ny: f32) -> f32 {
    let len = (nx * nx + ny * ny).sqrt();
    if len < 1e-6 {
        return 0.0;
    }
    let a = (ny / len).atan2(nx / len);
    arc_weight(a, 85.0f32.to_radians(), 70.0f32.to_radians())
}

/// 静止 = 白色磨砂玻璃（v0.11.3，采样真实背景）：背景（已模糊 7 DIP）+ 白色覆层（主体 α=0.992；
/// 仅最外 ~1–1.5 DIP 降到 0.86 → 极轻透色/磨砂感）+ 底部 25% 微降到 #F3F4F6 + 底/右下暗发丝。
/// 中线（离边 ≥2 DIP）白色覆层 ≥0.99 → 近纯白（RGB≥250）；最外 1 px 可见极轻蓝/灰透色，不显出蓝轨。
fn rest_frosted_color(yn: f32, depth: f32, grad: (f32, f32), bg_blur: [f32; 3]) -> [f32; 3] {
    // 边缘透色：depth=0 → α0.86；0.5 DIP→0.907；0.67 DIP（1 px）→0.933；1.33 DIP→0.986；≥2→0.990–0.992
    let edge_k = (-((depth / 0.75).powi(2))).exp();
    let a = 0.992 - (0.992 - 0.86) * edge_k;
    let t = 1.0 - a;
    let mut c = [
        a + bg_blur[0] * t,
        a + bg_blur[1] * t,
        a + bg_blur[2] * t,
    ];
    // 底部 25% 微降到 #F3F4F6（以白覆层为主，透色很小）
    let shade = clamp01((yn - 0.74) / 0.26) * 0.9;
    c = mix_rgb(c, REST_BOTTOM, shade * a);
    // 底/右下暗发丝（局部弧，非整圈）
    let rh = rest_dark_weight(grad.0, grad.1);
    let hair = (-(((depth - 0.55) / HAIR_SIGMA_REST).powi(2))).exp();
    let k = 1.0 - 0.24 * rh * hair;
    for v in c.iter_mut() {
        *v *= k;
    }
    c
}

/// CPU 合成滑块头 → BGRA 预乘位图（v0.11.3：真实背景采样 + Snell/bevel lens + 方向光；
/// 静止=白色磨砂玻璃 / 按下=玻璃气泡，按 press 前 30% 交叉过渡）。
///
/// `bg_sample`：当前帧真实像素（thumb 位图包围盒）；`None` 或尺寸/原点不匹配 → 回退解析 `background_at`。
/// 公开入口（单线程/自动并行由内部按 DPI+面积决定）。
pub(crate) fn render_liquid_thumb(pin: &ThumbParams, bg_sample: Option<&BgSample>) -> ThumbImage {
    render_thumb_impl(pin, bg_sample, None)
}

/// v0.11.4：`threads_override` = Some(n) 用于单测「并行 vs 单线程逐字节一致」；None = 自动
/// （dpi≥2.5 且面积≥8000 → ≤4 线程行分带；150% 小位图单线程）。
fn render_thumb_impl(
    pin: &ThumbParams,
    bg_sample: Option<&BgSample>,
    threads_override: Option<usize>,
) -> ThumbImage {
    // 量化所有非几何输入到与 `thumb_key` 相同精度（press 1/64、hover 1/16、bg 1/255）：
    // 同一 key ⇒ 完全相同像素（缓存安全；结束态=静态逐像素 0 差异的前提）。
    let mut pp = *pin;
    pp.press = (pin.press.clamp(0.0, 1.1) * 64.0).round() / 64.0;
    pp.hover = (pin.hover.clamp(0.0, 1.0) * 16.0).round() / 16.0;
    for k in 0..3 {
        pp.bg[k] = (pin.bg[k].clamp(0.0, 1.0) * 255.0).round() / 255.0;
    }
    let p = &pp;
    let dpi = p.dpi.max(0.5);
    let inv_dpi = 1.0 / dpi;
    let (w_i, h_i, origin_dev) = thumb_image_size(p);
    let (w, h) = (w_i as usize, h_i as usize);
    let press_raw = p.press.max(0.0);
    let press = press_raw.clamp(0.0, 1.0);
    let rest_only = press_raw <= 0.0;
    let s = 1.0 + PRESS_SCALE * press_raw;
    let half = (THUMB_W * 0.5 * s, THUMB_H * 0.5 * s);
    let radius = THUMB_R * s;
    let track_base_alpha = if p.dark { 0.36 } else { 0.32 };
    // 投影：静止轻投影（offset 3、σ3.5）→ 按下略收紧（dark 3/4.5/0.22；light 3.5/6.5/0.22）；hover 仅极轻加强。
    let sh_rest = if p.dark { REST_SHADOW_DARK } else { REST_SHADOW_LIGHT };
    let sh_press = if p.dark { PRESS_SHADOW_DARK } else { PRESS_SHADOW_LIGHT };
    let sh_strength = sh_rest + 0.03 * p.hover + (sh_press - sh_rest) * press;
    let (po, ps) = if p.dark {
        (SHADOW_OFF_PRESS_DARK, SHADOW_SIGMA_PRESS_DARK)
    } else {
        (SHADOW_OFF_PRESS_LIGHT, SHADOW_SIGMA_PRESS_LIGHT)
    };
    let sh_sigma = SHADOW_SIGMA_REST + (ps - SHADOW_SIGMA_REST) * press;
    let sh_off = SHADOW_OFF_REST + (po - SHADOW_OFF_REST) * press;

    // 真实背景采样校验（区域必须与位图包围盒完全一致；否则回退解析背景）。
    let sample = bg_sample.filter(|s| {
        s.origin == origin_dev && s.w == w_i && s.h == h_i && s.rgb.len() == w * h
    });

    // 半分辨率背景网格：真实 = 2×2 平均真实像素（sRGB 空间，与绘制像素一致）；回退 = 解析 background_at。
    let (gw, gh) = (w.div_ceil(2), h.div_ceil(2));
    let mut bg_grid = vec![[0.0f32; 3]; gw * gh];
    if let Some(s) = sample {
        for gy in 0..gh {
            for gx in 0..gw {
                let mut acc = [0.0f32; 3];
                let mut n = 0.0f32;
                for oy in 0..2 {
                    for ox in 0..2 {
                        let sx = (2 * gx + ox).min(w - 1);
                        let sy = (2 * gy + oy).min(h - 1);
                        let c = s.rgb[sy * w + sx];
                        acc[0] += c[0] as f32 / 255.0;
                        acc[1] += c[1] as f32 / 255.0;
                        acc[2] += c[2] as f32 / 255.0;
                        n += 1.0;
                    }
                }
                bg_grid[gy * gw + gx] = [acc[0] / n, acc[1] / n, acc[2] / n];
            }
        }
    } else {
        for gy in 0..gh {
            let y = (origin_dev.1 as f32 + 2.0 * gy as f32 + 1.0) * inv_dpi;
            for gx in 0..gw {
                let x = (origin_dev.0 as f32 + 2.0 * gx as f32 + 1.0) * inv_dpi;
                bg_grid[gy * gw + gx] = background_at(p, x, y, track_base_alpha);
            }
        }
    }

    // 模糊：rest 磨砂 = 7 DIP；press 玻璃 = 7*(1−press) DIP。
    // rest→glass 前 30% press 内完成（press≥0.3 只需玻璃模糊；rest_only 只需磨砂模糊）。
    let glass_w = if rest_only {
        0.0
    } else {
        smoothstep(0.0, 0.30, press)
    };
    let need_rest = rest_only || glass_w < 0.999;
    let rest_blur = if need_rest {
        blur_rgb(&bg_grid, gw, gh, 7.0 * dpi * 0.5)
    } else {
        Vec::new()
    };
    let glass_blur = if rest_only {
        Vec::new()
    } else {
        let px = 7.0 * (1.0 - press) * dpi * 0.5;
        if px < 0.5 {
            bg_grid.clone()
        } else {
            blur_rgb(&bg_grid, gw, gh, px)
        }
    };

    // Snell 位移因子 LUT（257 点，一次/渲染；确定性）
    let snell_table = build_snell_table();
    let mut out = vec![0u8; w * h * 4];
    let render_band = |y0: usize, y1: usize, out_rows: &mut [u8]| {
        for py in y0..y1 {
        let dy_dev = origin_dev.1 as f32 + py as f32 + 0.5;
        let y = dy_dev * inv_dpi;
        let ly = y - p.center.1;
        for px in 0..w {
            let dx_dev = origin_dev.0 as f32 + px as f32 + 0.5;
            let x = dx_dev * inv_dpi;
            let lx = x - p.center.0;
            let local = (lx, ly);
            let lx_abs = lx.abs();
            let in_box = lx_abs <= half.0 + 1.2 && ly.abs() <= half.1 + 1.2;
            let mut sd_dip = 0.0f32;
            let mut grad = (0.0f32, 0.0f32);
            let cov = if in_box {
                // v0.11.4：超椭圆 SDF + 解析法线（岛式圆角超椭圆）
                let (sd, g) = squircle_sd_grad(local, half, radius, SQUIRCLE_N);
                sd_dip = sd;
                grad = g;
                (0.5 - sd_dip * dpi).clamp(0.0, 1.0)
            } else {
                0.0
            };
            // 投影：形状下移 sh_off DIP；AABB 快筛；形状内部满强度、外部高斯衰减（v0.11.1 修复保持）。
            let mut sh_a = 0.0f32;
            if cov < 0.999 {
                let sy = ly - sh_off;
                let ddx = (lx_abs - half.0).max(0.0);
                let ddy = (sy.abs() - half.1).max(0.0);
                let cut = sh_sigma * 2.0;
                if ddx * ddx + ddy * ddy < cut * cut {
                    let sd_sh = sd_squircle_shadow((lx, sy), half, radius);
                    let sd_out = sd_sh.max(0.0);
                    sh_a = sh_strength * (-(sd_out / sh_sigma).powi(2)).exp();
                }
            }
            if cov <= 0.001 && sh_a <= 0.0005 {
                continue;
            }
            let mut rr = 0.0f32;
            let mut gg = 0.0f32;
            let mut bb = 0.0f32;
            let mut aa = sh_a;
            if cov > 0.001 {
                let depth = -sd_dip;
                let yn = ((ly + half.1) / (2.0 * half.1)).clamp(0.0, 1.0);
                let gx_f = (dx_dev - origin_dev.0 as f32) * 0.5;
                let gy_f = (dy_dev - origin_dev.1 as f32) * 0.5;

                // ---- rest：白色磨砂玻璃（真实背景模糊 7 DIP + 白覆层 + 边缘极轻透色 + 底/右下暗发丝）----
                let rest_col = if need_rest {
                    let rb = sample_bilinear(&rest_blur, gw, gh, gx_f, gy_f);
                    Some(rest_frosted_color(yn, depth, grad, rb))
                } else {
                    None
                };

                let col = if rest_only {
                    rest_col.unwrap_or([1.0, 1.0, 1.0])
                } else {
                    // ---- pressed：玻璃气泡（真实背景 / Snell lens / 7 采样色散 / 方向光 / 局部发丝）----
                    let mut col = if press > 0.001 {
                        // 复用主 SDF 的 sd/grad（避免重复 SDF 计算）；位移因子查 LUT
                        let (refr, disp) = refraction_delta_sd(local, half, press, sd_dip, grad, &snell_table);
                        if refr.0 != 0.0 || refr.1 != 0.0 {
                            let rd = (refr.0 * dpi, refr.1 * dpi);
                            let dd = (disp.0 * dpi, disp.1 * dpi);
                            if dd.0.abs() < 0.02 && dd.1.abs() < 0.02 {
                                // 色散位移可忽略（中线 y≈0 或 |refr| 很小）→ 单次采样（视觉等价）
                                sample_bilinear(
                                    &glass_blur,
                                    gw,
                                    gh,
                                    gx_f + rd.0 * 0.5,
                                    gy_f + rd.1 * 0.5,
                                )
                            } else {
                                dispersion_sample(
                                    &glass_blur,
                                    gw,
                                    gh,
                                    (gx_f + rd.0 * 0.5, gy_f + rd.1 * 0.5),
                                    (dd.0 * 0.5, dd.1 * 0.5),
                                )
                            }
                        } else {
                            sample_bilinear(&glass_blur, gw, gh, gx_f, gy_f)
                        }
                    } else {
                        sample_bilinear(&glass_blur, gw, gh, gx_f, gy_f)
                    };
                    // 深色按下不抬亮（内部≈行底）；浅色保持提亮（浅玻璃，不压黑）。
                    let (sat, bright) = if p.dark {
                        (1.6 + 0.10 * press, 1.00 - 0.07 * press)
                    } else {
                        (1.7 + 0.20 * press, 1.06 + 0.10 * press)
                    };
                    let luma = 0.2126 * col[0] + 0.7152 * col[1] + 0.0722 * col[2];
                    for k in 0..3 {
                        col[k] = clamp01((luma + (col[k] - luma) * sat) * bright);
                    }
                    // 玻璃染色 + 顶亮底暗（dark 向 #242429 压暗 44%；light 浅染色 10%）；蓝度抑制保蓝槽鲜亮。
                    let blue_k = clamp01((col[2] - col[0]) / 0.45);
                    if p.dark {
                        col = mix_rgb(col, [0.14, 0.14, 0.16], 0.44 * (1.0 - 0.90 * blue_k));
                    } else {
                        col = mix_rgb(col, [0.78, 0.84, 0.93], 0.10 * (1.0 - 0.6 * blue_k));
                    }
                    let topw = clamp01(1.0 - yn / 0.55).powf(1.2);
                    let sheen = if p.dark { 0.07 } else { 0.14 };
                    for k in 0..3 {
                        col[k] += (1.0 - col[k]) * sheen * topw;
                    }
                    let botw = clamp01((yn - 0.55) / 0.45).powf(1.2);
                    let bdark = if p.dark { 0.03 } else { 0.07 };
                    for c in col.iter_mut() {
                        *c *= 1.0 - botw * bdark;
                    }
                    // 内阴影：偏移 4*press DIP（下半部）；dark 黑 0.08*press / light 0.15*press
                    if ly > -8.0 {
                        let off = 4.0 * press;
                        let sd_i = sd_squircle_shadow((lx, ly - off), half, radius);
                        let t = smoothstep(0.0, off, -sd_i);
                        let is_k = if p.dark { 0.08 } else { 0.15 };
                        let k = 1.0 - t * is_k * press;
                        for c in col.iter_mut() {
                            *c *= k;
                        }
                    }
                    // 局部发丝弧 + 方向光（岛 lightDir：亮弧按 dirBoost 加权；左上 spec 小高光；受光侧 fresnel 边光；
                    // 暗弧保留；不做整圈 contour）。
                    let band = BEVEL_BAND * press.max(0.05);
                    let (facing, dir_boost, spec, fresnel, rim_line) =
                        directional_light(grad.0, grad.1, depth, band);
                    let (hl, dk) = hairline_weights(grad.0, grad.1);
                    let hair = (-(((depth - 0.55) / HAIR_SIGMA_PRESS).powi(2))).exp();
                    let soft = (-(((depth - 1.3) / 1.6).powi(2))).exp();
                    let bamt =
                        (ARC_BRIGHT_AMP * hair + 0.18 * soft) * hl * press * (0.72 + 0.28 * dir_boost);
                    for k in 0..3 {
                        col[k] += (1.0 - col[k]) * bamt;
                    }
                    // 方向光：受光侧（左上）——spec 小高光 + fresnel 边光（只作用于受光侧，保持局部/不整圈）
                    let sp = spec * rim_line * press * SPEC_AMP
                        + fresnel * rim_line * (0.20 + 0.80 * facing) * press * FRESNEL_AMP;
                    for k in 0..3 {
                        col[k] += (1.0 - col[k]) * sp;
                    }
                    let dk_scale = if p.dark { 1.0 } else { 1.20 };
                    let damt = (ARC_DARK_AMP * hair + 0.20 * soft) * dk * press * dk_scale;
                    for k in 0..3 {
                        col[k] *= 1.0 - damt;
                    }
                    // rest ↔ pressed 交叉过渡：前 30% 按压进度内完成白→玻璃。
                    match rest_col {
                        Some(rc) => mix_rgb(rc, col, glass_w),
                        None => col,
                    }
                };
                let inv = 1.0 - cov;
                rr = clamp01(col[0]) * cov;
                gg = clamp01(col[1]) * cov;
                bb = clamp01(col[2]) * cov;
                aa = cov + inv * sh_a;
            }
            let i = ((py - y0) * w + px) * 4;
            out_rows[i] = (clamp01(bb) * 255.0).round() as u8;
            out_rows[i + 1] = (clamp01(gg) * 255.0).round() as u8;
            out_rows[i + 2] = (clamp01(rr) * 255.0).round() as u8;
            out_rows[i + 3] = (clamp01(aa) * 255.0).round() as u8;
        }
        }
    };
    let threads = threads_override.unwrap_or_else(|| {
        let area = w * h;
        if p.dpi >= PAR_MIN_DPI && area >= PAR_MIN_PIXELS {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(PAR_MAX_THREADS)
        } else {
            1
        }
    });
    let threads = threads.clamp(1, PAR_MAX_THREADS);
    if threads <= 1 || h == 0 {
        render_band(0, h, &mut out);
    } else {
        // 行分带：每行像素独立（无跨行状态）→ 与单线程逐字节相同；模糊/网格/哈希均在并行前算好（确定性）。
        let rows_per = h.div_ceil(threads);
        let out_ref = &mut out;
        std::thread::scope(|scope| {
            let mut rest_out: &mut [u8] = out_ref;
            let mut y0 = 0usize;
            while y0 < h {
                let rows = rows_per.min(h - y0);
                let (chunk, rest) = rest_out.split_at_mut(rows * w * 4);
                let band = &render_band;
                scope.spawn(move || band(y0, y0 + rows, chunk));
                rest_out = rest;
                y0 += rows;
            }
        });
    }
    ThumbImage {
        w: w_i as u32,
        h: h_i as u32,
        origin_dev,
        pixels: out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn rounded_rect_sdf_for_track_and_fill() {
        // 轨道/填充仍用圆角矩形 SDF（胶囊；滑块头 v0.11.4 改超椭圆见 squircle 测试）。
        let half = (18.0, 11.0);
        let r = 11.0;
        assert!(approx(sd_rounded_rect((0.0, 0.0), half, r), -11.0, 1e-4));
        assert!(approx(sd_rounded_rect((18.0, 0.0), half, r), 0.0, 1e-4));
        assert!(approx(sd_rounded_rect((-18.0, 0.0), half, r), 0.0, 1e-4));
        assert!(approx(sd_rounded_rect((0.0, 11.0), half, r), 0.0, 1e-4));
        assert!(approx(sd_rounded_rect((0.0, -11.0), half, r), 0.0, 1e-4));
        // 胶囊端：x=18+3 → sd=3
        assert!(approx(sd_rounded_rect((21.0, 0.0), half, r), 3.0, 1e-4));
        // 端圆弧：圆心 (7,0)、r=11；x=17.9,y=1.0 在内；(18.5,1.5) 在外
        assert!(sd_rounded_rect((17.9, 1.0), half, r) < 0.0);
        assert!(sd_rounded_rect((18.5, 1.5), half, r) > 0.0);
        // 胶囊角部 (17.9,10.9) 在圆弧外
        assert!(sd_rounded_rect((17.9, 10.9), half, r) > 0.0);
        // 梯度方向：右直边 +x、顶边 -y、底边 +y
        let g = grad_sd_rounded_rect((17.0, 0.0), half, r);
        assert!(approx(g.0, 1.0, 1e-3) && approx(g.1, 0.0, 1e-3));
        let g = grad_sd_rounded_rect((0.0, -10.0), half, r);
        assert!(approx(g.1, -1.0, 1e-3), "顶边法线向外(-y): {g:?}");
        let g = grad_sd_rounded_rect((0.0, 10.0), half, r);
        assert!(approx(g.1, 1.0, 1e-3), "底边法线向外(+y): {g:?}");
    }

    #[test]
    fn thumb_center_and_bounds() {
        // 尺寸：36×22、圆角 11、行程内缩 20 DIP（t=0 中心 tx+20；t=1 中心 tx+tw−20）。
        assert_eq!((THUMB_W, THUMB_H, THUMB_R, THUMB_INSET), (36.0, 22.0, 11.0, 20.0));
        let (tx, tw) = (431.0f32, 140.0f32);
        assert!(approx(thumb_center_x(tx, tw, 0.0), 451.0, 1e-6));
        assert!(approx(thumb_center_x(tx, tw, 1.0), 551.0, 1e-6));
        assert!(approx(thumb_center_x(tx, tw, 0.5), 501.0, 1e-6));
        // 静止半宽 18、按下（1.5×）半宽 27：均不越出轨道（静止在 [tx, tx+tw]；按下留 7 DIP 余量），
        // 且左不压最长描述（x=416 → 静止 433 / 按下 424）、右不压值槽（最宽值 ≥580 → 静止 569 / 按下 578）。
        for t in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            let cx = thumb_center_x(tx, tw, t);
            assert!(cx - 18.0 >= tx && cx + 18.0 <= tx + tw, "静止越界 t={t}");
            assert!(cx - 27.0 >= 416.0 + 7.0, "按下压描述 t={t}: {}", cx - 27.0);
            assert!(cx + 27.0 <= 578.0 + 0.01, "按下压值槽 t={t}: {}", cx + 27.0);
        }
        // 行程 = 100 DIP（20..120）
        assert!(approx(thumb_center_x(tx, tw, 1.0) - thumb_center_x(tx, tw, 0.0), 100.0, 1e-6));
    }

    #[test]
    fn press_spring_endpoints_overshoot_and_settle() {
        // ease-out-back：t=0→0、t=1→1；中间轻微过冲（峰值 ≈1.06 → 缩放 ≤1.56×），不得负向。
        assert!(approx(ease_out_back(0.0), 0.0, 1e-5), "起点 0: {}", ease_out_back(0.0));
        assert_eq!(ease_out_back(1.0), 1.0, "终点精确 1.0");
        assert!(approx(ease_out_back(-1.0), 0.0, 1e-5), "越界夹取");
        assert_eq!(ease_out_back(2.0), 1.0, "越界夹取");
        let mut max = 0.0f32;
        for k in 0..=170 {
            let v = ease_out_back(k as f32 / 170.0);
            assert!(v >= -1e-6, "不得负向过冲: {v}");
            max = max.max(v);
        }
        assert!(max > 1.02, "应有轻微过冲: {max}");
        assert!(max < 1.10, "过冲有界: {max}");
        // 1.5×：36×22 → 54×33（过冲峰值 ≈1.53× → ≈55×34）。
        let scale = |p: f32| 1.0 + PRESS_SCALE * p;
        assert_eq!(scale(0.0), 1.0);
        assert!((scale(1.0) - 1.5).abs() < 1e-6);
        assert!(approx(THUMB_W * scale(1.0), 54.0, 1e-6));
        assert!(approx(THUMB_H * scale(1.0), 33.0, 1e-6));
        assert!(1.0 + PRESS_SCALE * max <= 1.56);
        // 时间采样：t=0.5 已过半且已超过 0.9；接近结束仍 >1（回弹段）。
        assert!(ease_out_back(0.5) > 0.9, "前期快: {}", ease_out_back(0.5));
        assert!(ease_out_back(0.85) > 1.0, "过冲段: {}", ease_out_back(0.85));
    }

    #[test]
    fn refraction_moves_inward_only_near_edge_and_ends_at_static() {
        let half = (18.0, 11.0);
        let r = 11.0;
        // v0.11.3：Snell/bevel lens（岛 shader：uIor=1.5、bevelPow=4、BEVEL_BAND=10 DIP×press）；
        // 位移向内、靠边强/中心弱：边缘≈0 → 深度≈0.2–0.5 DIP 处峰值≈14 DIP → 10 DIP 处 0。
        assert_eq!(SNELL_IOR, 1.5, "IOR 对齐岛 K_IOR=1.5");
        assert_eq!(SNELL_BEVEL_POW, 4.0, "bevelPow 对齐岛 K_BEVEL_POW=4");
        let (a, b) = refraction_delta((17.5, 0.0), half, r, 0.0);
        assert_eq!((a.0, a.1, b.0, b.1), (0.0, 0.0, 0.0, 0.0), "press=0 无折射");
        // 边缘（depth→0）趋 0；中心（depth≥10）为 0
        let (edge, _) = refraction_delta((17.99999, 0.0), half, r, 1.0);
        assert!(edge.0.abs() < 0.5, "最边缘位移应趋 0: {edge:?}");
        let (c, d) = refraction_delta((0.0, 0.0), half, r, 1.0);
        assert_eq!((c.0, c.1, d.0, d.1), (0.0, 0.0, 0.0, 0.0), "中心不折射");
        let (far, _) = refraction_delta((8.5, 0.0), half, r, 1.0);
        assert!(far.0.abs() < 0.05 && far.1.abs() < 0.05, "depth 9.5 DIP（<band 10）应很小: {far:?}");
        // 扫描深度 0.02..10 DIP：峰值在 12.5–16.5 DIP 之间（标定 ≈14 DIP），位置在靠边 0.2–1 DIP；向内（−x）
        let mut peak = 0.0f32;
        let mut peak_depth = 0.0f32;
        for k in 1..=500 {
            let depth = k as f32 * 0.02;
            let (rf, _) = refraction_delta((18.0 - depth, 0.0), half, r, 1.0);
            assert!(rf.0 <= 0.0, "位移必须向内: depth={depth} {rf:?}");
            if -rf.0 > peak {
                peak = -rf.0;
                peak_depth = depth;
            }
        }
        assert!((12.5..=16.5).contains(&peak), "峰值位移应 ≈14 DIP: {peak}");
        assert!((0.1..=1.0).contains(&peak_depth), "峰值应靠近边缘: depth={peak_depth}");
        // 靠边强、中心弱：深度 0.5 DIP 位移 > 深度 2 DIP > 深度 4 DIP
        let s05 = -refraction_delta((17.5, 0.0), half, r, 1.0).0 .0;
        let s2 = -refraction_delta((16.0, 0.0), half, r, 1.0).0 .0;
        let s4 = -refraction_delta((14.0, 0.0), half, r, 1.0).0 .0;
        assert!(s05 > s2 && s2 > s4, "靠边强/中心弱: {s05} > {s2} > {s4}");
        assert!(approx(s05, 13.9, 2.0), "0.5 DIP 处 ≈14 DIP: {s05}");
        // 按下增强：press=0.5 的峰值 ≈ press=1 的一半（band 与 materialize 同缩）
        let mut peak_half = 0.0f32;
        for k in 1..=500 {
            let depth = k as f32 * 0.02;
            let (rf, _) = refraction_delta((18.0 - depth, 0.0), half, r, 0.5);
            peak_half = peak_half.max(-rf.0);
        }
        assert!(approx(peak_half, peak * 0.5, 1.0), "press=0.5 峰值 ≈ 一半: {peak_half} vs {peak}");
        // 色散：右上象限 x>0,y>0 → dispersion>0 → disp 与 refr 同号（都向中心）；左下同号
        let (rf, df) = refraction_delta((14.5, 7.0), half, r, 1.0);
        assert!(rf.0 < 0.0 && rf.1 < 0.0, "向中心折射: {rf:?}");
        assert!(df.0 < 0.0 && df.1 < 0.0, "右上象限 disp 与 refr 同号: {df:?}");
        let (rf2, df2) = refraction_delta((-14.5, -7.0), half, r, 1.0);
        assert!(rf2.0 > 0.0 && rf2.1 > 0.0);
        assert!(df2.0 > 0.0 && df2.1 > 0.0);
        // 水平中线：y=0 → dispersion=0 → disp 0（无横向色散）
        let (_, dz) = refraction_delta((17.5, 0.0), half, r, 1.0);
        assert!(approx(dz.0, 0.0, 1e-6) && approx(dz.1, 0.0, 1e-6));
    }

    #[test]
    fn dispersion_sample_is_neutral_when_offset_zero() {
        let buf = vec![[0.2f32, 0.4, 0.6]; 16];
        let c = dispersion_sample(&buf, 4, 4, (2.0, 2.0), (0.0, 0.0));
        assert!(approx(c[0], 0.2, 1e-5) && approx(c[1], 0.4, 1e-5) && approx(c[2], 0.6, 1e-5));
        let mut g = vec![[0.0f32; 3]; 16];
        for y in 0..4 {
            for x in 0..4 {
                let v = x as f32 / 3.0;
                g[y * 4 + x] = [v, v, v];
            }
        }
        let c = dispersion_sample(&g, 4, 4, (2.0, 2.0), (0.8, 0.0));
        assert!(c[0] > c[2] + 0.05, "R 向 +x 采样应比 B（-x）亮: {c:?}");
    }

    /// v0.11.4：蓝色槽**纯扁平**——单一 #0091FF，无渐变/无顶高光/无描边/无内阴影；填充内上/中/下采样逐分量相同。
    #[test]
    fn fill_is_flat_solid_without_highlight_or_stroke() {
        // 常量 = 参考图中心实测 (0,145,255)
        assert!(approx(FILL_RGB[0], 0.0, 1e-6));
        assert!(approx(FILL_RGB[1], 145.0 / 255.0, 1e-6));
        assert!(approx(FILL_RGB[2], 1.0, 1e-6));
        // fill_color 任意 t 均同一色（无渐变）
        for t in [0.0f32, 0.2, 0.5, 0.65, 0.8, 1.0] {
            assert_eq!(fill_color(t), FILL_RGB, "fill_color({t}) 应恒为纯色");
        }
        // 轨道底色仍混合灰（干净槽）
        let bg = [0.18f32, 0.18, 0.2];
        let t = track_color(bg, 0.36);
        assert!(approx(t[0], bg[0] + (TRACK_RGB[0] - bg[0]) * 0.36, 1e-6));

        // background_at（解析回退/真实背景基准）：填充内沿 x 与 y 多点全部 == FILL_RGB（无高光行/无描边/无内阴影）
        let mut p = base_params(0.0);
        p.fill_w = 70.0;
        let (tx, _tw, cy) = p.track;
        let x_mid = tx + 40.0; // 填充中段（远离两端圆头与轨道端）
        for dy in [-2.85f32, -2.5, -2.0, -1.0, 0.0, 1.0, 2.0, 2.5, 2.85] {
            for dx in [8.0f32, 20.0, 34.0, 48.0, 60.0] {
                let c = background_at(&p, tx + dx, cy + dy, 0.36);
                assert_eq!(c, FILL_RGB, "填充内 ({dx},{dy}) 应纯色（无高光/渐变/描边）");
            }
        }
        // 顶部 1 DIP 内无白色高亮行（旧 v0.11.2 的 0.45 白高光已删）：顶边内 0.2 DIP 与中心同色
        let top_in = background_at(&p, x_mid, cy - 2.8, 0.36);
        let center = background_at(&p, x_mid, cy, 0.36);
        assert_eq!(top_in, center, "填充顶部不应有高光行");
        assert!(top_in[0] < 0.02, "填充顶部不应发白: {top_in:?}");
        // 圆头端保留：填充右端（fill 终点）内 2.5 DIP 蓝，圆头外（+1.5 DIP）回到轨道/行底
        let in_end = background_at(&p, tx + 70.0 - 2.5, cy, 0.36);
        assert_eq!(in_end, FILL_RGB, "圆头端内仍为蓝");
        let out_end = background_at(&p, tx + 70.0 + 1.2, cy, 0.36);
        assert!(out_end[2] - out_end[0] < 0.12, "填充终点外应为轨道灰: {out_end:?}");
    }

    /// v0.11.2 无外扩光晕：填充/轨道外 9 DIP 处背景 == 行底（逐分量）；填充内部仍是蓝。
    #[test]
    fn background_has_no_outer_glow() {
        let mut p = base_params(0.0);
        p.fill_w = 70.0;
        let (tx, tw, cy) = p.track;
        // 轨道上方 9 DIP / 下方 9 DIP：裸行底（无蓝晕）
        for dy in [-9.0f32, 9.0, -12.0, 12.0] {
            let c = background_at(&p, tx + 12.0, cy + dy, 0.36);
            for k in 0..3 {
                assert!(approx(c[k], p.bg[k], 1e-5), "dy={dy} k={k}: {c:?} != {:?}", p.bg);
            }
        }
        // 填充区域（轨道内、y=cy）为蓝：b 明显 > r
        let c = background_at(&p, tx + 12.0, cy, 0.36);
        assert!(c[2] > c[0] + 0.4, "填充应为蓝: {c:?}");
        // 轨道空白段（x=tx+tw-6）为混合灰：b - r 小（非蓝）
        let c = background_at(&p, tx + tw - 6.0, cy, 0.36);
        assert!(c[2] - c[0] < 0.12, "空白轨道不应蓝: {c:?}");
        // 无 glow 常量/分支：填充外侧 3 DIP 处也 == 行底
        let c = background_at(&p, tx + 12.0, cy - 6.0, 0.36);
        for k in 0..3 {
            assert!(approx(c[k], p.bg[k], 1e-5));
        }
    }

    /// 发丝线是**局部弧**：亮弧 ~45–55%、暗弧 ~35–45%、并集 <100%、右下与顶中存在 gap。
    #[test]
    fn hairline_arcs_are_local_not_full_ring() {
        const N: usize = 120;
        let (mut light_cov, mut dark_cov, mut both_cov, mut gap) = (0usize, 0usize, 0usize, 0usize);
        let (mut lmax, mut dmax) = (0.0f32, 0.0f32);
        for k in 0..N {
            let a = k as f32 / N as f32 * std::f32::consts::TAU - std::f32::consts::PI;
            let (l, d) = hairline_weights(a.cos(), a.sin());
            lmax = lmax.max(l);
            dmax = dmax.max(d);
            let lb = l > 0.12;
            let db = d > 0.12;
            if lb {
                light_cov += 1;
            }
            if db {
                dark_cov += 1;
            }
            if lb || db {
                both_cov += 1;
            }
            if l < 0.06 && d < 0.06 {
                gap += 1;
            }
        }
        let lf = light_cov as f32 / N as f32;
        let df = dark_cov as f32 / N as f32;
        let uf = both_cov as f32 / N as f32;
        assert!((0.45..=0.55).contains(&lf), "亮弧覆盖应 45–55%: {lf}（{light_cov}/{N}）");
        assert!((0.35..=0.45).contains(&df), "暗弧覆盖应 35–45%: {df}（{dark_cov}/{N}）");
        assert!(uf < 0.98, "亮暗并集 <100%（非整圈）: {uf}");
        assert!(gap >= 2, "应存在 gap（双低角度）: {gap}/{N}");
        assert!(lmax > 0.95 && dmax > 0.95, "弧峰值应达到 1: {lmax}/{dmax}");
        // 参考图2 方向：左下(135°)亮、左(180°)亮、右侧(0°/-45°)暗、顶中(-90°)双低、右下(≈56°)双低。
        let (l, d) = hairline_weights(135f32.to_radians().cos(), 135f32.to_radians().sin());
        assert!(l > 0.8 && d < 0.01, "左下应亮: l={l} d={d}");
        let (l, _d) = hairline_weights(-1.0, 0.0);
        assert!(l > 0.85, "左侧应亮: l={l}");
        let (l, d) = hairline_weights(0.0, 0.0);
        assert_eq!((l, d), (0.0, 0.0), "零法线退化");
        let (l, d) = hairline_weights(1.0, 0.0);
        assert!(d > 0.8 && l < 0.01, "右侧应暗: l={l} d={d}");
        let (l, d) = hairline_weights((-45f32).to_radians().cos(), (-45f32).to_radians().sin());
        assert!(d > 0.7 && l < 0.01, "右上应暗: l={l} d={d}");
        let (l, d) = hairline_weights(0.0, -1.0);
        assert!(l < 0.06 && d < 0.06, "顶中应为 gap: l={l} d={d}");
        let (l, d) = hairline_weights(56.25f32.to_radians().cos(), 56.25f32.to_radians().sin());
        assert!(l < 0.06 && d < 0.06, "右下(≈56°)应为 gap: l={l} d={d}");
    }

    /// 静止白胶囊的暗发丝也是局部弧：只覆盖底/右下（约 1/3 周长），顶/右为 0。
    #[test]
    fn rest_dark_hairline_is_local_bottom_arc() {
        const N: usize = 64;
        let mut cov = 0usize;
        for k in 0..N {
            let a = k as f32 / N as f32 * std::f32::consts::TAU - std::f32::consts::PI;
            if rest_dark_weight(a.cos(), a.sin()) > 0.12 {
                cov += 1;
            }
        }
        let f = cov as f32 / N as f32;
        assert!((0.25..=0.45).contains(&f), "静止暗发丝应约 25–45% 周长: {f}（{cov}/{N}）");
        assert!(rest_dark_weight(0.0, -1.0) < 0.05, "顶部无暗发丝");
        assert!(rest_dark_weight(-1.0, 0.0) < 0.05, "左侧无暗发丝");
        assert!(rest_dark_weight(0.0, 1.0) > 0.8, "底部有暗发丝");
        assert!(rest_dark_weight(0.7, 0.7) > 0.3, "右下有暗发丝");
    }

    fn base_params(press: f32) -> ThumbParams {
        ThumbParams {
            dark: true,
            dpi: 1.5,
            center: (501.0, 150.0),
            press,
            hover: 0.0,
            track: (431.0, 140.0, 150.0),
            fill_w: 70.0,
            bg: [0.18, 0.18, 0.2],
            bg_hash: 0,
        }
    }

    /// 统计：不透明区（a>0.5）包围盒、中心色/alpha、左右边缘色。
    fn stats(img: &ThumbImage) -> (usize, usize, usize, usize, [f32; 3], f32, [f32; 3], [f32; 3]) {
        let (w, h) = (img.w as usize, img.h as usize);
        let px = |x: usize, y: usize| -> (f32, f32, f32, f32) {
            let i = (y * w + x) * 4;
            (
                img.pixels[i + 2] as f32 / 255.0,
                img.pixels[i + 1] as f32 / 255.0,
                img.pixels[i] as f32 / 255.0,
                img.pixels[i + 3] as f32 / 255.0,
            )
        };
        let mut minx = w;
        let mut maxx = 0usize;
        let mut miny = h;
        let mut maxy = 0usize;
        for y in 0..h {
            for x in 0..w {
                let a = px(x, y).3;
                if a > 0.5 {
                    minx = minx.min(x);
                    maxx = maxx.max(x);
                    miny = miny.min(y);
                    maxy = maxy.max(y);
                }
            }
        }
        let cxp = (w / 2).min(w - 1);
        let cyp = (h / 2).min(h - 1);
        let center = px(cxp, cyp);
        let midy = (miny + maxy) / 2;
        let lx = (minx + 1).min(w - 1);
        let rx = (maxx.saturating_sub(1)).min(w - 1);
        let le = px(lx, midy);
        let re = px(rx, midy);
        (
            minx,
            maxx,
            miny,
            maxy,
            [center.0, center.1, center.2],
            center.3,
            [le.0, le.1, le.2],
            [re.0, re.1, re.2],
        )
    }

    /// 像素在窗口坐标（DIP）处的预乘 RGBA（0..1；取最近设备像素）。
    fn pixel_at(img: &ThumbImage, dip_x: f32, dip_y: f32) -> (f32, f32, f32, f32) {
        let dpi = 1.5f32;
        let x = ((dip_x * dpi).floor() as i32 - img.origin_dev.0).clamp(0, img.w as i32 - 1) as usize;
        let y = ((dip_y * dpi).floor() as i32 - img.origin_dev.1).clamp(0, img.h as i32 - 1) as usize;
        let i = (y * img.w as usize + x) * 4;
        (
            img.pixels[i + 2] as f32 / 255.0,
            img.pixels[i + 1] as f32 / 255.0,
            img.pixels[i] as f32 / 255.0,
            img.pixels[i + 3] as f32 / 255.0,
        )
    }

    /// 静止 = 实心纯白胶囊：40→36×22（54×33 px@150%）、中线近纯白、无折射色散、无蓝、底/右下发丝。
    #[test]
    fn rest_thumb_is_pure_white_capsule() {
        let img = render_liquid_thumb(&base_params(0.0), None);
        let (minx, maxx, miny, maxy, center, ca, le, re) = stats(&img);
        let bw = (maxx - minx + 1) as f32;
        let bh = (maxy - miny + 1) as f32;
        // 36×22 DIP ×1.5 = 54×33 px（允许 AA ±4）
        assert!(approx(bw, 54.0, 4.0), "静止宽应 ≈54 px（36 DIP）: {bw}");
        assert!(approx(bh, 33.0, 4.0), "静止高应 ≈33 px（22 DIP）: {bh}");
        assert!(bw > bh * 1.4, "是胶囊不是圆点: {bw}x{bh}");
        // 中心：纯白且不透明（无折射/无染色/无蓝）
        assert!(ca > 0.98, "中心不透明: {ca}");
        assert!(center[0] >= 0.99 && center[1] >= 0.99 && center[2] >= 0.98, "中心近纯白: {center:?}");
        assert!(center[2] - center[0] <= 0.02, "静止不能带蓝/色散: {center:?}");
        // 中线（中心行）不透明像素：RGB ≥ 250/255 的占比 ≥ 95%
        let w = img.w as usize;
        let cyp = img.h as usize / 2;
        let (mut n, mut white) = (0usize, 0usize);
        for x in 0..w {
            let i = (cyp * w + x) * 4;
            let a = img.pixels[i + 3];
            if a > 200 {
                n += 1;
                let r = img.pixels[i + 2];
                let g = img.pixels[i + 1];
                let b = img.pixels[i];
                if r >= 250 && g >= 250 && b >= 248 {
                    white += 1;
                }
            }
        }
        assert!(n > 40, "中线不透明像素过少: {n}");
        let ratio = white as f32 / n as f32;
        assert!(ratio >= 0.95, "中线近纯白占比应 ≥95%: {ratio:.3}（{white}/{n}）");
        // 白色磨砂玻璃（真实/解析背景）：最外 1 px 允许极轻透色（左缘透出蓝填充/右缘透出灰轨），
        // 但肉眼仍是白胶囊、离边 3 DIP 内几乎纯白、不显出蓝轨。
        for (name, c) in [("left", le), ("right", re)] {
            assert!(c[0] > 0.86 && c[1] > 0.86 && c[2] > 0.86, "{name} 边缘应近白（仅极轻透色）: {c:?}");
        }
        assert!(
            le[2] - le[0] > 0.015 && le[2] - le[0] < 0.11,
            "左缘应极轻偏蓝（透出填充，不能是蓝轨）: {le:?}"
        );
        assert!(re[2] - re[0] < 0.03, "右缘不应偏蓝: {re:?}");
        let edge_diff = (le[0] - re[0]).abs() + (le[1] - re[1]).abs() + (le[2] - re[2]).abs();
        assert!(edge_diff < 0.14, "静止左右边缘不应有强色散边: {le:?} vs {re:?}");
        // 离边 3 DIP（中线内）近纯白且不显蓝轨
        for (name, c) in [
            ("inner-left", pixel_at(&img, 501.0 - 15.0, 150.0)),
            ("inner-right", pixel_at(&img, 501.0 + 15.0, 150.0)),
        ] {
            assert!(
                c.0 >= 0.96 && c.2 - c.0 <= 0.035,
                "{name} 离边 3 DIP 应近纯白/不显蓝轨: {c:?}"
            );
        }
        // 底部微降：胶囊底部（中心下方 ~9.5 DIP）比中心略暗（#F3F4F6 方向），但仍很亮。
        let bottom = pixel_at(&img, 501.0, 150.0 + 9.2);
        assert!(bottom.0 < center[0] + 0.001 && bottom.0 > 0.88, "底部应微降且仍亮: {bottom:?}");
        // 无外扩 glow：胶囊上方 9 DIP 处 alpha≈0 且非蓝；下方 12 DIP 处仅极轻投影（≤0.25）且非蓝
        let above = pixel_at(&img, 501.0, 150.0 - 11.0 - 7.0);
        assert!(above.3 <= 0.02, "静止上方不应有光/影: {above:?}");
        let below = pixel_at(&img, 501.0, 150.0 + 11.0 + 8.0);
        assert!(below.3 <= 0.30, "静止下方仅轻投影: {below:?}");
        assert!(below.2 - below.0 < 0.03, "投影不应带蓝: {below:?}");
    }

    /// 按下 = 玻璃气泡：≈54×33 DIP（81×50 px@150%）、能折射蓝填充、有明暗/色散、发丝局部。
    #[test]
    fn pressed_thumb_is_glass_bubble_with_refracted_fill() {
        let rest = render_liquid_thumb(&base_params(0.0), None);
        let press = render_liquid_thumb(&base_params(1.0), None);
        let (rminx, rmaxx, rminy, rmaxy, _rc, _ra, _rle, _rre) = stats(&rest);
        let (pminx, pmaxx, pminy, pmaxy, _pcenter, pca, _ple, _pre) = stats(&press);
        let rw = (rmaxx - rminx + 1) as f32;
        let rh = (rmaxy - rminy + 1) as f32;
        let pw = (pmaxx - pminx + 1) as f32;
        let ph = (pmaxy - pminy + 1) as f32;
        assert!(approx(pw, 81.0, 7.0), "按下宽应 ≈81 px（54 DIP）: {pw}");
        assert!(approx(ph, 50.0, 6.0), "按下高应 ≈50 px（33 DIP）: {ph}");
        assert!(pw > rw * 1.35 && ph > rh * 1.35, "按压缩放 ≈1.5×: rest {rw}x{rh} press {pw}x{ph}");
        assert!(pca > 0.95, "按下中心仍不透明: {pca}");
        // 蓝填充被折射进气泡左半部（中心行以下/左缘）：统计气泡内蓝色像素（b - r > 0.15）
        let (w, h) = (press.w as usize, press.h as usize);
        let mut blue = 0usize;
        let mut blue_cols = vec![0usize; w];
        let mut lum_min = 1.0f32;
        let mut lum_max = 0.0f32;
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let a = press.pixels[i + 3] as f32 / 255.0;
                if a < 0.6 {
                    continue;
                }
                let b = press.pixels[i] as f32 / 255.0;
                let r = press.pixels[i + 2] as f32 / 255.0;
                let g = press.pixels[i + 1] as f32 / 255.0;
                if b - r > 0.15 && b > 0.35 {
                    blue += 1;
                    blue_cols[x] += 1;
                }
                let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                // 只统计胶囊内部（离包围盒边缘 ≥3 px）
                if x > pminx + 3 && x < pmaxx - 3 && y > pminy + 3 && y < pmaxy - 3 {
                    lum_min = lum_min.min(lum);
                    lum_max = lum_max.max(lum);
                }
            }
        }
        assert!(blue > 260, "气泡内应有明显蓝色填充（折射进入）: {blue} px");
        // 折射放大：气泡左缘附近某列的蓝色带高度 ≥ 轨道高（9 px）+ 3（透镜把蓝带竖向拉宽）
        let max_col = *blue_cols.iter().max().unwrap_or(&0);
        assert!(max_col >= 12, "左缘蓝色带应被透镜放大（≥12 px，轨道 9 px）: max_col={max_col}");
        // 玻璃体明暗层次：内部亮度跨度明显（顶亮底暗 + 蓝/黑/高光）
        assert!(lum_max - lum_min > 0.25, "气泡应有明暗层次: {lum_min}..{lum_max}");
        // 中央区域不是纯白（与 rest 区分）：中心行右侧（非蓝）应偏暗/灰而非 250+
        let mid_y = press.h as f32 * 0.5;
        let right_pt = pixel_at(&press, 501.0 + 13.0, 150.0 - 0.5);
        assert!(
            right_pt.0 < 0.80 || right_pt.2 < 0.80,
            "按下气泡右半应为暗玻璃/轨道色，不是纯白: {right_pt:?} mid_y={mid_y}"
        );
        // 受光侧（左下）比背光侧（右）亮：取边缘内 1.2 DIP 采样
        let left_lo = pixel_at(&press, 501.0 - 26.5, 150.0 + 3.0);
        let right_hi = pixel_at(&press, 501.0 + 26.5, 150.0 - 3.0);
        let lum = |c: (f32, f32, f32, f32)| 0.2126 * c.0 + 0.7152 * c.1 + 0.0722 * c.2;
        assert!(
            lum(left_lo) > lum(right_hi) + 0.05,
            "受光侧(左下)应比背光侧(右上)亮: left={left_lo:?} right={right_hi:?}"
        );
        // 色散：亮弧/边缘处 R/G/B 不同（非灰）：取亮弧上一点，通道差 > 0.03
        let edge = pixel_at(&press, 501.0 - 26.8, 150.0 - 0.5);
        let spread = (edge.0 - edge.1).abs() + (edge.1 - edge.2).abs() + (edge.0 - edge.2).abs();
        assert!(spread > 0.03, "边缘应有色散/折射色差: {edge:?} spread={spread}");
    }

    /// 深/浅两套：静止都是纯白；按下都保留蓝填充（浅色不压黑）。
    #[test]
    fn light_and_dark_themes_keep_white_rest_and_visible_blue_glass() {
        for dark in [true, false] {
            let mut rest = base_params(0.0);
            rest.dark = dark;
            if !dark {
                // 浅色主题：行底为浅卡（#F7F8FA 附近）
                rest.bg = [0.97, 0.972, 0.98];
            }
            let img = render_liquid_thumb(&rest, None);
            let (.., center, ca, _le, _re) = stats(&img);
            assert!(ca > 0.98 && center[0] > 0.98 && center[1] > 0.98, "dark={dark} 静止中心应纯白: {center:?}");
            let mut press = base_params(1.0);
            press.dark = dark;
            if !dark {
                press.bg = [0.97, 0.972, 0.98];
            }
            let img = render_liquid_thumb(&press, None);
            let (w, h) = (img.w as usize, img.h as usize);
            let mut blue = 0usize;
            let mut sum_lum = 0.0f32;
            let mut n = 0usize;
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) * 4;
                    let a = img.pixels[i + 3] as f32 / 255.0;
                    if a < 0.6 {
                        continue;
                    }
                    let b = img.pixels[i] as f32 / 255.0;
                    let r = img.pixels[i + 2] as f32 / 255.0;
                    let g = img.pixels[i + 1] as f32 / 255.0;
                    if b - r > 0.15 && b > 0.35 {
                        blue += 1;
                    }
                    sum_lum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    n += 1;
                }
            }
            assert!(blue > 260, "dark={dark} 按下应有明显蓝填充: {blue}");
            let avg = sum_lum / n.max(1) as f32;
            if dark {
                assert!(avg < 0.55, "dark 按下应为暗玻璃: avg={avg}");
            } else {
                // 浅色：浅色半透明玻璃 —— 平均亮度应明显高于深色，不能被压黑
                assert!(avg > 0.45, "light 按下不应被压黑: avg={avg}");
            }
        }
    }

    #[test]
    fn thumb_key_stable_when_static_and_changes_on_press_or_position() {
        let a = base_params(0.0);
        let b = base_params(0.0);
        assert_eq!(thumb_key(&a), thumb_key(&b), "静止参数相同 → key 相同（缓存命中）");
        let moved = ThumbParams { center: (503.0, 150.0), ..a };
        assert_ne!(thumb_key(&a), thumb_key(&moved), "位置变化 → 失效");
        assert_ne!(thumb_key(&a), thumb_key(&base_params(0.5)), "按压中 → 失效");
        let hovered = ThumbParams { hover: 1.0, ..a };
        assert_ne!(thumb_key(&a), thumb_key(&hovered), "hover 变化 → 失效");
        let darker = ThumbParams { dark: false, ..a };
        assert_ne!(thumb_key(&a), thumb_key(&darker), "主题变化 → 失效");
        // 结束态 press=0 的 key 与静止一致；与静止渲染逐字节相同（结束态=静态）。
        let end = ThumbParams { press: 0.0, ..base_params(0.0) };
        assert_eq!(thumb_key(&end), thumb_key(&a));
        let i1 = render_liquid_thumb(&a, None);
        let i2 = render_liquid_thumb(&end, None);
        assert_eq!(i1.pixels, i2.pixels, "press=0 与静止逐字节相同");
    }

    #[test]
    fn image_region_covers_scaled_thumb_and_shadow() {
        let rest = base_params(0.0);
        let (w, h, origin) = thumb_image_size(&rest);
        assert!(w > 70 && h > 55, "静止位图需容纳 36×22 + 轻投影: {w}x{h}");
        let (w2, h2, origin2) = thumb_image_size(&base_params(1.0));
        assert!(w2 > w && h2 > h, "按下位图更大: {w2}x{h2}");
        assert!(w2 <= 170 && h2 <= 140, "按下位图不应过大: {w2}x{h2}");
        // 区域中心 = thumb 中心（±1.5 device px）；原点对称。
        assert!(approx(origin.0 as f32 + w as f32 * 0.5, 501.0 * 1.5, 1.5));
        assert!(approx(origin.1 as f32 + h as f32 * 0.5, 150.0 * 1.5, 1.5));
        assert!(approx(origin2.0 as f32 + w2 as f32 * 0.5, 501.0 * 1.5, 1.5));
        // dark 静止：88×66；按下：120×90（投影收紧后；light 按下 134×102）
        assert!(approx(w as f32, 88.0, 6.0) && approx(h as f32, 66.0, 6.0), "静止位图: {w}x{h}");
        assert!(approx(w2 as f32, 120.0, 8.0) && approx(h2 as f32, 90.0, 8.0), "按下位图: {w2}x{h2}");
        let mut light = base_params(1.0);
        light.dark = false;
        let (w3, h3, _) = thumb_image_size(&light);
        assert!(approx(w3 as f32, 134.0, 8.0) && approx(h3 as f32, 102.0, 8.0), "浅色按下位图: {w3}x{h3}");
    }

    /// v0.11.3 方向光（对齐岛 shader lightDir=(-0.55,-0.75,0.42)）：左上受光强（facing/dirBoost/spec）、
    /// 右下弱、中心 rimLine=0、边缘 fresnel > 中心。
    #[test]
    fn directional_light_follows_island_light_dir() {
        let (fx, db_hi, spec_hi, fres_edge, rim_edge) = directional_light(-0.59, -0.81, 0.5, 10.0);
        assert!(fx > 0.98 && db_hi > 0.98, "左上受光: facing={fx} boost={db_hi}");
        assert!(spec_hi > 0.85, "左上 spec 强: {spec_hi}");
        assert!(fres_edge > 0.1 && rim_edge > 0.7, "边缘 fresnel/rim: {fres_edge} {rim_edge}");
        let (fx2, db_lo, spec_lo, _f2, _r2) = directional_light(0.59, 0.81, 0.5, 10.0);
        assert!(fx2 < 0.01 && db_lo < 0.57, "右下背光: {fx2} {db_lo}");
        assert!(spec_lo < 0.05, "右下 spec 弱: {spec_lo}");
        let (_, _, _, f_center, rim_center) = directional_light(-0.59, -0.81, 4.0, 10.0);
        assert_eq!(rim_center, 0.0, "离边 ≥2 DIP rimLine=0");
        assert!(f_center < fres_edge, "边缘 fresnel > 中心: {f_center} vs {fres_edge}");
    }

    /// v0.11.3 真实背景采样：注入纯红背景 → 按下玻璃中心明显偏红、rest 主体仍纯白仅最外 1 px 微红；
    /// 解析回退（None）中心不偏红 → 证明真实像素确实进入折射/玻璃体（不是解析背景）。
    #[test]
    fn real_bg_sample_is_used_by_glass_and_rest() {
        // pressed：整块包围盒=纯红
        let p = base_params(1.0);
        let (w, h, origin) = thumb_image_size(&p);
        let red = BgSample { origin, w, h, rgb: vec![[255, 0, 0]; (w * h) as usize] };
        let img = render_liquid_thumb(&p, Some(&red));
        let (.., center, ca, _le, _re) = stats(&img);
        assert!(ca > 0.95, "按下中心不透明");
        assert!(
            center[0] > center[1] + 0.20 && center[0] > center[2] + 0.18,
            "真实红背景应被玻璃透出/染色为红: {center:?}"
        );
        let fb = render_liquid_thumb(&p, None);
        let (.., fc, _fa, _fl, _fr) = stats(&fb);
        assert!(fc[0] <= fc[2] + 0.06, "解析回退中心不应偏红: {fc:?}");
        // rest：纯红背景 → 主体仍纯白；最外 1 px 极轻红透色
        let p0 = base_params(0.0);
        let (w0, h0, o0) = thumb_image_size(&p0);
        let red0 = BgSample { origin: o0, w: w0, h: h0, rgb: vec![[255, 0, 0]; (w0 * h0) as usize] };
        let r = render_liquid_thumb(&p0, Some(&red0));
        let (.., rc, rca, rle, _rre) = stats(&r);
        assert!(rca > 0.97, "rest 中心不透明");
        assert!(
            rc[0] > 0.985 && rc[1] > 0.985 && rc[2] > 0.985,
            "rest 主体仍近纯白（红背景不能把它染红）: {rc:?}"
        );
        assert!(rle[0] > rle[1] + 0.01, "rest 最外 1 px 应有极轻红透色（真实背景磨砂）: {rle:?}");
        assert!(rle[1] > 0.90 && rle[2] > 0.90, "rest 边缘仍近白: {rle:?}");
    }

    /// v0.11.3 真实采样 vs 解析回退一致性：把解析背景按「真实采样格式」喂入，应与 None 回退近似一致。
    #[test]
    fn analytic_fallback_matches_sampled_analytic_bg() {
        let mut worst_mean = 0.0f64;
        for press in [0.0f32, 0.5, 1.0] {
            let p = base_params(press);
            let (w, h, origin) = thumb_image_size(&p);
            let mut rgb = Vec::with_capacity((w * h) as usize);
            for py in 0..h {
                for px in 0..w {
                    let x = (origin.0 as f32 + px as f32 + 0.5) / p.dpi;
                    let y = (origin.1 as f32 + py as f32 + 0.5) / p.dpi;
                    let c = background_at(&p, x, y, 0.36);
                    rgb.push([
                        (c[0] * 255.0).round() as u8,
                        (c[1] * 255.0).round() as u8,
                        (c[2] * 255.0).round() as u8,
                    ]);
                }
            }
            let sample = BgSample { origin, w, h, rgb };
            let a = render_liquid_thumb(&p, Some(&sample));
            let b = render_liquid_thumb(&p, None);
            assert_eq!(a.pixels.len(), b.pixels.len());
            let mut sum = 0.0f64;
            let mut n = 0usize;
            let mut mx = 0i32;
            for (x, y) in a.pixels.iter().zip(b.pixels.iter()) {
                let d = (*x as i32 - *y as i32).abs();
                sum += d as f64;
                n += 1;
                mx = mx.max(d);
            }
            let mean = sum / n as f64;
            worst_mean = worst_mean.max(mean);
            assert!(mean < 6.0, "press={press} 采样 vs 解析回退平均差应小: {mean:.2}");
            assert!(mx <= 96, "press={press} 局部差（轨道/填充边缘）有界: {mx}");
        }
        assert!(worst_mean < 6.0, "worst mean {worst_mean:.2}");
    }

    /// v0.11.3 背景哈希并入缓存 key：背景像素任何变化 → key 失效；回退（0）与真实采样不同。
    #[test]
    fn bg_hash_participates_in_cache_key() {
        let a = base_params(0.0);
        let b = ThumbParams { bg_hash: 0x1234_5678, ..a };
        assert_ne!(thumb_key(&a), thumb_key(&b), "bg 哈希变化 → key 失效");
        let s1 = BgSample { origin: (0, 0), w: 2, h: 1, rgb: vec![[1, 2, 3], [4, 5, 6]] };
        let s2 = BgSample { origin: (0, 0), w: 2, h: 1, rgb: vec![[1, 2, 3], [4, 5, 7]] };
        assert_ne!(bg_sample_hash(&s1), bg_sample_hash(&s2), "单像素变化 → 哈希变化");
        assert_eq!(bg_sample_hash(&s1), bg_sample_hash(&s1.clone()), "确定性");
        assert_ne!(bg_sample_hash(&s1), 0, "真实采样哈希非 0（区别于回退 0）");
    }

    /// v0.11.5：岛式圆角超椭圆 SDF/法线（r=11, n=2.1，两头圆）——
    /// 轴点/平边/角点边界；距离归一化；解析法线；与胶囊对比（仅略饱满 0.02–0.35 DIP；旧 n=3.0314 偏方）。
    #[test]
    fn squircle_sdf_normals_and_shape_vs_capsule() {
        let half = (18.0f32, 11.0f32);
        let r = THUMB_R;
        let n = SQUIRCLE_N;
        assert!(approx(n, 2.1, 1e-6), "n = 2.1（参考 profile 拟合，两头圆）");
        // 边界：轴点 / 平边 / 平边两端 / 端头
        for p in [
            (18.0, 0.0),
            (-18.0, 0.0),
            (0.0, 11.0),
            (0.0, -11.0),
            (7.0, 11.0),
            (-7.0, 11.0),
            (7.0, -11.0),
        ] {
            let d = sd_squircle(p, half, r, n);
            assert!(approx(d, 0.0, 1e-3), "边界点 {p:?} d={d}");
        }
        assert!(approx(sd_squircle((0.0, 0.0), half, r, n), -11.0, 1e-4), "中心深度 -11");
        assert!(approx(sd_squircle((21.0, 0.0), half, r, n), 3.0, 1e-4), "端外 3 DIP");
        assert!(approx(sd_squircle((0.0, 14.0), half, r, n), 3.0, 1e-4), "顶外 3 DIP");
        // 边界点（n=2.1）：x=14 → y≈8.71；肩部 x@y=9≈13.62（目标 13.4–14.0）
        let y14 = {
            let (mut lo, mut hi) = (0.0f32, 11.0f32);
            for _ in 0..42 {
                let mid = (lo + hi) / 2.0;
                if sd_squircle((14.0, mid), half, r, n) <= 0.0 {
                    lo = mid
                } else {
                    hi = mid
                }
            }
            lo
        };
        assert!(approx(y14, 8.71, 0.08), "x=14 边界 y≈8.71: {y14}");
        let sh = {
            let (mut lo, mut hi) = (0.0f32, 18.0f32);
            for _ in 0..42 {
                let mid = (lo + hi) / 2.0;
                if sd_squircle((mid, 9.0), half, r, n) <= 0.0 {
                    lo = mid
                } else {
                    hi = mid
                }
            }
            lo
        };
        assert!((13.45..=13.85).contains(&sh), "肩部 x@y=9 ≈13.62（目标 13.4–14.0）: {sh}");
        // 与胶囊对比：仅略饱满（(14,8.71) 胶囊在外、超椭圆在边界）；不再像旧 n=3.0314 那样方
        assert!(
            sd_rounded_rect((14.0, 8.71), half, r) > 0.1,
            "胶囊在 (14,8.71) 外: {}",
            sd_rounded_rect((14.0, 8.71), half, r)
        );
        assert!(sd_squircle((14.0, 8.71), half, r, n).abs() < 0.1);
        // 45° 半径：超椭圆 ≈14.87 DIP vs 胶囊 14.77（+0.10；旧 n=3.0314 为 15.34）
        let (mut r_sq, mut r_cap) = (0.0f32, 0.0f32);
        for k in 1..=400 {
            let t = k as f32 * 0.05;
            let p = (t * 0.707_106_78, t * 0.707_106_78);
            if sd_squircle(p, half, r, n) <= 0.0 {
                r_sq = (p.0 * p.0 + p.1 * p.1).sqrt();
            }
            if sd_rounded_rect(p, half, r) <= 0.0 {
                r_cap = (p.0 * p.0 + p.1 * p.1).sqrt();
            }
        }
        assert!(approx(r_sq, 14.87, 0.12), "45° 半径 ≈14.87: {r_sq}");
        assert!(approx(r_cap, 14.77, 0.12), "胶囊 45° ≈14.77: {r_cap}");
        let diff = r_sq - r_cap;
        assert!((0.02..=0.35).contains(&diff), "应仅比胶囊略饱满（0.02–0.35 DIP）: {diff}");
        // 法线：顶/底/端轴向；角区解析方向；单位；中心对称；中心退化 0
        let g = grad_sd_squircle((0.0, 10.0), half, r, n);
        assert!(approx(g.0, 0.0, 1e-3) && approx(g.1, 1.0, 1e-3), "顶法线: {g:?}");
        let g = grad_sd_squircle((0.0, -10.0), half, r, n);
        assert!(approx(g.1, -1.0, 1e-3), "底法线: {g:?}");
        let g = grad_sd_squircle((17.0, 0.0), half, r, n);
        assert!(approx(g.0, 1.0, 1e-3) && approx(g.1, 0.0, 1e-3), "端法线: {g:?}");
        let g = grad_sd_squircle((17.0, 5.0), half, r, n);
        assert!(g.0 > 0.8 && g.1 > 0.1 && g.0 > g.1, "肩部法线偏 +x: {g:?}");
        assert!(approx(g.0 * g.0 + g.1 * g.1, 1.0, 1e-3), "单位法线");
        let g = grad_sd_squircle((14.0, 8.71), half, r, n);
        assert!(g.0 > 0.0 && g.1 > 0.5 && g.1 > g.0, "角区法线偏 +y: {g:?}");
        let g2 = grad_sd_squircle((-14.0, -8.71), half, r, n);
        assert!(approx(g2.0, -g.0, 1e-3) && approx(g2.1, -g.1, 1e-3), "中心对称法线");
        let gc = grad_sd_squircle((0.0, 0.0), half, r, n);
        assert!(gc.0 == 0.0 && gc.1 == 0.0, "中心退化法线 0");
        // 平边→角区连续（沿顶边 y=11 扫 x）；深度有限、无跳变
        let mut prev = sd_squircle((0.0, 11.0), half, r, n);
        for k in 1..=180 {
            let x = k as f32 * 0.1;
            let d = sd_squircle((x, 11.0), half, r, n);
            assert!(d.is_finite() && (d - prev).abs() < 0.4, "x={x} 跳变 {prev}->{d}");
            prev = d;
        }
        // 深度归一化：角点 (18,11) 的 SDF 距离 ≈4.4 DIP（n=2.1 圆端；旧 n=3.03 为 3.21）
        let d_corner = sd_squircle((18.0, 11.0), half, r, n);
        assert!((4.1..=4.6).contains(&d_corner), "角点距离 ≈4.4 DIP: {d_corner}");
    }

    /// v0.11.5：参考 profile 拟合 —— 岛式 n=2.1 归一化轮廓 vs 参考实测（a=55,b=35.5）。
    /// 目标：r45 14.7–15.0、肩部 13.4–14.0、30/45/60 区间、RMS 明显小于旧 n=3.0314 且接近胶囊下限。
    #[test]
    fn profile_matches_reference_round_ends() {
        let half = (18.0f32, 11.0f32);
        let r = THUMB_R;
        let refp: [(f32, f32, f32); 5] = [
            (15.0, 0.955, 0.396),
            (30.0, 0.809, 0.724),
            (45.0, 0.600, 0.930),
            (60.0, 0.367, 0.986),
            (75.0, 0.175, 1.014),
        ];
        let profile = |n: f32, ang: f32| -> (f32, f32) {
            let a = ang.to_radians();
            let (dx, dy) = (a.cos(), a.sin());
            let (mut lo, mut hi) = (0.0f32, 30.0f32);
            for _ in 0..50 {
                let mid = (lo + hi) / 2.0;
                if sd_squircle((dx * mid, dy * mid), half, r, n) <= 0.0 {
                    lo = mid
                } else {
                    hi = mid
                }
            }
            (dx * lo / half.0, dy * lo / half.1)
        };
        let rms = |n: f32| -> f32 {
            let e: f32 = refp
                .iter()
                .map(|(ang, rx, ry)| {
                    let (x, y) = profile(n, *ang);
                    (x - rx).powi(2) + (y - ry).powi(2)
                })
                .sum();
            (e / refp.len() as f32).sqrt()
        };
        let rms_new = rms(SQUIRCLE_N);
        let rms_old = rms(3.031_433_133_020_796_4);
        let rms_capsule = rms(2.0);
        assert!(rms_new < 0.035, "n=2.1 RMS≈0.026 <0.035: {rms_new}");
        assert!(
            rms_new < rms_old * 0.6,
            "应明显小于旧 n=3.0314（≈0.0585）: {rms_new} vs {rms_old}"
        );
        assert!(
            rms_new < rms_capsule + 0.006,
            "接近胶囊下限（≈0.0238）: {rms_new} vs {rms_capsule}"
        );
        let p30 = profile(SQUIRCLE_N, 30.0);
        let p45 = profile(SQUIRCLE_N, 45.0);
        let p60 = profile(SQUIRCLE_N, 60.0);
        assert!(p30.0 >= 0.79 && p30.0 <= 0.815, "30° x: {p30:?}");
        assert!(p30.1 >= 0.75 && p30.1 <= 0.775, "30° y（参考 0.724；结构上略高）: {p30:?}");
        assert!(p45.0 >= 0.58 && p45.0 <= 0.60 && p45.1 >= 0.945 && p45.1 <= 0.965, "45°: {p45:?}");
        assert!(p60.0 >= 0.345 && p60.0 <= 0.36 && p60.1 >= 0.99, "60°（平顶结构恒 (0.353,1.0)）: {p60:?}");
        // 旧 n=3.0314 的肩部偏方（回归保护；旧 15.49、新 13.62、胶囊 13.32）
        let sh = |n: f32| -> f32 {
            let (mut lo, mut hi) = (0.0f32, 18.0f32);
            for _ in 0..42 {
                let mid = (lo + hi) / 2.0;
                if sd_squircle((mid, 9.0), half, r, n) <= 0.0 {
                    lo = mid
                } else {
                    hi = mid
                }
            }
            lo
        };
        assert!(sh(SQUIRCLE_N) < 13.85 && sh(SQUIRCLE_N) > 13.45, "肩部 13.62: {}", sh(SQUIRCLE_N));
        assert!(sh(3.0314) > 15.0, "旧 n 肩部 15.49（方）: {}", sh(3.0314));
    }

    /// v0.11.4：并行 vs 单线程输出逐字节相同（150% 小位图 & 300% 大位图；深/浅、静止/按下/过冲；真实背景路径）。
    #[test]
    fn parallel_and_single_thread_render_is_byte_identical() {
        for dark in [true, false] {
            for press in [0.0f32, 0.5, 1.0, 1.06] {
                let mut p = base_params(press);
                p.dark = dark;
                let (w, h, origin) = thumb_image_size(&p);
                let mut rgb = Vec::with_capacity((w * h) as usize);
                for py in 0..h {
                    for px in 0..w {
                        let x = (origin.0 as f32 + px as f32 + 0.5) / p.dpi;
                        let y = (origin.1 as f32 + py as f32 + 0.5) / p.dpi;
                        let c = background_at(&p, x, y, if dark { 0.36 } else { 0.32 });
                        rgb.push([
                            (c[0] * 255.0).round() as u8,
                            (c[1] * 255.0).round() as u8,
                            (c[2] * 255.0).round() as u8,
                        ]);
                    }
                }
                let sample = BgSample { origin, w, h, rgb };
                let a = render_thumb_impl(&p, Some(&sample), Some(1));
                let b = render_thumb_impl(&p, Some(&sample), Some(4));
                let c = render_thumb_impl(&p, Some(&sample), None);
                assert_eq!(
                    a.pixels, b.pixels,
                    "1 线程 vs 4 线程应逐字节相同 dark={dark} press={press}"
                );
                assert_eq!(a.pixels, c.pixels, "自动线程选择应=单线程 dark={dark} press={press}");
                assert_eq!((a.w, a.h, a.origin_dev), (b.w, b.h, b.origin_dev));
            }
        }
        // 300% 大位图：自动路径（dpi=3.0 ≥ PAR_MIN_DPI 且面积 ≥ PAR_MIN_PIXELS）应走并行，且与强制单线程逐字节相同
        let mut p = base_params(1.0);
        p.dpi = 3.0;
        let (w, h, origin) = thumb_image_size(&p);
        let mut rgb = Vec::with_capacity((w * h) as usize);
        for py in 0..h {
            for px in 0..w {
                let x = (origin.0 as f32 + px as f32 + 0.5) / p.dpi;
                let y = (origin.1 as f32 + py as f32 + 0.5) / p.dpi;
                let c = background_at(&p, x, y, 0.36);
                rgb.push([
                    (c[0] * 255.0).round() as u8,
                    (c[1] * 255.0).round() as u8,
                    (c[2] * 255.0).round() as u8,
                ]);
            }
        }
        let sample = BgSample { origin, w, h, rgb };
        let one = render_thumb_impl(&p, Some(&sample), Some(1));
        let auto = render_thumb_impl(&p, Some(&sample), None);
        let four = render_thumb_impl(&p, Some(&sample), Some(4));
        assert_eq!(one.pixels, auto.pixels, "300% 自动并行应=单线程（逐字节）");
        assert_eq!(one.pixels, four.pixels, "300% 4 线程应=单线程（逐字节）");
        assert!(
            (w as usize) * (h as usize) >= PAR_MIN_PIXELS,
            "300% 位图应达并行阈值: {w}x{h}"
        );
        // 重复渲染确定性
        let p = base_params(1.0);
        let a = render_liquid_thumb(&p, None);
        let b = render_liquid_thumb(&p, None);
        assert_eq!(a.pixels, b.pixels, "重复渲染应逐字节相同");
    }

    /// 性能基准（ignored；`cargo test --bin mland bench_thumb_render -- --ignored --nocapture`）：
    /// 150% 与 300% 几何（rest/press；单线程/自动并行），供 REPORT 记录（不做时序断言，避免 CI 抖动）。
    #[test]
    #[ignore]
    fn bench_thumb_render_150_and_300() {
        println!(
            "bench available_parallelism={:?}",
            std::thread::available_parallelism().map(|n| n.get())
        );
        let mut sp = Vec::new();
        for _ in 0..9 {
            let t0 = std::time::Instant::now();
            std::thread::scope(|sc| {
                for _ in 0..3 {
                    sc.spawn(|| std::hint::black_box(1u32));
                }
            });
            sp.push(t0.elapsed().as_secs_f32() * 1000.0);
        }
        sp.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("bench spawn3+scope med={:.2}ms min={:.2}ms", sp[sp.len() / 2], sp[0]);
        for (label, dpi) in [("150%", 1.5f32), ("300%", 3.0f32)] {
            for press in [0.0f32, 1.0f32] {
                let mut p = base_params(press);
                p.dpi = dpi;
                let (w, h, origin) = thumb_image_size(&p);
                let mut rgb = Vec::with_capacity((w * h) as usize);
                for py in 0..h {
                    for px in 0..w {
                        let x = (origin.0 as f32 + px as f32 + 0.5) / dpi;
                        let y = (origin.1 as f32 + py as f32 + 0.5) / dpi;
                        let c = background_at(&p, x, y, 0.36);
                        rgb.push([
                            (c[0] * 255.0).round() as u8,
                            (c[1] * 255.0).round() as u8,
                            (c[2] * 255.0).round() as u8,
                        ]);
                    }
                }
                let sample = BgSample { origin, w, h, rgb };
                for (thr, tname) in [
                    (Some(1usize), "1thr"),
                    (Some(2), "2thr"),
                    (Some(4), "4thr"),
                    (Some(8), "8thr"),
                    (None, "auto"),
                ] {
                    let mut times = Vec::new();
                    for _ in 0..9 {
                        let t0 = std::time::Instant::now();
                        let img = render_thumb_impl(&p, Some(&sample), thr);
                        std::hint::black_box(&img);
                        times.push(t0.elapsed().as_secs_f32() * 1000.0);
                    }
                    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    let med = times[times.len() / 2];
                    let avg = times.iter().sum::<f32>() / times.len() as f32;
                    println!(
                        "bench {label} press={press:.1} {tname}: {w}x{h} avg={avg:.2}ms med={med:.2}ms min={:.2}ms",
                        times[0]
                    );
                }
            }
        }
    }

    /// v0.11.5 性能优化等价性：① Snell 257 点 LUT vs 直接公式；② 胶囊（n=2）廉价阴影 SDF vs 精确 n=2.1 SDF 的阴影 alpha 差。
    #[test]
    fn perf_optimizations_are_visually_equivalent() {
        // ① Snell 位移因子 LUT（257 点线性插值）vs 直接公式
        let tab = build_snell_table();
        let mut max_d = 0.0f32;
        for k in 0..=640 {
            let bx = k as f32 / 640.0;
            let direct = snell_thin_factor(bx);
            let f = bx * 256.0;
            let i = (f.floor() as usize).min(255);
            let t = f - i as f32;
            let lut = tab[i] + (tab[i + 1] - tab[i]) * t;
            max_d = max_d.max((direct - lut).abs());
        }
        assert!(max_d < 0.12, "Snell LUT vs 直接公式最大差 {max_d} DIP（应 <0.12；实测 ≈0.098，位于最外 AA 环 bx≈0.005）");

        // ② 廉价阴影 SDF（胶囊 n=2）vs 精确 n=2.1：阴影 alpha 差（σ=4.5、α=0.22；仅用于投影/内阴影）
        let half = (18.0f32, 11.0f32);
        let r = 11.0f32;
        let mut max_alpha = 0.0f32;
        let mut i = -30i32;
        while i <= 30 {
            let mut j = -22i32;
            while j <= 22 {
                let (x, y) = (i as f32 * 0.5, j as f32 * 0.5);
                let cheap = sd_squircle_shadow((x, y), half, r).max(0.0);
                let exact_d = sd_squircle((x, y), half, r, SQUIRCLE_N).max(0.0);
                let a1 = 0.22 * (-(cheap / 4.5) * (cheap / 4.5)).exp();
                let a2 = 0.22 * (-(exact_d / 4.5) * (exact_d / 4.5)).exp();
                max_alpha = max_alpha.max((a1 - a2).abs());
                j += 1;
            }
            i += 1;
        }
        assert!(
            max_alpha < 0.06,
            "廉价胶囊阴影 vs 精确 n=2.1 最大 alpha 差 {max_alpha}（应 <0.06）"
        );

        // ③ 幂 LUT（q^2.1 / x^(1/2.1)）vs 精确 powf：SDF 距离差（|d|<6 区域；近边界/bevel 区）
        let exact = |x: f32, y: f32| -> f32 {
            let qx = x.abs() - (half.0 - r);
            let qy = y.abs() - (half.1 - r);
            if qx <= 0.0 && qy <= 0.0 {
                return qx.max(qy) - r;
            }
            if qx <= 0.0 {
                return qy - r;
            }
            if qy <= 0.0 {
                return qx - r;
            }
            let n = SQUIRCLE_N;
            let qxn = qx.powf(n);
            let qyn = qy.powf(n);
            let rsum = qxn + qyn;
            let norm = rsum.powf(1.0 / n);
            let np = (rsum / norm).max(1e-9);
            let gx = (qxn / qx) / np;
            let gy = (qyn / qy) / np;
            let gm = (gx * gx + gy * gy).sqrt().max(0.5);
            (norm - r) / gm
        };
        let mut max_sd = 0.0f32;
        let mut i = -40i32;
        while i <= 40 {
            let mut j = -26i32;
            while j <= 26 {
                let (x, y) = (i as f32 * 0.25, j as f32 * 0.25);
                let fast = sd_squircle((x, y), half, r, SQUIRCLE_N);
                if fast.abs() < 6.0 {
                    max_sd = max_sd.max((fast - exact(x, y)).abs());
                }
                j += 1;
            }
            i += 1;
        }
        assert!(max_sd < 0.06, "幂 LUT vs 精确 powf 最大 SDF 差 {max_sd} DIP（应 <0.06）");
    }
}
