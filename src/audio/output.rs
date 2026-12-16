use anyhow::{anyhow, Context, Result};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tracing::{info, warn};
use windows::core::GUID;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputSampleFormat {
    F32,
    I16,
    I32,
}

/// Shared lock-free audio controls wired directly to the Settings GUI.
#[derive(Clone)]
pub struct AudioControls {
    pub enabled: Arc<AtomicBool>,
    pub volume_bits: Arc<AtomicU32>,
    pub device_ready: Arc<AtomicBool>,
}

impl AudioControls {
    pub fn new(enabled: bool, volume: f32) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            volume_bits: Arc::new(AtomicU32::new(volume.clamp(0.0, 1.0).to_bits())),
            device_ready: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    pub fn is_device_ready(&self) -> bool {
        self.device_ready.load(Ordering::Relaxed)
    }
}

/// Universal Windows 10 / 11 WASAPI player:
/// - Initializes directly against the OS mixer's native `GetMixFormat()` (48kHz/44.1kHz/96kHz, f32/i16/i32, 1..8ch)
///   with automatic fallback from `EVENTCALLBACK` to Polling mode and `AUTOCONVERTPCM` so older Realtek/Intel/HDMI
///   drivers on Windows 10 & i3 laptops never reject initialization.
/// - Automatically recovers & hot-plugs if speakers/headphones are plugged in after launch or switched mid-stream.
#[derive(Clone)]
pub struct WasapiAudioPlayer {
    /// Interleaved stereo i16 samples at 44100 Hz.
    ring: Arc<Mutex<VecDeque<i16>>>,
    controls: AudioControls,
    running: Arc<AtomicBool>,
}

impl WasapiAudioPlayer {
    pub fn start(controls: AudioControls) -> Result<Self> {
        let ring: Arc<Mutex<VecDeque<i16>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(44100 * 2)));
        let running = Arc::new(AtomicBool::new(true));

        let ring_bg = ring.clone();
        let controls_bg = controls.clone();
        let running_bg = running.clone();

        thread::Builder::new()
            .name("wasapi-audio".into())
            .spawn(move || {
                run_wasapi_supervisor(ring_bg, controls_bg, running_bg);
            })?;

        Ok(Self {
            ring,
            controls,
            running,
        })
    }

    /// Pushes decoded 44.1kHz stereo i16 PCM samples into the jitter buffer.
    pub fn push_stereo_i16_44100(&self, samples: &[i16]) {
        if !self.controls.is_enabled() || !self.controls.is_device_ready() {
            return;
        }
        if let Ok(mut buf) = self.ring.lock() {
            const MAX_SAMPLES: usize = 44100 * 2 * 180 / 1000;
            if buf.len() + samples.len() > MAX_SAMPLES {
                let target_keep = 44100 * 2 * 80 / 1000;
                let drop_count = (buf.len() + samples.len()).saturating_sub(target_keep) & !1;
                let actual_drop = drop_count.min(buf.len()) & !1;
                buf.drain(..actual_drop);
            }
            buf.extend(samples.iter().copied());
        }
    }

    pub fn clear(&self) {
        if let Ok(mut buf) = self.ring.lock() {
            buf.clear();
        }
    }
}

impl Drop for WasapiAudioPlayer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

fn run_wasapi_supervisor(
    ring: Arc<Mutex<VecDeque<i16>>>,
    controls: AudioControls,
    running: Arc<AtomicBool>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut logged_wait = false;
    while running.load(Ordering::Relaxed) {
        match run_single_wasapi_session(&ring, &controls, &running) {
            Ok(()) => break,
            Err(err) => {
                controls.device_ready.store(false, Ordering::Relaxed);
                if let Ok(mut b) = ring.lock() {
                    b.clear();
                }
                if !logged_wait {
                    warn!(%err, "WASAPI audio endpoint unavailable or invalidated; waiting for audio device");
                    logged_wait = true;
                }
                for _ in 0..15 {
                    if !running.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    controls.device_ready.store(false, Ordering::Relaxed);
}

unsafe fn parse_mix_format(wfx_ptr: *const WAVEFORMATEX) -> Option<(u32, usize, OutputSampleFormat, usize)> {
    if wfx_ptr.is_null() {
        return None;
    }
    let tag = std::ptr::addr_of!((*wfx_ptr).wFormatTag).read_unaligned();
    let channels = std::ptr::addr_of!((*wfx_ptr).nChannels).read_unaligned() as usize;
    let rate = std::ptr::addr_of!((*wfx_ptr).nSamplesPerSec).read_unaligned();
    let bits = std::ptr::addr_of!((*wfx_ptr).wBitsPerSample).read_unaligned();
    let block_align = std::ptr::addr_of!((*wfx_ptr).nBlockAlign).read_unaligned() as usize;
    let cb_size = std::ptr::addr_of!((*wfx_ptr).cbSize).read_unaligned();

    if channels == 0 || rate == 0 || block_align == 0 {
        return None;
    }

    let fmt = if tag == WAVE_FORMAT_IEEE_FLOAT_TAG && bits == 32 {
        OutputSampleFormat::F32
    } else if tag == WAVE_FORMAT_PCM as u16 && bits == 16 {
        OutputSampleFormat::I16
    } else if tag == WAVE_FORMAT_PCM as u16 && bits == 32 {
        OutputSampleFormat::I32
    } else if tag == WAVE_FORMAT_EXTENSIBLE_TAG && cb_size >= 22 {
        let ext_ptr = wfx_ptr as *const WAVEFORMATEXTENSIBLE;
        let sub = std::ptr::addr_of!((*ext_ptr).SubFormat).read_unaligned();
        if sub == SUBTYPE_IEEE_FLOAT && bits == 32 {
            OutputSampleFormat::F32
        } else if sub == SUBTYPE_PCM && bits == 16 {
            OutputSampleFormat::I16
        } else if sub == SUBTYPE_PCM && bits == 32 {
            OutputSampleFormat::I32
        } else {
            return None;
        }
    } else {
        return None;
    };

    Some((rate, channels, fmt, block_align))
}

struct MixFormatGuard(*mut WAVEFORMATEX);
impl Drop for MixFormatGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0 as *const _));
            }
        }
    }
}

fn run_single_wasapi_session(
    ring: &Arc<Mutex<VecDeque<i16>>>,
    controls: &AudioControls,
    running: &Arc<AtomicBool>,
) -> Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("No default audio render endpoint")?;

        let buffer_duration_100ns = 500_000i64; // 50ms shared buffer
        let fallback_wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: 44100,
            nAvgBytesPerSec: 44100 * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };

        // Cascade across 4 WASAPI Shared-Mode initialization strategies for 100% Win10/Win11 driver compatibility:
        // 1) Native GetMixFormat + EVENTCALLBACK
        // 2) Native GetMixFormat + Polling (0 flags)
        // 3) 44.1kHz S16LE + AUTOCONVERTPCM + EVENTCALLBACK
        // 4) 44.1kHz S16LE + AUTOCONVERTPCM + Polling
        let mut chosen: Option<(IAudioClient, u32, usize, OutputSampleFormat, usize, bool)> = None;

        {
            let probe_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            if let Ok(mix_ptr) = probe_client.GetMixFormat() {
                let _guard = MixFormatGuard(mix_ptr);
                if let Some((rate, ch, fmt, align)) = parse_mix_format(mix_ptr) {
                    if probe_client
                        .Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            buffer_duration_100ns,
                            0,
                            mix_ptr,
                            None,
                        )
                        .is_ok()
                    {
                        chosen = Some((probe_client, rate, ch, fmt, align, true));
                    } else {
                        let poll_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                        if poll_client
                            .Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                0,
                                buffer_duration_100ns,
                                0,
                                mix_ptr,
                                None,
                            )
                            .is_ok()
                        {
                            chosen = Some((poll_client, rate, ch, fmt, align, false));
                        }
                    }
                }
            }
        }

        if chosen.is_none() {
            let auto_flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            let ev_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            if ev_client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    auto_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    buffer_duration_100ns,
                    0,
                    &fallback_wfx,
                    None,
                )
                .is_ok()
            {
                chosen = Some((ev_client, 44100, 2, OutputSampleFormat::I16, 4, true));
            } else {
                let poll_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                poll_client
                    .Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        auto_flags,
                        buffer_duration_100ns,
                        0,
                        &fallback_wfx,
                        None,
                    )
                    .context("All 4 WASAPI audio initialization modes failed")?;
                chosen = Some((poll_client, 44100, 2, OutputSampleFormat::I16, 4, false));
            }
        }

        let (audio_client, dst_rate, dst_channels, sample_fmt, block_align, use_event) =
            chosen.ok_or_else(|| anyhow!("WASAPI client unavailable"))?;

        let event_opt = if use_event {
            let ev = CreateEventW(None, false, false, None)?;
            audio_client.SetEventHandle(ev)?;
            Some(ev)
        } else {
            None
        };

        let buffer_frames = audio_client.GetBufferSize()?;
        let render_client: IAudioRenderClient = audio_client.GetService()?;

        if let Ok(ptr) = render_client.GetBuffer(buffer_frames) {
            std::ptr::write_bytes(ptr, 0, (buffer_frames as usize) * block_align);
            let _ = render_client.ReleaseBuffer(buffer_frames, 0);
        }

        audio_client.Start()?;
        controls.device_ready.store(true, Ordering::Relaxed);
        info!(
            dst_rate,
            dst_channels,
            ?sample_fmt,
            event_driven = use_event,
            buffer_frames,
            "WASAPI Audio Output started cleanly"
        );

        const PREBUFFER_SAMPLES: usize = 44100 * 2 * 65 / 1000;
        let mut resampler = StereoLinearResampler::new(44100, dst_rate);
        let mut buffering = true;

        let loop_res: Result<()> = (|| {
            while running.load(Ordering::Relaxed) {
                if let Some(ev) = event_opt {
                    let _ = WaitForSingleObject(ev, 20);
                } else {
                    thread::sleep(Duration::from_millis(8));
                }

                let padding = audio_client
                    .GetCurrentPadding()
                    .context("WASAPI GetCurrentPadding invalidated")?;
                let avail_frames = buffer_frames.saturating_sub(padding);
                if avail_frames == 0 {
                    continue;
                }

                let data_ptr = render_client
                    .GetBuffer(avail_frames)
                    .context("WASAPI GetBuffer invalidated")?;
                let out_bytes =
                    std::slice::from_raw_parts_mut(data_ptr, (avail_frames as usize) * block_align);

                let enabled = controls.is_enabled();
                let vol = if enabled { controls.volume() } else { 0.0 };

                if let Ok(mut buf) = ring.lock() {
                    if buffering {
                        if buf.len() >= PREBUFFER_SAMPLES {
                            buffering = false;
                        } else {
                            out_bytes.fill(0);
                        }
                    }
                    if !buffering {
                        resampler.render_frames(
                            &mut buf,
                            out_bytes,
                            avail_frames as usize,
                            dst_channels,
                            sample_fmt,
                            vol,
                            &mut buffering,
                        );
                    }
                } else {
                    out_bytes.fill(0);
                }

                render_client
                    .ReleaseBuffer(avail_frames, 0)
                    .context("WASAPI ReleaseBuffer invalidated")?;
            }
            Ok(())
        })();

        let _ = audio_client.Stop();
        if let Some(ev) = event_opt {
            let _ = CloseHandle(ev);
        }
        loop_res
    }
}

/// Stateful zero-allocation fractional resampler converting 44.1kHz stereo `i16` to any WASAPI mix format.
struct StereoLinearResampler {
    step: f64,
    phase: f64,
    prev_l: i16,
    prev_r: i16,
    curr_l: i16,
    curr_r: i16,
    primed: bool,
}

impl StereoLinearResampler {
    fn new(src_rate: u32, dst_rate: u32) -> Self {
        Self {
            step: (src_rate.max(1) as f64) / (dst_rate.max(1) as f64),
            phase: 0.0,
            prev_l: 0,
            prev_r: 0,
            curr_l: 0,
            curr_r: 0,
            primed: false,
        }
    }

    fn pull_next_pair(&mut self, buf: &mut VecDeque<i16>, buffering: &mut bool) {
        self.prev_l = self.curr_l;
        self.prev_r = self.curr_r;
        if buf.len() >= 2 {
            self.curr_l = buf.pop_front().unwrap_or(0);
            self.curr_r = buf.pop_front().unwrap_or(0);
        } else {
            self.curr_l = ((self.curr_l as i32 * 7) / 8) as i16;
            self.curr_r = ((self.curr_r as i32 * 7) / 8) as i16;
            if self.curr_l.abs() < 4 && self.curr_r.abs() < 4 {
                *buffering = true;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_frames(
        &mut self,
        buf: &mut VecDeque<i16>,
        out_bytes: &mut [u8],
        frames: usize,
        dst_channels: usize,
        fmt: OutputSampleFormat,
        vol: f32,
        buffering: &mut bool,
    ) {
        if !self.primed {
            self.pull_next_pair(buf, buffering);
            self.pull_next_pair(buf, buffering);
            self.primed = true;
        }

        let ch_stride = match fmt {
            OutputSampleFormat::F32 | OutputSampleFormat::I32 => 4,
            OutputSampleFormat::I16 => 2,
        };
        let frame_stride = ch_stride * dst_channels;

        for frame_idx in 0..frames {
            while self.phase >= 1.0 {
                self.phase -= 1.0;
                self.pull_next_pair(buf, buffering);
            }

            let t = self.phase as f32;
            let l = (self.prev_l as f32 + (self.curr_l as f32 - self.prev_l as f32) * t) * vol;
            let r = (self.prev_r as f32 + (self.curr_r as f32 - self.prev_r as f32) * t) * vol;
            self.phase += self.step;

            let base = frame_idx * frame_stride;
            if base + frame_stride > out_bytes.len() {
                break;
            }
            let frame_slice = &mut out_bytes[base..base + frame_stride];
            frame_slice.fill(0);

            if dst_channels == 1 {
                write_sample(&mut frame_slice[0..ch_stride], (l + r) * 0.5, fmt);
            } else {
                write_sample(&mut frame_slice[0..ch_stride], l, fmt);
                write_sample(&mut frame_slice[ch_stride..2 * ch_stride], r, fmt);
            }
        }
    }
}

#[inline]
fn write_sample(dst: &mut [u8], sample_i16_scale: f32, fmt: OutputSampleFormat) {
    match fmt {
        OutputSampleFormat::F32 => {
            let v = (sample_i16_scale * (1.0 / 32768.0)).clamp(-1.0, 1.0);
            dst.copy_from_slice(&v.to_le_bytes());
        }
        OutputSampleFormat::I16 => {
            let v = sample_i16_scale.round().clamp(-32768.0, 32767.0) as i16;
            dst.copy_from_slice(&v.to_le_bytes());
        }
        OutputSampleFormat::I32 => {
            let v = (sample_i16_scale * 65536.0)
                .round()
                .clamp(i32::MIN as f32, i32::MAX as f32) as i32;
            dst.copy_from_slice(&v.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_converts_44100_i16_to_48000_f32_cleanly() {
        let mut src = VecDeque::new();
        for _ in 0..441 {
            src.push_back(16384i16);
            src.push_back(-16384i16);
        }
        let mut resampler = StereoLinearResampler::new(44100, 48000);
        let mut out = vec![0u8; 480 * 2 * 4];
        let mut buffering = false;
        resampler.render_frames(
            &mut src,
            &mut out,
            480,
            2,
            OutputSampleFormat::F32,
            1.0,
            &mut buffering,
        );
        let l0 = f32::from_le_bytes(out[0..4].try_into().unwrap());
        let r0 = f32::from_le_bytes(out[4..8].try_into().unwrap());
        assert!((l0 - 0.5).abs() < 0.01);
        assert!((r0 + 0.5).abs() < 0.01);
    }
}
