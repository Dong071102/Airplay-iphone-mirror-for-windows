use crate::video::receiver::VideoCodec;
use anyhow::{anyhow, Context, Result};
use std::mem::ManuallyDrop;
use std::ptr;
use tracing::{info, warn};
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFTransform,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFStartup, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_VERSION,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFSTARTUP_NOSOCKET,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

/// CLSID_CMSH264DecoderMFT ({62CE7E72-4C71-4D20-B15D-452831A87D9D})
const CLSID_MS_H264_DECODER_MFT: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);

/// Zero-copy decoded video frame residing in GPU VRAM (NV12 texture + subresource slice).
pub struct DecodedGpuFrame {
    pub texture: ID3D11Texture2D,
    pub subresource_index: u32,
    /// Padded surface dimensions (aligned to 16-pixel H.264 macroblocks, e.g. 2432x1680 or 1568x1088)
    pub surface_width: u32,
    pub surface_height: u32,
    /// Visible active picture dimensions (e.g. 2420x1668 or 1568x1080) to avoid stretching macroblock padding
    pub visible_width: u32,
    pub visible_height: u32,
    /// Keeps the underlying Media Foundation sample alive while the GPU texture is being copied/rendered.
    _sample: IMFSample,
}

// SAFETY: ID3D11Texture2D and IMFSample are thread-safe COM interfaces (MTA + D3D11Multithread enabled).
unsafe impl Send for DecodedGpuFrame {}

/// Hardware-accelerated Windows Media Foundation Video Decoder bound to D3D11 (NVDEC on RTX 3060).
pub struct HardwareVideoDecoder {
    mft: IMFTransform,
    _device_manager: IMFDXGIDeviceManager,
    codec: VideoCodec,
    surface_width: u32,
    surface_height: u32,
    visible_width: u32,
    visible_height: u32,
    mft_provides_samples: bool,
    logged_first_output: bool,
}

impl HardwareVideoDecoder {
    pub fn new(
        d3d_device: &ID3D11Device,
        codec: VideoCodec,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup failed")?;

            let mut reset_token = 0u32;
            let mut device_manager: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut device_manager)
                .context("MFCreateDXGIDeviceManager failed")?;
            let device_manager =
                device_manager.ok_or_else(|| anyhow!("Failed to create DXGI Device Manager"))?;
            device_manager
                .ResetDevice(d3d_device, reset_token)
                .context("ResetDevice on DXGI Device Manager failed")?;

            let clsid = match codec {
                VideoCodec::H264 => CLSID_MS_H264_DECODER_MFT,
                VideoCodec::Hevc => CLSID_MS_H264_DECODER_MFT, // Fallback until HEVC MFT enum is added
            };
            let mft: IMFTransform =
                CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER)
                    .context("CoCreateInstance for H.264 MFT failed")?;

            // Enable ultra-low-latency mode (0-frame reorder delay)
            if let Ok(attrs) = mft.GetAttributes() {
                if let Err(err) = attrs.SetUINT32(&MF_LOW_LATENCY, 1) {
                    warn!(%err, "Could not set MF_LOW_LATENCY attribute");
                }
            }

            // Bind D3D11 device manager for zero-copy NVDEC hardware decoding
            let mgr_raw = device_manager.as_raw() as usize;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_raw)
                .context("MFT_MESSAGE_SET_D3D_MANAGER failed")?;

            // IMPORTANT: Set MF_LOW_LATENCY *after* MFT_MESSAGE_SET_D3D_MANAGER as well, because
            // binding a DXGI device manager resets MFT internal decoder attributes!
            if let Ok(attrs) = mft.GetAttributes() {
                if let Err(err) = attrs.SetUINT32(&MF_LOW_LATENCY, 1) {
                    warn!(%err, "Could not set MF_LOW_LATENCY after D3D manager bind");
                }
            }

            let mut decoder = Self {
                mft,
                _device_manager: device_manager,
                codec,
                surface_width: width.max(16),
                surface_height: height.max(16),
                visible_width: width.max(16),
                visible_height: height.max(16),
                mft_provides_samples: true,
                logged_first_output: false,
            };
            decoder.configure_media_types()?;
            decoder
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            info!(
                codec = ?codec,
                width = decoder.visible_width,
                height = decoder.visible_height,
                "Initialized Media Foundation D3D11 Hardware Video Decoder (Low-Latency)"
            );
            Ok(decoder)
        }
    }

    fn configure_media_types(&mut self) -> Result<()> {
        unsafe {
            let input_type: IMFMediaType = MFCreateMediaType()?;
            input_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            let subtype = match self.codec {
                VideoCodec::H264 => MFVideoFormat_H264,
                VideoCodec::Hevc => MFVideoFormat_HEVC,
            };
            input_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            input_type.SetUINT64(
                &MF_MT_FRAME_SIZE,
                ((self.visible_width as u64) << 32) | (self.visible_height as u64),
            )?;
            input_type.SetUINT64(&MF_MT_FRAME_RATE, (60u64 << 32) | 1u64)?;
            self.mft
                .SetInputType(0, &input_type, 0)
                .context("MFT SetInputType failed")?;

            self.select_nv12_output_type()
        }
    }

    fn select_nv12_output_type(&mut self) -> Result<()> {
        unsafe {
            let mut idx = 0u32;
            while let Ok(out_type) = self.mft.GetOutputAvailableType(0, idx) {
                if let Ok(subtype) = out_type.GetGUID(&MF_MT_SUBTYPE) {
                    if subtype == MFVideoFormat_NV12 {
                        self.mft
                            .SetOutputType(0, &out_type, 0)
                            .context("MFT SetOutputType(NV12) failed")?;
                        if let Ok(packed) = out_type.GetUINT64(&MF_MT_FRAME_SIZE) {
                            let w = (packed >> 32) as u32;
                            let h = (packed & 0xFFFF_FFFF) as u32;
                            if w > 0 && h > 0 {
                                self.surface_width = w;
                                self.surface_height = h;
                            }
                        }
                        let stream_info = self.mft.GetOutputStreamInfo(0)?;
                        self.mft_provides_samples =
                            (stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                        info!(
                            surface_width = self.surface_width,
                            surface_height = self.surface_height,
                            visible_width = self.visible_width,
                            visible_height = self.visible_height,
                            provides_samples = self.mft_provides_samples,
                            stream_flags = format_args!("0x{:X}", stream_info.dwFlags),
                            "Selected NV12 D3D11 output format"
                        );
                        return Ok(());
                    }
                }
                idx += 1;
            }
            Err(anyhow!("NV12 output type not offered by Media Foundation MFT"))
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.visible_width, self.visible_height)
    }

    pub fn set_visible_size(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.visible_width = width;
            self.visible_height = height;
        }
    }

    pub fn flush(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = self
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
    }

    /// Feeds one Annex-B frame/config packet and drains all immediately available decoded GPU frames.
    pub fn decode(
        &mut self,
        annex_b: &[u8],
        pts_100ns: i64,
    ) -> Result<Vec<DecodedGpuFrame>> {
        unsafe {
            let sample: IMFSample = MFCreateSample()?;
            let buffer = MFCreateMemoryBuffer(annex_b.len() as u32)?;
            let mut dst_ptr = ptr::null_mut();
            buffer.Lock(&mut dst_ptr, None, None)?;
            ptr::copy_nonoverlapping(annex_b.as_ptr(), dst_ptr, annex_b.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(annex_b.len() as u32)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts_100ns)?;

            if let Err(err) = self.mft.ProcessInput(0, &sample, 0) {
                warn!(%err, "MFT ProcessInput returned error");
            }

            let mut frames = Vec::new();
            loop {
                let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(None),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;

                match self.mft.ProcessOutput(0, &mut out_buf, &mut status) {
                    Ok(()) => {
                        let sample_opt = ManuallyDrop::take(&mut out_buf[0].pSample);
                        let _events_opt = ManuallyDrop::take(&mut out_buf[0].pEvents);
                        if let Some(out_sample) = sample_opt {
                            match self.extract_gpu_frame(out_sample) {
                                Ok(frame) => {
                                    if !self.logged_first_output {
                                        self.logged_first_output = true;
                                        info!(
                                            surface_w = frame.surface_width,
                                            surface_h = frame.surface_height,
                                            visible_w = frame.visible_width,
                                            visible_h = frame.visible_height,
                                            subresource = frame.subresource_index,
                                            "First NVDEC Zero-Copy GPU frame decoded!"
                                        );
                                    }
                                    frames.push(frame);
                                }
                                Err(err) => warn!(%err, "Failed to extract DXGI GPU frame"),
                            }
                        }
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        info!("MFT reported MF_E_TRANSFORM_STREAM_CHANGE, re-selecting NV12");
                        self.select_nv12_output_type()?;
                        continue;
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        break;
                    }
                    Err(err) => {
                        warn!(%err, "MFT ProcessOutput returned error");
                        break;
                    }
                }
            }
            Ok(frames)
        }
    }

    fn extract_gpu_frame(&self, sample: IMFSample) -> Result<DecodedGpuFrame> {
        unsafe {
            let media_buf = sample.GetBufferByIndex(0)?;
            let dxgi_buf: IMFDXGIBuffer = media_buf
                .cast()
                .context("Decoded Media Foundation buffer is not a D3D11 DXGI surface")?;
            let subresource_index = dxgi_buf.GetSubresourceIndex()?;
            let mut tex_ptr: *mut std::ffi::c_void = ptr::null_mut();
            dxgi_buf.GetResource(&ID3D11Texture2D::IID, &mut tex_ptr)?;
            let texture = ID3D11Texture2D::from_raw(tex_ptr);

            Ok(DecodedGpuFrame {
                texture,
                subresource_index,
                surface_width: self.surface_width,
                surface_height: self.surface_height,
                visible_width: self.visible_width.min(self.surface_width),
                visible_height: self.visible_height.min(self.surface_height),
                _sample: sample,
            })
        }
    }
}
