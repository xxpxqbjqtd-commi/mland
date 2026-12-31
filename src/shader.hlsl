// 定稿 GLASS_FRAGMENT 的 HLSL 移植。数学逐行对应；唯一的改写是 SampleGlass()：
// D3D 纹理原点在左上、GL 在左下，所以采样时把 v 翻转，其余一律不动。

Texture2D<float4>   uSceneSharp : register(t0);
SamplerState        uSampler    : register(s0);

cbuffer Frame : register(b0)
{
    float2 uSize;
    float2 uUvMin;
    float2 uUvBase;
    float2 uUvSize;
    float2 uUvMax;
    float  uRadius;
    float  uBand;
    float  uStrength;
    float  uTint;
    float  uGradPow;
    float  uN;
    float  uCa;
    float  uIor;
    float  uBevelPow;
    float  uRim;
    float  uLight;
    float  uRefract;
    float  uMaterialize;
    float  uRimSpread;
};

float3 SampleGlass(float2 uv)
{
    return uSceneSharp.Sample(uSampler, float2(uv.x, 1.0 - uv.y)).rgb;
}

float sdSquircle(float2 p, float2 hs, float r, float n)
{
    float2 q = abs(p) - (hs - float2(r, r));
    if (q.x <= 0.0 && q.y <= 0.0) return max(q.x, q.y) - r;
    if (q.x <= 0.0) return q.y - r;
    if (q.y <= 0.0) return q.x - r;
    return pow(pow(abs(q.x), n) + pow(abs(q.y), n), 1.0 / n) - r;
}

float4 main(float4 pos : SV_Position, float2 vUv : TEXCOORD0) : SV_Target
{
    float2 hs = uSize * 0.5;
    float2 p = vUv * uSize - hs;

    float capsule = smoothstep(0.82, 1.0, saturate(uRadius / max(hs.y, 1.0)));
    float shapeN = lerp(uN, 2.0, capsule);
    float d = sdSquircle(p, hs, uRadius, shapeN);
    float depth = -d;

    float2 q = abs(p) - (hs - float2(uRadius, uRadius));
    float2 sideDir = float2(p.x < 0.0 ? -1.0 : 1.0, p.y < 0.0 ? -1.0 : 1.0);
    float2 nrm;
    if (q.x > 0.0 && q.y > 0.0) {
        float fold = max(uRadius, 1.0);
        float side = smoothstep(-fold, fold, q.x - q.y);
        nrm = normalize(lerp(float2(0.0, sideDir.y), float2(sideDir.x, 0.0), side) + float2(1e-5, 1e-5));
    } else if (q.x > q.y) {
        nrm = float2(sideDir.x, 0.0);
    } else {
        nrm = float2(0.0, sideDir.y);
    }

    float bevel = saturate(depth / max(uBand, 1.0));
    float band = 1.0 - bevel;
    float ramp = band * band * band;
    float reach = uStrength;

    float2 uvBlur = uUvBase + vUv * uUvSize;
    float materialize = saturate(uMaterialize);
    float bx = saturate(1.0 - band);
    float bp = max(uBevelPow, 2.0);
    float bf = pow(max(1.0 - pow(1.0 - bx, bp), 0.0), 1.0 / bp);
    float bdf = pow(max(1.0 - bx, 0.0001), bp - 1.0) / max(pow(bf, bp - 1.0), 0.0001);
    float thS = atan(bdf);
    float thR = asin(clamp(sin(thS) / max(uIor, 1.01), -1.0, 1.0));
    float fresnelBevel = 0.04 + 0.96 * pow(1.0 - cos(thS), 5.0);
    float thinShift = reach * 2.844 * bf * tan(thS - thR) * (1.0 - fresnelBevel);
    float2 lensOffset = -nrm * (thinShift * uRefract * materialize) / uSize * uUvSize;

    float3 sharp = SampleGlass(uvBlur + lensOffset);
    float gain = clamp(uCa, 0.0, 24.0);
    // v0.26.21：按 iPadOS 27.3 真机实测剖面改进的计算色散（依旧只读真实背景，无 authored 颜色）。
    // 旧 v0.26.20 Cauchy 模型把蓝光偏移做成红光的 2.076×，但真机黑底直边实测：
    //   G/B 峰同位、B 质心≈G（甚至略内），主要是 R 稳定向内（R-G半高差实测1.1–1.9pt）；
    //   只有白条压边（亮内容）时 R/G 饱和先衰减、B 才有明显更长外尾（B-G半高差最大约5.1pt）。
    // 故改为实测标定的 R/G/B 真实采样：(G=sharp 基准；R 取内移位置；B 取外移位置)
    //   s = sqrt(gain/13)（ca=13 为实测标定参考；默认7→0.734；24→1.359，滑块全段单调有效）
    //   L = saturate(luma(sharp)) —— 局部实际采到的背景归一化亮度（纯黑0；亮条→1；不是屏上坐标）
    //   R 内移比例 a(L)=0.034−0.014L（暗底内移更多；白条饱和时略收敛）
    //   B 外移比例 b(L)=0.004+0.086L（暗底≈1.004≈G；白条越亮→蓝尾越长）
    //   offR=lensOffset×(1−s·a)，offB=lensOffset×(1+s·b)
    //   这是根据真机峰/质心/半高/尾部拟合的有效三通道响应（phenomenological），不是物理光谱，
    //   也不是Apple官方公式。三路仍各自采真实 uSceneSharp；常数背景 r=g=b 同色→输出同色。
    //   ca=0/低于门限/小玻璃(gate=0)/无折射 → 不进入，严格单次采样。无加色、无mix色相、无固定彩边。
    // 空间仍 v0.26.14：外缘倒角带 × (8.8/36)≈24.4% 内 dispMask 1→0。
    // 真机普通相册胶囊 chroma中位0/p99≤2.01/255 → 只有大玻璃产生可测色散：
    //   formGate=smoothstep(120,280,uSize.y)；展开大面板341/474/948px=1；收起胶囊53px/宽扁105px=0。
    float dispBand = max(uBand * 0.24444444, 0.001);
    float dispMask = 1.0 - smoothstep(0.0, dispBand, depth);
    float formGate = smoothstep(120.0, 280.0, uSize.y);
    if (gain > 0.001 && dispMask > 0.001 && formGate > 0.001 && dot(lensOffset, lensOffset) > 1e-12) {
        float s = sqrt(gain / 13.0) * dispMask * formGate;
        float lum = saturate(dot(sharp, float3(0.2126, 0.7152, 0.0722)));
        float rIn = 0.034 - 0.014 * lum;
        float bOut = 0.004 + 0.086 * lum;
        float2 offR = lensOffset * (1.0 - s * rIn);
        float2 offB = lensOffset * (1.0 + s * bOut);
        float3 sR = SampleGlass(uvBlur + offR);
        float3 sB = SampleGlass(uvBlur + offB);
        sharp = float3(sR.r, sharp.g, sB.b);
    }

    float3 col = sharp;

    float ty = vUv.y;
    float grad = pow(smoothstep(0.0, 1.0, ty), max(uGradPow, 0.01));
    grad *= smoothstep(0.0, 0.01, ty);
    float tintAmt = uTint * grad * (1.0 - uLight) * materialize;

    col = col / (1.0 + 0.32 * col * saturate(tintAmt));
    col = lerp(col, float3(0.0, 0.0, 0.0), saturate(tintAmt));
    col = lerp(col, min(col * 1.06, float3(1.0, 1.0, 1.0)), saturate(1.0 - tintAmt));

    float3 lightDir = normalize(float3(-0.55, -0.75, 0.42));
    float facing = saturate(dot(nrm, normalize(lightDir.xy)));
    float dirBoost = 0.55 + 0.45 * facing;
    float rimFade = lerp(0.62, 1.0, grad);
    float b2 = band * band;
    float cosT2 = sqrt(max(bevel * (2.0 - bevel), 0.0));
    float fresnel = 0.04 + 0.96 * pow(saturate(1.0 - cosT2), 5.0);
    float spec = pow(max(dot(float3(nrm, 0.0) * 0.6 + float3(0.0, 0.0, 1.0), lightDir), 0.0), 2.8);
    float dye = saturate(tintAmt);
    float optical = 1.0 - 0.85 * dye;
    float rimLine = smoothstep(2.0, 0.0, depth);
    float rimGlow = smoothstep(4.0, 0.0, depth);
    col += float3(spec, spec, spec) * rimLine * uRim * 0.80 * dirBoost * rimFade * optical;
    col += float3(1.0, 1.0, 1.0) * rimLine * uRim * 0.85 * dirBoost * rimFade * optical;
    col += float3(1.0, 1.0, 1.0) * pow(max(-dot(nrm, normalize(lightDir.xy)), 0.0), 9.6) * (0.80 * 0.8) * rimLine * uRim * rimFade * optical;
    col += float3(1.0, 1.0, 1.0) * fresnel * rimLine * uRim * 0.30 * optical;
    col += float3(1.0, 1.0, 1.0) * rimGlow * uRim * 0.08 * dirBoost * rimFade * optical;
    float contour = smoothstep(1.2, 0.0, depth);
    float contourDir = lerp(1.0, 0.55 + 0.45 * facing, 0.77);
    col *= 1.0 - 0.43 * contour * contourDir * materialize;
    col *= 1.0 - 0.036 * smoothstep(2.5, 0.75, depth) * (1.0 - contour);

    float noise = frac(sin(dot(pos.xy, float2(12.9898, 78.233))) * 43758.5453);
    col += (noise - 0.5) * (1.5 / 255.0);

    float a = smoothstep(1.8, -0.6, d);
#ifdef DBG_FLAT
    return float4(1.0, 0.0, 1.0, 1.0);
#endif
#ifdef DBG_ALPHA
    return float4(a, a, a, 1.0);
#endif
#ifdef DBG_SIZE
    return float4(uSize.x / 2000.0, uSize.y / 1000.0, 0.0, 1.0);
#endif
#ifdef DBG_UV
    return float4(vUv, 0.0, 1.0);
#endif
#ifdef DBG_TEX
    return float4(SampleGlass(vUv), 1.0);
#endif
    return float4(col * a, a);   // 预乘 alpha，交给 DComp
}

float4 vsMain(uint id : SV_VertexID, out float2 vUv : TEXCOORD0) : SV_Position
{
    // 全屏三角形：覆盖 -1..1
    float2 p = float2((id << 1) & 2, id & 2) * 2.0 - 1.0;
    vUv = p * 0.5 + 0.5;
    return float4(p, 0.0, 1.0);
}
