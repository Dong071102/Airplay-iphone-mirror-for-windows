use anyhow::{anyhow, Result};
use egui::{ClippedPrimitive, ImageData, TextureId, TexturesDelta};
use std::collections::HashMap;
use std::mem::size_of;
use windows::core::PCSTR;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11InputLayout,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_INDEX_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VERTEX_BUFFER,
    D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER,
    D3D11_CPU_ACCESS_WRITE, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_WRITE_DISCARD, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_SAMPLER_DESC, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};

const EGUI_HLSL: &str = r#"
cbuffer ScreenSize : register(b0) {
    float2 screen_size;
    float2 _pad;
};

struct VSIn {
    float2 pos : POSITION;
    float2 uv  : TEXCOORD0;
    float4 col : COLOR0;
};

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
    float4 col : COLOR0;
};

VSOut vs_main(VSIn i) {
    VSOut o;
    float2 ndc = float2(
        (i.pos.x / screen_size.x) * 2.0 - 1.0,
        1.0 - (i.pos.y / screen_size.y) * 2.0
    );
    o.pos = float4(ndc, 0.0, 1.0);
    o.uv = i.uv;
    o.col = i.col;
    return o;
}

Texture2D    tex  : register(t0);
SamplerState samp : register(s0);

float4 ps_main(VSOut i) : SV_Target {
    return i.col * tex.Sample(samp, i.uv);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    col: [u8; 4],
}

struct ManagedTexture {
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
}

/// Minimal zero-bloat Direct3D 11 painter for `egui` 0.30.
pub struct EguiD3D11Painter {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    input_layout: ID3D11InputLayout,
    cb_screen: ID3D11Buffer,
    blend_state: ID3D11BlendState,
    raster_state: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    textures: HashMap<TextureId, ManagedTexture>,
}

impl EguiD3D11Painter {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            let vs_blob = compile_hlsl(EGUI_HLSL, "vs_main\0", "vs_5_0\0")?;
            let ps_blob = compile_hlsl(EGUI_HLSL, "ps_main\0", "ps_5_0\0")?;
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );

            let mut vs: Option<ID3D11VertexShader> = None;
            device.CreateVertexShader(vs_bytes, None, Some(&mut vs))?;
            let vs = vs.ok_or_else(|| anyhow!("egui VS creation failed"))?;

            let mut ps: Option<ID3D11PixelShader> = None;
            device.CreatePixelShader(ps_bytes, None, Some(&mut ps))?;
            let ps = ps.ok_or_else(|| anyhow!("egui PS creation failed"))?;

            let layout_desc = [
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"COLOR\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    InputSlot: 0,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let mut input_layout: Option<ID3D11InputLayout> = None;
            device.CreateInputLayout(&layout_desc, vs_bytes, Some(&mut input_layout))?;
            let input_layout = input_layout.ok_or_else(|| anyhow!("egui InputLayout failed"))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cb_screen: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cb_screen))?;
            let cb_screen = cb_screen.ok_or_else(|| anyhow!("egui CB creation failed"))?;

            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend_state: Option<ID3D11BlendState> = None;
            device.CreateBlendState(&blend_desc, Some(&mut blend_state))?;
            let blend_state = blend_state.ok_or_else(|| anyhow!("egui BlendState failed"))?;

            let raster_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                ScissorEnable: true.into(),
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut raster_state: Option<ID3D11RasterizerState> = None;
            device.CreateRasterizerState(&raster_desc, Some(&mut raster_state))?;
            let raster_state = raster_state.ok_or_else(|| anyhow!("egui RasterState failed"))?;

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
            let sampler = sampler.ok_or_else(|| anyhow!("egui SamplerState failed"))?;

            Ok(Self {
                vs,
                ps,
                input_layout,
                cb_screen,
                blend_state,
                raster_state,
                sampler,
                textures: HashMap::new(),
            })
        }
    }

    pub fn update_textures(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        delta: &TexturesDelta,
    ) {
        for (id, image_delta) in &delta.set {
            let rgba: Vec<u8> = match &image_delta.image {
                ImageData::Color(img) => img.pixels.iter().flat_map(|c| c.to_array()).collect(),
                ImageData::Font(img) => img
                    .srgba_pixels(None)
                    .flat_map(|c| c.to_array())
                    .collect(),
            };
            let [w, h] = image_delta.image.size();
            let (w, h) = (w as u32, h as u32);

            if let Some([x, y]) = image_delta.pos {
                if let Some(existing) = self.textures.get(id) {
                    let b = D3D11_BOX {
                        left: x as u32,
                        top: y as u32,
                        front: 0,
                        right: x as u32 + w,
                        bottom: y as u32 + h,
                        back: 1,
                    };
                    unsafe {
                        context.UpdateSubresource(
                            &existing.tex,
                            0,
                            Some(&b),
                            rgba.as_ptr() as *const _,
                            w * 4,
                            0,
                        );
                    }
                    continue;
                }
            }

            if let Ok(managed) = create_rgba_texture(device, w, h, &rgba) {
                self.textures.insert(*id, managed);
            }
        }

        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    pub fn paint(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        rtv: &ID3D11RenderTargetView,
        width: u32,
        height: u32,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
    ) {
        if primitives.is_empty() || width == 0 || height == 0 {
            return;
        }
        unsafe {
            let screen_w = (width as f32) / pixels_per_point;
            let screen_h = (height as f32) / pixels_per_point;

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if context
                .Map(&self.cb_screen, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .is_ok()
            {
                let data = [screen_w, screen_h, 0.0f32, 0.0f32];
                std::ptr::copy_nonoverlapping(data.as_ptr(), mapped.pData as *mut f32, 4);
                context.Unmap(&self.cb_screen, 0);
            }

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            context.RSSetViewports(Some(&[vp]));
            context.RSSetState(&self.raster_state);
            context.OMSetBlendState(&self.blend_state, None, 0xFFFF_FFFF);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.IASetInputLayout(&self.input_layout);
            context.VSSetShader(&self.vs, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.cb_screen.clone())]));
            context.PSSetShader(&self.ps, None);
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));

            for prim in primitives {
                let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive else {
                    continue;
                };
                if mesh.vertices.is_empty() || mesh.indices.is_empty() {
                    continue;
                }
                let Some(tex) = self.textures.get(&mesh.texture_id) else {
                    continue;
                };

                let verts: Vec<GpuVertex> = mesh
                    .vertices
                    .iter()
                    .map(|v| GpuVertex {
                        pos: [v.pos.x, v.pos.y],
                        uv: [v.uv.x, v.uv.y],
                        col: v.color.to_array(),
                    })
                    .collect();

                let vb_desc = D3D11_BUFFER_DESC {
                    ByteWidth: (verts.len() * size_of::<GpuVertex>()) as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                    ..Default::default()
                };
                let vb_data = D3D11_SUBRESOURCE_DATA {
                    pSysMem: verts.as_ptr() as *const _,
                    ..Default::default()
                };
                let mut vb: Option<ID3D11Buffer> = None;
                if device.CreateBuffer(&vb_desc, Some(&vb_data), Some(&mut vb)).is_err() {
                    continue;
                }

                let ib_desc = D3D11_BUFFER_DESC {
                    ByteWidth: (mesh.indices.len() * size_of::<u32>()) as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
                    ..Default::default()
                };
                let ib_data = D3D11_SUBRESOURCE_DATA {
                    pSysMem: mesh.indices.as_ptr() as *const _,
                    ..Default::default()
                };
                let mut ib: Option<ID3D11Buffer> = None;
                if device.CreateBuffer(&ib_desc, Some(&ib_data), Some(&mut ib)).is_err() {
                    continue;
                }

                let clip = prim.clip_rect;
                let rect = RECT {
                    left: ((clip.min.x * pixels_per_point).round() as i32).clamp(0, width as i32),
                    top: ((clip.min.y * pixels_per_point).round() as i32).clamp(0, height as i32),
                    right: ((clip.max.x * pixels_per_point).round() as i32).clamp(0, width as i32),
                    bottom: ((clip.max.y * pixels_per_point).round() as i32)
                        .clamp(0, height as i32),
                };
                if rect.right <= rect.left || rect.bottom <= rect.top {
                    continue;
                }

                let stride = size_of::<GpuVertex>() as u32;
                let offset = 0u32;
                context.RSSetScissorRects(Some(&[rect]));
                context.IASetVertexBuffers(0, 1, Some(&vb), Some(&stride), Some(&offset));
                context.IASetIndexBuffer(&ib.unwrap(), DXGI_FORMAT_R32_UINT, 0);
                context.PSSetShaderResources(0, Some(&[Some(tex.srv.clone())]));
                context.DrawIndexed(mesh.indices.len() as u32, 0, 0);
            }

            // Reset scissor & rasterizer state cleanly for next video frame
            context.RSSetState(None);
            context.OMSetBlendState(None, None, 0xFFFF_FFFF);
            context.PSSetShaderResources(0, Some(&[None]));
        }
    }
}

fn create_rgba_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<ManagedTexture> {
    unsafe {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr() as *const _,
            SysMemPitch: width * 4,
            ..Default::default()
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
        let tex = tex.ok_or_else(|| anyhow!("CreateTexture2D(egui) failed"))?;

        let mut srv: Option<ID3D11ShaderResourceView> = None;
        device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
        let srv = srv.ok_or_else(|| anyhow!("CreateShaderResourceView(egui) failed"))?;

        Ok(ManagedTexture { tex, srv })
    }
}

fn compile_hlsl(source: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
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
            Some(&mut err),
        );
        if hr.is_err() {
            return Err(anyhow!("egui HLSL compile failed ({entry}): {hr:?}"));
        }
        blob.ok_or_else(|| anyhow!("egui HLSL blob empty"))
    }
}
