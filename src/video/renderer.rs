use crate::ui::layout::DeviceShellLayout;
use crate::video::decoder::DecodedGpuFrame;
use anyhow::{anyhow, Context, Result};
use std::mem::size_of;
use tracing::info;
use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_WRITE_DISCARD, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice1, IDXGIFactory2, IDXGISwapChain1, DXGI_MWA_NO_ALT_ENTER,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct VideoShaderParams {
    uv_scale: [f32; 2],
    texel_size: [f32; 2],
    /// Viewport size in physical pixels `[vp_w, vp_h]` + 8-byte pad for 16-byte HLSL cbuffer alignment
    vp_size: [f32; 2],
    _pad0: [f32; 2],
    /// Outer chassis rect inside viewport in physical pixels `[cx, cy, cw, ch]`
    chassis_rect: [f32; 4],
    /// Active screen rect inside viewport in physical pixels `[sx, sy, sw, sh]`
    screen_rect: [f32; 4],
    /// `[outer_radius, screen_radius, rim_px, has_video]`
    shell_metrics: [f32; 4],
    /// `[sharpness, full_range, is_fullscreen, 0]`
    render_flags: [f32; 4],
    /// `[vis_u, vis_v, pan_x, pan_y]` (16-byte aligned; total cbuffer = 112 bytes)
    zoom_pan: [f32; 4],
}

/// Single-pass SDF Apple iPhone/iPad Chassis (Drop Shadow + Anodized Titanium Rim + Obsidian Bezel)
/// + Catmull-Rom 5-Tap Bicubic + CAS Sharpening + Premultiplied Alpha Output for DirectComposition.
const NV12_SHADER_HLSL: &str = r#"
cbuffer VideoParams : register(b0) {
    float2 uv_scale;
    float2 texel_size;
    float2 vp_size;
    float2 _pad0;
    float4 chassis_rect;
    float4 screen_rect;
    float4 shell_metrics; // x=outer_r, y=screen_r, z=rim_px, w=has_video
    float4 render_flags;  // x=sharpness, y=full_range, z=is_fullscreen
    float4 zoom_pan;      // x=vis_u (0..1], y=vis_v (0..1], z=pan_x, w=pan_y
};

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint id : SV_VertexID) {
    VSOut o;
    float2 raw_uv = float2((id << 1) & 2, id & 2);
    o.uv = raw_uv;
    o.pos = float4(raw_uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}

Texture2D<float>  texY  : register(t0);
Texture2D<float2> texUV : register(t1);
SamplerState      samp  : register(s0);

// Signed distance to a rounded box centered at `center` with half-extents `half_size` and corner radius `r`
float sd_round_box(float2 p, float2 center, float2 half_size, float r) {
    float2 q = abs(p - center) - (half_size - float2(r, r));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float sample_y_catmull_rom(float2 uv) {
    float2 sample_pos = uv / texel_size;
    float2 tex_pos1 = floor(sample_pos - 0.5) + 0.5;
    float2 f = sample_pos - tex_pos1;

    float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3 = f * f * (-0.5 + 0.5 * f);

    float2 w12 = w1 + w2;
    float2 offset12 = w2 / max(w12, 1e-5);

    float2 tc0  = (tex_pos1 - 1.0) * texel_size;
    float2 tc3  = (tex_pos1 + 2.0) * texel_size;
    float2 tc12 = (tex_pos1 + offset12) * texel_size;

    float result = 0.0;
    result += texY.SampleLevel(samp, float2(tc12.x, tc0.y),  0.0) * (w12.x * w0.y);
    result += texY.SampleLevel(samp, float2(tc0.x,  tc12.y), 0.0) * (w0.x  * w12.y);
    result += texY.SampleLevel(samp, float2(tc12.x, tc12.y), 0.0) * (w12.x * w12.y);
    result += texY.SampleLevel(samp, float2(tc3.x,  tc12.y), 0.0) * (w3.x  * w12.y);
    result += texY.SampleLevel(samp, float2(tc12.x, tc3.y),  0.0) * (w12.x * w3.y);

    float norm = (w12.x * w0.y) + (w0.x * w12.y) + (w12.x * w12.y) + (w3.x * w12.y) + (w12.x * w3.y);
    return result / max(norm, 1e-5);
}

float sample_y_cas(float2 uv, float sharpness) {
    float c = sample_y_catmull_rom(uv);
    if (sharpness <= 0.001) {
        return saturate(c);
    }
    float n = texY.SampleLevel(samp, uv + float2(0.0, -texel_size.y), 0.0);
    float s = texY.SampleLevel(samp, uv + float2(0.0,  texel_size.y), 0.0);
    float w = texY.SampleLevel(samp, uv + float2(-texel_size.x, 0.0), 0.0);
    float e = texY.SampleLevel(samp, uv + float2( texel_size.x, 0.0), 0.0);

    float min_luma = min(c, min(min(n, s), min(w, e)));
    float max_luma = max(c, max(max(n, s), max(w, e)));

    float contrast = max_luma - min_luma;
    float weight = -lerp(0.0, 0.18, saturate(sharpness)) * saturate(1.0 - contrast * 0.65);
    float sharp_y = (c + weight * (n + s + w + e)) / (1.0 + 4.0 * weight);
    return clamp(sharp_y, min_luma, max_luma);
}

float3 decode_video_rgb(float2 norm_screen_uv) {
    float2 clamped_uv = min(saturate(norm_screen_uv) * uv_scale, uv_scale - texel_size * 0.5);
    float y_raw = sample_y_cas(clamped_uv, render_flags.x);
    float2 uv_raw = texUV.Sample(samp, clamped_uv) - float2(0.5, 0.5);

    float y_val;
    float u;
    float v;
    if (render_flags.y > 0.5) {
        y_val = y_raw;
        u = uv_raw.x;
        v = uv_raw.y;
    } else {
        y_val = (y_raw - (16.0 / 255.0)) * (255.0 / 219.0);
        u = uv_raw.x * (255.0 / 224.0);
        v = uv_raw.y * (255.0 / 224.0);
    }

    float r = saturate(y_val + 1.5748 * v);
    float g = saturate(y_val - 0.1873 * u - 0.4681 * v);
    float b = saturate(y_val + 1.8556 * u);
    return float3(r, g, b);
}

float4 ps_main(VSOut i) : SV_Target {
    // Fullscreen mode: unrounded crisp video across the active aspect-ratio viewport (+ optical GPU zoom/pan)
    if (render_flags.z > 0.5) {
        if (shell_metrics.w < 0.5) {
            return float4(0.043, 0.051, 0.067, 1.0);
        }
        float2 vis = clamp(zoom_pan.xy, float2(0.01, 0.01), float2(1.0, 1.0));
        float2 zoomed_uv = (i.uv - 0.5) * vis + 0.5 + zoom_pan.zw;
        float3 rgb = decode_video_rgb(saturate(zoomed_uv));
        return float4(rgb, 1.0);
    }

    // Floating Apple Device Shell mode (pixel coordinates inside the shell viewport)
    float2 p = i.uv * vp_size;

    float2 c_center = chassis_rect.xy + chassis_rect.zw * 0.5;
    float2 c_half   = chassis_rect.zw * 0.5;
    float  outer_r  = shell_metrics.x;
    float  d_outer  = sd_round_box(p, c_center, c_half, outer_r);

    // Outside chassis: smooth ambient drop-shadow fading to 0.0 premultiplied alpha
    if (d_outer > 0.6) {
        float2 p_shadow = p - float2(0.0, 2.5);
        float d_sh = max(sd_round_box(p_shadow, c_center, c_half, outer_r), 0.0);
        float sh_alpha = exp(-d_sh * 0.28) * 0.42;
        return float4(0.0, 0.0, 0.0, sh_alpha);
    }

    float outer_cov = 1.0 - smoothstep(-0.6, 0.6, d_outer);

    // Anodized Space Titanium metallic outer rim -> Piano-black obsidian inner bezel
    float rim_px = shell_metrics.z;
    float norm_y = saturate((p.y - chassis_rect.y) / max(chassis_rect.w, 1.0));
    float3 rim_col = lerp(float3(0.38, 0.41, 0.47), float3(0.17, 0.19, 0.23), norm_y);
    float3 bezel_col = float3(0.031, 0.035, 0.045);
    float rim_blend = smoothstep(-rim_px - 0.8, -rim_px + 0.6, d_outer);
    float3 shell_rgb = lerp(bezel_col, rim_col, rim_blend);

    // Inner OLED / Liquid Retina screen SDF
    float2 s_center = screen_rect.xy + screen_rect.zw * 0.5;
    float2 s_half   = screen_rect.zw * 0.5;
    float  screen_r = shell_metrics.y;
    float  d_screen = sd_round_box(p, s_center, s_half, screen_r);

    // Subtle 1px inner glass edge reflection around screen
    float inner_edge = 1.0 - smoothstep(0.0, 1.4, abs(d_screen - 0.7));
    shell_rgb += float3(0.055, 0.065, 0.085) * inner_edge;

    float screen_cov = 1.0 - smoothstep(-0.6, 0.6, d_screen);
    float3 screen_rgb;
    if (shell_metrics.w > 0.5) {
        float2 screen_uv = (p - screen_rect.xy) / max(screen_rect.zw, float2(1.0, 1.0));
        screen_rgb = decode_video_rgb(screen_uv);
    } else {
        // Standby deep OLED surface
        screen_rgb = lerp(float3(0.058, 0.067, 0.088), float3(0.039, 0.045, 0.060), norm_y);
    }

    float3 final_rgb = lerp(shell_rgb, screen_rgb, screen_cov);
    // Premultiplied alpha output for DirectComposition
    return float4(final_rgb * outer_cov, outer_cov);
}
"#;

pub struct D3D11Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    _dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb_params: ID3D11Buffer,
    sampler: ID3D11SamplerState,

    nv12_tex: Option<ID3D11Texture2D>,
    srv_y: Option<ID3D11ShaderResourceView>,
    srv_uv: Option<ID3D11ShaderResourceView>,
    dummy_srv_y: ID3D11ShaderResourceView,
    dummy_srv_uv: ID3D11ShaderResourceView,
    surface_w: u32,
    surface_h: u32,
    visible_w: u32,
    visible_h: u32,
    win_w: u32,
    win_h: u32,
}

impl D3D11Renderer {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        unsafe {
            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;

            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice failed")?;

            let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned null device"))?;
            let context =
                context.ok_or_else(|| anyhow!("D3D11CreateDevice returned null context"))?;

            // Enable D3D11 multithread protection on BOTH context and device so Media Foundation NVDEC
            // and the main DirectComposition render loop never race on subresource state!
            if let Ok(mt) = context.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            } else if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dxgi_device: IDXGIDevice = device.cast()?;
            if let Ok(dxgi_dev1) = device.cast::<IDXGIDevice1>() {
                let _ = dxgi_dev1.SetMaximumFrameLatency(1);
            }
            let adapter = dxgi_device.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            // DirectComposition Premultiplied-Alpha Flip-Discard SwapChain:
            // Combined with event-driven Present(0), new NVDEC frames discard any uncomposited buffer
            // and hit DWM on the very next scanout with 0.0ms CPU wait on the main RawInput thread!
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width.max(1),
                Height: height.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };

            let swap_chain = factory
                .CreateSwapChainForComposition(&device, &desc, None)
                .context("CreateSwapChainForComposition failed")?;

            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .context("DCompositionCreateDevice failed")?;
            let dcomp_target = dcomp_device
                .CreateTargetForHwnd(hwnd, true)
                .context("CreateTargetForHwnd failed")?;
            let dcomp_visual = dcomp_device
                .CreateVisual()
                .context("CreateVisual failed")?;
            dcomp_visual
                .SetContent(&swap_chain)
                .context("SetContent(swap_chain) failed")?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .context("SetRoot(visual) failed")?;
            dcomp_device.Commit().context("dcomp Commit failed")?;

            let vs_blob = compile_shader(NV12_SHADER_HLSL, "vs_main\0", "vs_5_0\0")?;
            let ps_blob = compile_shader(NV12_SHADER_HLSL, "ps_main\0", "ps_5_0\0")?;

            let mut vs: Option<ID3D11VertexShader> = None;
            device.CreateVertexShader(
                std::slice::from_raw_parts(
                    vs_blob.GetBufferPointer() as *const u8,
                    vs_blob.GetBufferSize(),
                ),
                None,
                Some(&mut vs),
            )?;
            let vs = vs.ok_or_else(|| anyhow!("CreateVertexShader returned null"))?;

            let mut ps: Option<ID3D11PixelShader> = None;
            device.CreatePixelShader(
                std::slice::from_raw_parts(
                    ps_blob.GetBufferPointer() as *const u8,
                    ps_blob.GetBufferSize(),
                ),
                None,
                Some(&mut ps),
            )?;
            let ps = ps.ok_or_else(|| anyhow!("CreatePixelShader returned null"))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<VideoShaderParams>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cb_params: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cb_params))?;
            let cb_params = cb_params.ok_or_else(|| anyhow!("CreateBuffer(VideoParams) failed"))?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler: Option<ID3D11SamplerState> = None;
            device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;
            let sampler = sampler.ok_or_else(|| anyhow!("CreateSamplerState returned null"))?;

            // 64x64 macroblock-aligned dummy NV12 SRVs bound during Idle Standby bezel rendering
            let (_, dummy_srv_y, dummy_srv_uv) =
                create_nv12_resources(&device, 64, 64).context("Dummy 64x64 NV12 init failed")?;

            let mut renderer = Self {
                device,
                context,
                swap_chain,
                _dcomp_device: dcomp_device,
                _dcomp_target: dcomp_target,
                _dcomp_visual: dcomp_visual,
                rtv: None,
                vs,
                ps,
                cb_params,
                sampler,
                nv12_tex: None,
                srv_y: None,
                srv_uv: None,
                dummy_srv_y,
                dummy_srv_uv,
                surface_w: 0,
                surface_h: 0,
                visible_w: 0,
                visible_h: 0,
                win_w: width.max(1),
                win_h: height.max(1),
            };
            renderer.create_rtv()?;
            info!(
                width,
                height,
                "Initialized DirectComposition Transparent Apple Bezel Renderer"
            );
            Ok(renderer)
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn window_size(&self) -> (u32, u32) {
        (self.win_w, self.win_h)
    }

    pub fn video_size(&self) -> (u32, u32) {
        (self.visible_w, self.visible_h)
    }

    /// Computes `(viewport, visible_uv_fraction, zoomed_size_phys)` for Fullscreen mode at `zoom`.
    /// Expands the video uniformly along BOTH width and height into available monitor space before clipping.
    pub fn fullscreen_zoom_metrics(&self, zoom: f32) -> (D3D11_VIEWPORT, [f32; 2], [f32; 2]) {
        let z = zoom.clamp(1.0, 4.0);
        let ww = self.win_w.max(1) as f32;
        let wh = self.win_h.max(1) as f32;
        let base = compute_aspect_viewport(self.win_w, self.win_h, self.visible_w, self.visible_h);
        let zoomed_w = (base.Width * z).max(1.0);
        let zoomed_h = (base.Height * z).max(1.0);
        let disp_w = zoomed_w.min(ww).round().max(1.0);
        let disp_h = zoomed_h.min(wh).round().max(1.0);
        let vp = D3D11_VIEWPORT {
            TopLeftX: ((ww - disp_w) * 0.5).floor(),
            TopLeftY: ((wh - disp_h) * 0.5).floor(),
            Width: disp_w,
            Height: disp_h,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let vis_u = (disp_w / zoomed_w).clamp(0.01, 1.0);
        let vis_v = (disp_h / zoomed_h).clamp(0.01, 1.0);
        (vp, [vis_u, vis_v], [zoomed_w, zoomed_h])
    }

    /// Returns true if `(phys_x, phys_y)` lies inside the active (possibly zoomed) video viewport in Fullscreen mode.
    /// Returns false in the empty letterbox/pillarbox margins (or anywhere if no video is connected).
    pub fn is_inside_fullscreen_video(&self, phys_x: f32, phys_y: f32, zoom: f32) -> bool {
        if self.visible_w == 0 || self.visible_h == 0 {
            return false;
        }
        let (vp, _, _) = self.fullscreen_zoom_metrics(zoom);
        phys_x >= vp.TopLeftX
            && phys_x <= vp.TopLeftX + vp.Width
            && phys_y >= vp.TopLeftY
            && phys_y <= vp.TopLeftY + vp.Height
    }

    pub fn clear_video(&mut self) {
        self.nv12_tex = None;
        self.srv_y = None;
        self.srv_uv = None;
        self.surface_w = 0;
        self.surface_h = 0;
        self.visible_w = 0;
        self.visible_h = 0;
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 || (self.win_w == width && self.win_h == height) {
            return Ok(());
        }
        self.win_w = width;
        self.win_h = height;
        self.rtv = None;
        unsafe {
            self.context.OMSetRenderTargets(None, None);
            self.swap_chain.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
        }
        self.create_rtv()
    }

    fn create_rtv(&mut self) -> Result<()> {
        unsafe {
            let back_buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            self.device
                .CreateRenderTargetView(&back_buffer, None, Some(&mut rtv))?;
            self.rtv = rtv;
            Ok(())
        }
    }

    pub fn upload_gpu_frame(&mut self, frame: &DecodedGpuFrame) -> Result<()> {
        if frame.surface_width == 0 || frame.surface_height == 0 {
            return Ok(());
        }
        if self.surface_w != frame.surface_width
            || self.surface_h != frame.surface_height
            || self.nv12_tex.is_none()
        {
            let w = (frame.surface_width + 1) & !1;
            let h = (frame.surface_height + 1) & !1;
            let (tex, sy, suv) = create_nv12_resources(&self.device, w, h)?;
            self.nv12_tex = Some(tex);
            self.srv_y = Some(sy);
            self.srv_uv = Some(suv);
            self.surface_w = w;
            self.surface_h = h;
        }
        self.visible_w = frame.visible_width.max(1).min(self.surface_w);
        self.visible_h = frame.visible_height.max(1).min(self.surface_h);

        if let Some(dst_tex) = &self.nv12_tex {
            unsafe {
                let src_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: self.surface_w,
                    bottom: self.surface_h,
                    back: 1,
                };
                self.context.CopySubresourceRegion(
                    dst_tex,
                    0,
                    0,
                    0,
                    0,
                    &frame.texture,
                    frame.subresource_index,
                    Some(&src_box),
                );
            }
        }
        Ok(())
    }

    pub fn render_frame<F>(
        &mut self,
        shell: &DeviceShellLayout,
        ppp: f32,
        is_fullscreen: bool,
        sharpness: f32,
        full_range: bool,
        fullscreen_zoom: f32,
        fullscreen_pan: [f32; 2],
        overlay_pass: F,
    ) -> Result<()>
    where
        F: FnOnce(&ID3D11Device, &ID3D11DeviceContext, &ID3D11RenderTargetView, u32, u32),
    {
        unsafe {
            let Some(rtv) = &self.rtv else {
                return Ok(());
            };

            // Fully transparent clear in Floating Bezel mode; dark charcoal in F11 Fullscreen mode
            let clear_color = if is_fullscreen {
                [0.043f32, 0.051f32, 0.067f32, 1.0f32]
            } else {
                [0.0f32, 0.0f32, 0.0f32, 0.0f32]
            };
            self.context.ClearRenderTargetView(rtv, &clear_color);
            self.context
                .OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);

            let has_video = self.srv_y.is_some() && self.srv_uv.is_some();
            let sw = self.surface_w.max(2) as f32;
            let sh = self.surface_h.max(2) as f32;
            let vw = self.visible_w.max(2) as f32;
            let vh = self.visible_h.max(2) as f32;

            let (vp, zoom_pan) = if is_fullscreen {
                let (fs_vp, vis, _) = self.fullscreen_zoom_metrics(fullscreen_zoom);
                let max_pan_x = 0.5 * (1.0 - vis[0]);
                let max_pan_y = 0.5 * (1.0 - vis[1]);
                (
                    fs_vp,
                    [
                        vis[0],
                        vis[1],
                        fullscreen_pan[0].clamp(-max_pan_x, max_pan_x),
                        fullscreen_pan[1].clamp(-max_pan_y, max_pan_y),
                    ],
                )
            } else {
                let shell_vp_w =
                    ((shell.chassis_rect[0] + shell.chassis_rect[2] + shell.shadow_pad) * ppp)
                        .round()
                        .min(self.win_w as f32);
                let shell_vp_h =
                    ((shell.chassis_rect[1] + shell.chassis_rect[3] + shell.shadow_pad) * ppp)
                        .round()
                        .min(self.win_h as f32);
                (
                    D3D11_VIEWPORT {
                        TopLeftX: 0.0,
                        TopLeftY: 0.0,
                        Width: shell_vp_w.max(1.0),
                        Height: shell_vp_h.max(1.0),
                        MinDepth: 0.0,
                        MaxDepth: 1.0,
                    },
                    [1.0, 1.0, 0.0, 0.0],
                )
            };

            let outer_r = (shell.screen_radius + shell.bezel_thickness + shell.rim_thickness) * ppp;
            let screen_r = shell.screen_radius * ppp;
            let rim_px = shell.rim_thickness * ppp;

            let params = VideoShaderParams {
                uv_scale: if has_video {
                    [vw / sw, vh / sh]
                } else {
                    [1.0, 1.0]
                },
                texel_size: [1.0 / sw, 1.0 / sh],
                vp_size: [vp.Width, vp.Height],
                _pad0: [0.0, 0.0],
                chassis_rect: [
                    shell.chassis_rect[0] * ppp,
                    shell.chassis_rect[1] * ppp,
                    shell.chassis_rect[2] * ppp,
                    shell.chassis_rect[3] * ppp,
                ],
                screen_rect: [
                    shell.screen_rect[0] * ppp,
                    shell.screen_rect[1] * ppp,
                    shell.screen_rect[2] * ppp,
                    shell.screen_rect[3] * ppp,
                ],
                shell_metrics: [
                    outer_r,
                    screen_r,
                    rim_px,
                    if has_video { 1.0 } else { 0.0 },
                ],
                render_flags: [
                    sharpness.clamp(0.0, 1.0),
                    if full_range { 1.0 } else { 0.0 },
                    if is_fullscreen { 1.0 } else { 0.0 },
                    0.0,
                ],
                zoom_pan,
            };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .context
                .Map(&self.cb_params, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .is_ok()
            {
                *(mapped.pData as *mut VideoShaderParams) = params;
                self.context.Unmap(&self.cb_params, 0);
            }

            let sy = self.srv_y.as_ref().unwrap_or(&self.dummy_srv_y).clone();
            let suv = self.srv_uv.as_ref().unwrap_or(&self.dummy_srv_uv).clone();

            self.context.RSSetViewports(Some(&[vp]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.IASetInputLayout(None);
            self.context.VSSetShader(&self.vs, None);
            self.context
                .VSSetConstantBuffers(0, Some(&[Some(self.cb_params.clone())]));
            self.context.PSSetShader(&self.ps, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.cb_params.clone())]));
            self.context
                .PSSetShaderResources(0, Some(&[Some(sy), Some(suv)]));
            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context.Draw(3, 0);
            self.context.PSSetShaderResources(0, Some(&[None, None]));

            // Pass 2: Detached right action bar + Settings drawer + Standby text
            overlay_pass(&self.device, &self.context, rtv, self.win_w, self.win_h);

            // SyncInterval = 0 on FLIP_DISCARD DirectComposition SwapChain:
            // Zero CPU blocking (keeps 1000Hz WM_INPUT unblocked!) and immediately promotes the latest
            // decoded NVDEC frame to DWM tear-free composition!
            self.swap_chain
                .Present(0, Default::default())
                .ok()
                .context("DXGI SwapChain Present(0) failed")?;
        }
        Ok(())
    }
}

fn create_nv12_resources(
    device: &ID3D11Device,
    w: u32,
    h: u32,
) -> Result<(
    ID3D11Texture2D,
    ID3D11ShaderResourceView,
    ID3D11ShaderResourceView,
)> {
    unsafe {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        device.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let tex = tex.ok_or_else(|| anyhow!("CreateTexture2D(NV12) returned null"))?;

        let srv_y_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8_UNORM,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv_y: Option<ID3D11ShaderResourceView> = None;
        device.CreateShaderResourceView(&tex, Some(&srv_y_desc), Some(&mut srv_y))?;
        let srv_y = srv_y.ok_or_else(|| anyhow!("CreateSRV(Y) returned null"))?;

        let srv_uv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8_UNORM,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv_uv: Option<ID3D11ShaderResourceView> = None;
        device.CreateShaderResourceView(&tex, Some(&srv_uv_desc), Some(&mut srv_uv))?;
        let srv_uv = srv_uv.ok_or_else(|| anyhow!("CreateSRV(UV) returned null"))?;

        Ok((tex, srv_y, srv_uv))
    }
}

fn compute_aspect_viewport(win_w: u32, win_h: u32, vid_w: u32, vid_h: u32) -> D3D11_VIEWPORT {
    let ww = win_w.max(1) as f32;
    let wh = win_h.max(1) as f32;
    if vid_w == 0 || vid_h == 0 {
        return D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: ww,
            Height: wh,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
    }

    let win_aspect = ww / wh;
    let vid_aspect = (vid_w as f32) / (vid_h as f32);

    let (vp_w, vp_h) = if win_aspect > vid_aspect {
        ((wh * vid_aspect).round(), wh)
    } else {
        (ww, (ww / vid_aspect).round())
    };

    D3D11_VIEWPORT {
        TopLeftX: ((ww - vp_w) * 0.5).floor(),
        TopLeftY: ((wh - vp_h) * 0.5).floor(),
        Width: vp_w,
        Height: vp_h,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    }
}

fn compile_shader(source: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut err_blob: Option<ID3DBlob> = None;
        let hr = D3DCompile(
            source.as_ptr() as *const _,
            source.len(),
            None,
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            0,
            0,
            &mut blob,
            Some(&mut err_blob),
        );
        if hr.is_err() {
            let msg = err_blob
                .map(|b| {
                    std::str::from_utf8(std::slice::from_raw_parts(
                        b.GetBufferPointer() as *const u8,
                        b.GetBufferSize(),
                    ))
                    .unwrap_or("unknown HLSL error")
                    .to_string()
                })
                .unwrap_or_else(|| format!("{hr:?}"));
            return Err(anyhow!("HLSL compile error ({entry}): {msg}"));
        }
        blob.ok_or_else(|| anyhow!("D3DCompile returned empty blob"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP,
    };

    #[test]
    fn d3d11_directcomposition_renderer_initializes_on_gpu() {
        unsafe {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let title: Vec<u16> = "test\0".encode_utf16().collect();
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                400,
                600,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let mut renderer = match D3D11Renderer::new(hwnd, 400, 600) {
                Ok(r) => r,
                Err(err) => {
                    let _ = DestroyWindow(hwnd);
                    panic!("D3D11Renderer::new failed: {err:#}");
                }
            };
            let shell = DeviceShellLayout::compute(0, 0, 1.0, true, false);
            let frame_res = renderer.render_frame(
                &shell,
                1.0,
                false,
                0.35,
                true,
                1.0,
                [0.0, 0.0],
                |_, _, _, _, _| {},
            );
            let _ = DestroyWindow(hwnd);
            if let Err(err) = frame_res {
                panic!("DirectComposition Present(0) render_frame failed: {err:#}");
            }
        }
    }
}
