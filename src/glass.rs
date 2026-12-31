//! 着色器 + D3D11/DComp 渲染管线。
//!
//! 着色器本体在 src/shader.hlsl（从 C++ 版 main.cpp 的 HLSL 字符串原样抽出，
//! 数学一行未改；唯一允许的改写 SampleGlass() 里的 v 翻转也在 C++ 版里就有）。
//! 用 include_str! 编进二进制，运行时 D3DCompile → ps_5_0 / vs_5_0。
//!
//! 窗口形态：WS_EX_NOREDIRECTIONBITMAP + DComp 视觉树 + CreateSwapChainForComposition
//! （预乘 alpha），与 C++ 版一致。

use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;

use windows::core::{Interface, BOOL, PCSTR};
use windows::Win32::Foundation::{HANDLE, HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SHADER_MACRO,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BLEND_DESC, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD,
    D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
    D3D11CreateDevice,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_UNKNOWN,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGIOutput, IDXGISwapChain1, IDXGISwapChain2,
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Threading::WaitForSingleObject;

use crate::params::GlassUniforms;

/// 从 C++ 版原样抽出的 HLSL（见 island-v3/src/main.cpp 的 kShaderSource）。
const SHADER_SRC: &str = include_str!("shader.hlsl");

/// 与 main.cpp FrameConstants / HLSL cbuffer Frame 逐字段对应。
/// 5 个 float2 + 14 个 float = 96 字节（16 字节对齐的两段），C++ 和 HLSL 都是这个布局。
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FrameConstants {
    pub size: [f32; 2],
    pub uv_min: [f32; 2],
    pub uv_base: [f32; 2],
    pub uv_size: [f32; 2],
    pub uv_max: [f32; 2],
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

const _: () = assert!(size_of::<FrameConstants>() == 96);

/// 面板子矩形在抓屏纹理里的采样 uv：`(uv_base, uv_size)`。
///
/// 坐标约定（v0.12.1 修正）：
/// - **x 与纹理同向**（左上原点）：`uv_base.x = offset.x / win.w`，`uv_size.x = panel.w / win.w`；
/// - **y 相反**：shader 的 `vUv.y = 0` 在视口底边（全屏三角形 `id=0` 在屏幕底），`SampleGlass`
///   再翻转 v（GL→D3D）；因此 `uv_base.y` 必须从**窗口底边**量起：
///   `(win.h - offset.y - panel.h) / win.h`，`uv_size.y = panel.h / win.h`。
///
/// 旧实现用 `offset.y / win.h`：窗口==面板（offset=(0,0)）时两者都是 0，静态逐像素不变；
/// 但 stage 动画期（面板顶对齐、比窗口矮）会把面板采样成窗口**底部**的条带（v0.12.0 动画
/// 背景纵向错位：面板 57 高时采到抓屏 423..480 行，末帧静态才跳回正确内容）。
fn panel_uv(panel: (f32, f32), offset: (f32, f32), win: (f32, f32)) -> ([f32; 2], [f32; 2]) {
    let w = (win.0.max(1.0), win.1.max(1.0));
    (
        [offset.0 / w.0, (w.1 - offset.1 - panel.1) / w.1],
        [panel.0 / w.0, panel.1 / w.1],
    )
}

impl FrameConstants {
    fn from_uniforms(
        size: (f32, f32),
        u: &GlassUniforms,
        uv_base: [f32; 2],
        uv_size: [f32; 2],
    ) -> Self {
        FrameConstants {
            size: [size.0, size.1],
            // 帧/几何字段：玻璃采样整张窗口抓屏纹理里的「面板子矩形」。
            // 旧版窗口=面板，uv_base=(0,0)/uv_size=(1,1)；扩窗后指向面板子矩形（采样结果逐像素不变）。
            uv_min: [0.0, 0.0],
            uv_base,
            uv_size,
            uv_max: [1.0, 1.0],
            radius: u.radius,
            band: u.band,
            strength: u.strength,
            tint: u.tint,
            grad_pow: u.grad_pow,
            n: u.n,
            ca: u.ca,
            ior: u.ior,
            bevel_pow: u.bevel_pow,
            rim: u.rim,
            light: u.light,
            refract: u.refract,
            materialize: u.materialize,
            rim_spread: u.rim_spread,
        }
    }
}



// ---------------------------------------------------------------- 文字层（D2D）负责卡片区域
//
// v0.5.1-fix：**卡片不再有独立的模糊 pass**。卡片背景 = 面板玻璃本身（已经模糊/染色），
// 文字层只在上面画「白 8% 底罩 + 与面板同族的黑色渐变叠加 + 描边 + 内容」。
// 旧实现（v0.4~v0.5.1a）在卡片矩形内再跑一遍 N-tap 模糊，把面板的黑色渐变盖成了亮磨砂板，
// 和「黑色主题」的观感冲突，已整条删除（含 ¼ 分辨率累积纹理 / 两套 blend state / GPU 计时）。


// ---------------------------------------------------------------- 调试着色器开关
#[derive(Clone, Copy, Debug, Default)]
pub struct DebugFlags {
    pub flat: bool,
    pub alpha: bool,
    pub size: bool,
    pub uv: bool,
    pub tex: bool,
}

fn blob_text(blob: &Option<windows::Win32::Graphics::Direct3D::ID3DBlob>) -> String {
    let Some(b) = blob else { return String::new() };
    unsafe {
        let ptr = b.GetBufferPointer() as *const u8;
        let len = b.GetBufferSize();
        if ptr.is_null() || len == 0 {
            return String::new();
        }
        let bytes = std::slice::from_raw_parts(ptr, len);
        let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }
}

fn ferr(step: &str, e: &windows::core::Error) -> String {
    format!("{step}: hr=0x{:08X} msg={e}", e.code().0 as u32)
}

fn compile(
    src: &str,
    entry: &'static [u8],
    target: &'static [u8],
    defines: Option<&[D3D_SHADER_MACRO]>,
) -> Result<windows::Win32::Graphics::Direct3D::ID3DBlob, String> {
    let mut code: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
    let mut err: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
    let pdef = defines.map(|d| d.as_ptr());
    let hr = unsafe {
        D3DCompile(
            src.as_ptr() as *const c_void,
            src.len(),
            PCSTR::null(),
            pdef,
            None::<&windows::Win32::Graphics::Direct3D::ID3DInclude>,
            PCSTR::from_raw(entry.as_ptr()),
            PCSTR::from_raw(target.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut err),
        )
    };
    match hr {
        Ok(()) => code.ok_or_else(|| "D3DCompile produced no blob".to_string()),
        Err(e) => {
            let msg = blob_text(&err);
            if msg.is_empty() {
                Err(format!("D3DCompile failed: {e}"))
            } else {
                Err(msg)
            }
        }
    }
}

fn make_macro(name: &'static [u8]) -> D3D_SHADER_MACRO {
    D3D_SHADER_MACRO {
        Name: PCSTR::from_raw(name.as_ptr()),
        Definition: PCSTR::from_raw(b"1\0".as_ptr()),
    }
}

/// D3D11 设备 + swapchain + DComp 视觉树 + 完整着色器管线。
pub struct Gfx {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub swap: IDXGISwapChain1,
    #[allow(dead_code)]
    comp: IDCompositionDevice,
    #[allow(dead_code)]
    target: IDCompositionTarget,
    #[allow(dead_code)]
    visual: IDCompositionVisual,
    pub rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    /// 不透明混合（玻璃 pass 必须覆盖式写入，保证面板像素与基准逐像素一致）。
    blend: ID3D11BlendState,
    pub width: i32,
    pub height: i32,
    /// task-60：呈现模式（0=Present(0,0) 异步；1=Present(1,0) 等 VSync；
    /// 2=DwmFlush 后 Present(0,0)；3=waitable swapchain 等待帧槽后 Present(0,0)）。
    pub present_mode: u8,
    /// waitable swapchain 的帧延迟等待对象（present_mode=3 时有效）。
    frame_latency: Option<HANDLE>,
    /// swapchain 创建时的 flags（ResizeBuffers 必须沿用，否则 waitable 标志会丢）。
    swap_flags: DXGI_SWAP_CHAIN_FLAG,
}

impl Gfx {
    pub fn new(hwnd: HWND, debug: DebugFlags, present_mode: u8) -> Result<Gfx, String> {
        // ---- 设备：硬件 D3D11，BGRA 支持（DComp 要求）
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut level = D3D_FEATURE_LEVEL_11_0;
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )
        }
        .map_err(|e| ferr("D3D11CreateDevice", &e))?;
        let device = device.ok_or_else(|| "D3D11CreateDevice: null device".to_string())?;
        let context = context.ok_or_else(|| "D3D11CreateDevice: null context".to_string())?;

        // ---- DXGI factory
        let dxgi_device: IDXGIDevice = device.cast().map_err(|e| ferr("cast IDXGIDevice", &e))?;
        let adapter: IDXGIAdapter =
            unsafe { dxgi_device.GetAdapter() }.map_err(|e| ferr("GetAdapter", &e))?;
        let factory: IDXGIFactory2 =
            unsafe { adapter.GetParent() }.map_err(|e| ferr("GetParent IDXGIFactory2", &e))?;

        // ---- composition swapchain（预乘 alpha）
        let mut desc = unsafe { std::mem::zeroed::<DXGI_SWAP_CHAIN_DESC1>() };
        desc.Width = 1;
        desc.Height = 1;
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.SampleDesc.Count = 1;
        desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        desc.BufferCount = 2;
        desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL;
        desc.AlphaMode = DXGI_ALPHA_MODE_PREMULTIPLIED;
        desc.Scaling = DXGI_SCALING_STRETCH;
        // task-60：模式 3 = waitable swapchain（帧延迟等待对象），用于精确对齐合成/VSync。
        let swap_flags = if present_mode == 3 {
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
        } else {
            DXGI_SWAP_CHAIN_FLAG(0)
        };
        desc.Flags = swap_flags.0 as u32;
        let swap = unsafe {
            factory.CreateSwapChainForComposition(&device, &desc, None::<&IDXGIOutput>)
        }
        .map_err(|e| ferr("CreateSwapChainForComposition", &e))?;
        // 模式 3：最大帧延迟 1，并取出等待对象；渲染前 wait 即被合成器节流（对齐 VSync 整数倍）。
        let mut frame_latency: Option<HANDLE> = None;
        if present_mode == 3 {
            let swap2: IDXGISwapChain2 = swap
                .cast()
                .map_err(|e| ferr("cast IDXGISwapChain2", &e))?;
            unsafe { swap2.SetMaximumFrameLatency(1) }
                .map_err(|e| ferr("SetMaximumFrameLatency", &e))?;
            frame_latency = Some(unsafe { swap2.GetFrameLatencyWaitableObject() });
        }

        // ---- DirectComposition 视觉树
        let comp: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device) }
            .map_err(|e| ferr("DCompositionCreateDevice", &e))?;
        let target = unsafe { comp.CreateTargetForHwnd(hwnd, true) }
            .map_err(|e| ferr("CreateTargetForHwnd", &e))?;
        let visual = unsafe { comp.CreateVisual() }.map_err(|e| ferr("CreateVisual", &e))?;
        unsafe { visual.SetContent(&swap) }.map_err(|e| ferr("visual.SetContent", &e))?;
        unsafe { target.SetRoot(&visual) }.map_err(|e| ferr("target.SetRoot", &e))?;
        unsafe { comp.Commit() }.map_err(|e| ferr("comp.Commit", &e))?;

        // ---- 着色器（D3DCompile 运行时编译）
        let mut defs: Vec<D3D_SHADER_MACRO> = Vec::new();
        if debug.flat {
            defs.push(make_macro(b"DBG_FLAT\0"));
        }
        if debug.alpha {
            defs.push(make_macro(b"DBG_ALPHA\0"));
        }
        if debug.size {
            defs.push(make_macro(b"DBG_SIZE\0"));
        }
        if debug.uv {
            defs.push(make_macro(b"DBG_UV\0"));
        }
        if debug.tex {
            defs.push(make_macro(b"DBG_TEX\0"));
        }
        // C 风格的 D3D_SHADER_MACRO 数组必须以 {NULL, NULL} 结尾（与 C++ 版一致）。
        // 空 Vec 的 as_ptr() 是悬垂非空指针，D3DCompile 会解引用它 —— 必须显式加终止项。
        defs.push(D3D_SHADER_MACRO { Name: PCSTR::null(), Definition: PCSTR::null() });
        let vs_blob = compile(SHADER_SRC, b"vsMain\0", b"vs_5_0\0", None)?;
        let ps_blob = compile(SHADER_SRC, b"main\0", b"ps_5_0\0", Some(&defs))?;

        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps: Option<ID3D11PixelShader> = None;
        unsafe {
            let code = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            device
                .CreateVertexShader(code, None, Some(&mut vs))
                .map_err(|e| ferr("CreateVertexShader", &e))?;
            let code = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            device
                .CreatePixelShader(code, None, Some(&mut ps))
                .map_err(|e| ferr("CreatePixelShader", &e))?;
        }
        let vs = vs.ok_or_else(|| "null vs".to_string())?;
        let ps = ps.ok_or_else(|| "null ps".to_string())?;

        // ---- 采样器（CLAMP + 线性）
        let mut sd = unsafe { std::mem::zeroed::<D3D11_SAMPLER_DESC>() };
        sd.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
        sd.AddressU = D3D11_TEXTURE_ADDRESS_CLAMP;
        sd.AddressV = D3D11_TEXTURE_ADDRESS_CLAMP;
        sd.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
        let mut sampler: Option<ID3D11SamplerState> = None;
        unsafe { device.CreateSamplerState(&sd, Some(&mut sampler)) }
            .map_err(|e| ferr("CreateSamplerState", &e))?;
        let sampler = sampler.ok_or_else(|| "null sampler".to_string())?;

        // ---- 常量缓冲（dynamic / CPU write）
        let mut bd = unsafe { std::mem::zeroed::<windows::Win32::Graphics::Direct3D11::D3D11_BUFFER_DESC>() };
        bd.ByteWidth = size_of::<FrameConstants>() as u32;
        bd.Usage = D3D11_USAGE_DYNAMIC;
        bd.BindFlags = D3D11_BIND_CONSTANT_BUFFER.0 as u32;
        bd.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE.0 as u32;
        let mut cb: Option<ID3D11Buffer> = None;
        unsafe { device.CreateBuffer(&bd, None, Some(&mut cb)) }
            .map_err(|e| ferr("CreateBuffer(cb)", &e))?;
        let cb = cb.ok_or_else(|| "null cb".to_string())?;

        // ---- 不透明混合状态（玻璃 pass 覆盖式写入，保证与 C++ 基准逐像素一致）。
        let mut bld = unsafe { std::mem::zeroed::<D3D11_BLEND_DESC>() };
        bld.RenderTarget[0].BlendEnable = BOOL::from(false);
        bld.RenderTarget[0].RenderTargetWriteMask = 0x0F;
        let mut blend: Option<ID3D11BlendState> = None;
        unsafe { device.CreateBlendState(&bld, Some(&mut blend)) }
            .map_err(|e| ferr("CreateBlendState", &e))?;
        let blend = blend.ok_or_else(|| "null blend".to_string())?;

        // ---- 光栅器（solid / cull none / depth clip）
        let mut rd = unsafe { std::mem::zeroed::<D3D11_RASTERIZER_DESC>() };
        rd.FillMode = D3D11_FILL_SOLID;
        rd.CullMode = D3D11_CULL_NONE;
        rd.DepthClipEnable = BOOL::from(true);
        let mut raster: Option<ID3D11RasterizerState> = None;
        unsafe { device.CreateRasterizerState(&rd, Some(&mut raster)) }
            .map_err(|e| ferr("CreateRasterizerState", &e))?;
        let raster = raster.ok_or_else(|| "null raster".to_string())?;

        Ok(Gfx {
            device,
            context,
            swap,
            comp,
            target,
            visual,
            rtv: None,
            vs,
            ps,
            cb,
            sampler,
            raster,
            blend,
            width: 0,
            height: 0,
            present_mode,
            frame_latency,
            swap_flags,
        })
    }

    /// 改变 swapchain 尺寸并重建 RTV。旧 RTV 必须先释放。
    pub fn resize(&mut self, width: i32, height: i32) -> Result<(), String> {
        if width == self.width && height == self.height {
            return Ok(());
        }
        self.rtv = None;
        unsafe {
            self.swap.ResizeBuffers(0, width as u32, height as u32, DXGI_FORMAT_UNKNOWN, self.swap_flags)
        }
        .map_err(|e| ferr(&format!("ResizeBuffers({width}x{height})"), &e))?;

        let back: ID3D11Texture2D = unsafe { self.swap.GetBuffer(0) }
            .map_err(|e| ferr("GetBuffer(0)", &e))?;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        unsafe { self.device.CreateRenderTargetView(&back, None, Some(&mut rtv)) }
            .map_err(|e| ferr("CreateRenderTargetView", &e))?;
        self.rtv = Some(rtv.ok_or_else(|| "null rtv".to_string())?);
        self.width = width;
        self.height = height;
        Ok(())
    }

    /// 纯色测试清屏（对应 C++ --solid 分支）。
    pub fn clear(&self, color: [f32; 4]) {
        if let Some(rtv) = &self.rtv {
            unsafe { self.context.ClearRenderTargetView(rtv, &color) };
        }
    }

    /// 玻璃 pass：直接画到窗口 backbuffer。
    ///
    /// task-60 Phase 1（动画期临时放大 stage）：窗口可能比面板大，面板在窗口内有偏移。
    /// - `panel`：可见面板尺寸（device px），shader 的 geometry（squircle/圆角）都按它算；
    /// - `offset`：面板左上角在窗口内的偏移（device px）；
    /// - `win`：窗口尺寸（= capture 纹理尺寸）。抓屏纹理是整窗的，采样 uv 要指向面板子矩形：
    ///   uv 见 [`panel_uv`]（x 用左上原点、y 用左下原点；旧版窗口=面板时即 (0,0)/(1,1)，逐像素不变）。
    pub fn draw_glass(
        &mut self,
        panel: (f32, f32),
        offset: (f32, f32),
        win: (f32, f32),
        uniforms: &GlassUniforms,
        capture_srv: Option<&ID3D11ShaderResourceView>,
    ) {
        let Some(rtv) = self.rtv.clone() else { return };
        let win = (win.0.max(1.0), win.1.max(1.0));
        let (uv_base, uv_size) = panel_uv(panel, offset, win);
        let cb = FrameConstants::from_uniforms(panel, uniforms, uv_base, uv_size);
        self.write_cb(&cb);

        let rtvs = [Some(rtv)];
        let srvs = [capture_srv.cloned()];
        let cbs = [Some(self.cb.clone())];
        let vp = D3D11_VIEWPORT {
            TopLeftX: offset.0,
            TopLeftY: offset.1,
            Width: panel.0,
            Height: panel.1,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        unsafe {
            self.context.OMSetRenderTargets(Some(&rtvs), None);
            self.context.OMSetBlendState(&self.blend, None, 0xFFFF_FFFF);
            self.context.RSSetViewports(Some(&[vp]));
            self.context.IASetInputLayout(None);
            self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.RSSetState(&self.raster);
            self.context.PSSetShaderResources(0, Some(&srvs));
            self.context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context.PSSetConstantBuffers(0, Some(&cbs));
            self.context.VSSetShader(&self.vs, None);
            self.context.PSSetShader(&self.ps, None);
            self.context.Draw(3, 0);
        }
    }

    /// 写常量缓冲（`FrameConstants` 96 字节，dynamic / WRITE_DISCARD）。
    fn write_cb(&self, cb: &FrameConstants) {
        let mut mapped = unsafe {
            std::mem::zeroed::<windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE>()
        };
        let hr = unsafe { self.context.Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)) };
        if hr.is_ok() {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    cb as *const FrameConstants as *const u8,
                    mapped.pData as *mut u8,
                    size_of::<FrameConstants>(),
                );
                self.context.Unmap(&self.cb, 0);
            }
        }
    }

    /// 解绑 RTV：D2D 文字层要接管同一个后缓冲，先让 D3D11 释放绑定。
    pub fn unbind_render_target(&self) {
        unsafe {
            self.context
                .OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        }
    }

    /// swapchain（文字层要从当前后缓冲建 D2D target）。
    pub fn swap_chain(&self) -> &IDXGISwapChain1 {
        &self.swap
    }

    /// 呈现（task-60：按 present_mode 选择对齐方式）。
    /// - 0：`Present(0,0)`（旧行为，异步，不阻塞）
    /// - 1：`Present(1,0)`（阻塞到下一次 VSync；240Hz 下自然量化成刷新周期整数倍）
    /// - 2：`DwmFlush()` 后 `Present(0,0)`（等 DWM 合成一次再呈现）
    /// - 3：waitable swapchain：`WaitForSingleObject(帧延迟对象)` 后 `Present(0,0)`（被合成器节流）
    pub fn present(&self) -> windows::core::HRESULT {
        match self.present_mode {
            1 => unsafe { self.swap.Present(1, DXGI_PRESENT(0)) },
            2 => {
                let _ = unsafe { DwmFlush() };
                unsafe { self.swap.Present(0, DXGI_PRESENT(0)) }
            }
            3 => {
                if let Some(h) = self.frame_latency {
                    unsafe { WaitForSingleObject(h, 1000) };
                }
                unsafe { self.swap.Present(0, DXGI_PRESENT(0)) }
            }
            _ => unsafe { self.swap.Present(0, DXGI_PRESENT(0)) },
        }
    }

    /// 把 swapchain 后缓冲导出成 32 位 BMP（BGRA + alpha）。返回 (宽, 高)。
    /// 岛设了 WDA_EXCLUDEFROMCAPTURE 后外部截图看不到它，只能靠自渲染导出验证。
    pub fn dump_back_buffer(&self, path: &Path) -> Result<(u32, u32), String> {
        let back: ID3D11Texture2D = unsafe { self.swap.GetBuffer(0) }
            .map_err(|e| ferr("GetBuffer for dump", &e))?;
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { back.GetDesc(&mut desc) };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;

        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging)) }
            .map_err(|e| ferr("CreateTexture2D(staging)", &e))?;
        let staging = staging.ok_or_else(|| "null staging texture".to_string())?;
        unsafe {
            self.context.CopyResource(&staging, &back);
        }

        let mut mapped = unsafe { std::mem::zeroed::<windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE>() };
        unsafe { self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .map_err(|e| ferr("Map(staging)", &e))?;

        let width = desc.Width;
        let height = desc.Height;
        let image_size = width * height * 4;

        // BMP：14 字节文件头 + 40 字节信息头（自顶向下 32bpp BI_RGB），与 C++ 版一致。
        let mut header = Vec::with_capacity(54);
        header.extend_from_slice(b"BM");
        header.extend_from_slice(&(54 + image_size).to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // reserved1
        header.extend_from_slice(&0u16.to_le_bytes()); // reserved2
        header.extend_from_slice(&54u32.to_le_bytes()); // bfOffBits
        header.extend_from_slice(&40u32.to_le_bytes()); // biSize
        header.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
        header.extend_from_slice(&(-(height as i32)).to_le_bytes()); // biHeight 自顶向下
        header.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        header.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        header.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
        header.extend_from_slice(&image_size.to_le_bytes());
        header.extend_from_slice(&0i32.to_le_bytes());
        header.extend_from_slice(&0i32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());

        let mut out = header;
        // RowPitch 可能大于 width*4，逐行拷有效像素（与 C++ 的逐行 WriteFile 等价）。
        unsafe {
            let src = mapped.pData as *const u8;
            let row_bytes = (width * 4) as usize;
            for y in 0..height as usize {
                let row = std::slice::from_raw_parts(src.add(y * mapped.RowPitch as usize), row_bytes);
                out.extend_from_slice(row);
            }
            self.context.Unmap(&staging, 0);
        }
        drop(staging);
        drop(back);

        std::fs::write(path, &out).map_err(|e| format!("write {}: {e}", path.display()))?;
        Ok((width, height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 窗口 = 面板（task-55 移除投影后）：玻璃采样整张抓屏纹理，uv = (0,0)~(1,1)。
    #[test]
    fn frame_constants_uv_cover_whole_panel() {
        let u = GlassUniforms::default();
        let c = FrameConstants::from_uniforms((960.0, 480.0), &u, [0.0, 0.0], [1.0, 1.0]);
        assert_eq!(c.size, [960.0, 480.0]);
        assert_eq!(c.uv_base, [0.0, 0.0]);
        assert_eq!(c.uv_size, [1.0, 1.0]);
        assert_eq!(c.uv_min, [0.0, 0.0]);
        assert_eq!(c.uv_max, [1.0, 1.0]);
    }

    /// v0.12.1：stage（窗口 > 面板）时面板子矩形的 uv 必须 x 用左上、y 用左下原点。
    ///
    /// 验证方式（按 shader 采样公式还原）：`uv = base + vUv * size`，`SampleGlass` 再翻 y，
    /// 纹理行 = `(1 - (base.y + vUv.y*size.y)) * win.h`；面板顶 `vUv.y=1` 应采样行 `offset.y`，
    /// 面板底 `vUv.y=0` 应采样行 `offset.y + panel.h`；x 同理（不翻）。
    #[test]
    fn panel_uv_maps_panel_subrect_for_stage() {
        let (base, size) = panel_uv((510.0, 57.0), (225.0, 0.0), (960.0, 480.0));
        assert_eq!(base, [225.0 / 960.0, (480.0 - 57.0) / 480.0]);
        assert_eq!(size, [510.0 / 960.0, 57.0 / 480.0]);
        // 面板顶（vUv.y=1）→ 纹理行 offset.y=0；面板底（vUv.y=0）→ 行 57。
        let row_top = (1.0 - (base[1] + 1.0 * size[1])) * 480.0;
        let row_bottom = (1.0 - (base[1] + 0.0 * size[1])) * 480.0;
        assert!((row_top - 0.0).abs() < 1e-3, "top row={row_top}");
        assert!((row_bottom - 57.0).abs() < 1e-3, "bottom row={row_bottom}");
        // x 不翻转：左 vUv.x=0 → 列 225；右 vUv.x=1 → 列 735。
        let col_left = (base[0] + 0.0 * size[0]) * 960.0;
        let col_right = (base[0] + 1.0 * size[0]) * 960.0;
        assert!((col_left - 225.0).abs() < 1e-3);
        assert!((col_right - 735.0).abs() < 1e-3);
        // 旧式 `offset.y/win.h` 会采样到窗口底部条带（423..480）——正是 v0.12.0 的纵向错位；
        // 这里断言修正后的 base.y 不再是 0。
        assert!(base[1] > 0.8);
    }

    /// 非零 offset.y（预留）：顶/底仍分别映射到 offset.y / offset.y+panel.h。
    #[test]
    fn panel_uv_honors_vertical_offset() {
        let (base, size) = panel_uv((100.0, 40.0), (10.0, 20.0), (200.0, 200.0));
        let row_top = (1.0 - (base[1] + size[1])) * 200.0;
        let row_bottom = (1.0 - base[1]) * 200.0;
        assert!((row_top - 20.0).abs() < 1e-3);
        assert!((row_bottom - 60.0).abs() < 1e-3);
        assert!((base[0] * 200.0 - 10.0).abs() < 1e-3);
    }

}
