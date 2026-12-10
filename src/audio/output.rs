use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tracing::{info, warn};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// Shared lock-free audio controls wired directly to the Settings GUI.
#[derive(Clone)]
pub struct AudioControls {
    pub enabled: Arc<AtomicBool>,
    pub volume_bits: Arc<AtomicU32>,
}

impl AudioControls {
    pub fn new(enabled: bool, volume: f32) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            volume_bits: Arc::new(AtomicU32::new(volume.clamp(0.0, 1.0).to_bits())),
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
}

/// Event-driven WASAPI player accepting native 44.1kHz 16-bit Stereo PCM directly from FDK-AAC
/// and delegating sample-rate / channel conversion to the Windows 11 kernel audio engine.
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
                if let Err(err) = run_wasapi_event_loop(ring_bg, controls_bg, running_bg) {
                    warn!(%err, "WASAPI audio thread exited with error");
                }
            })?;

        Ok(Self {
            ring,
            controls,
            running,
        })
    }

    /// Pushes decoded 44.1kHz stereo i16 PCM samples into the jitter buffer.
    pub fn push_stereo_i16_44100(&self, samples: &[i16]) {
        if !self.controls.is_enabled() {
            return;
        }
        if let Ok(mut buf) = self.ring.lock() {
            // Cap jitter buffer at ~180ms (stereo i16 samples) so latency stays tight without dropping frames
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

fn run_wasapi_event_loop(
    ring: Arc<Mutex<VecDeque<i16>>>,
    controls: AudioControls,
    running: Arc<AtomicBool>,
) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("GetDefaultAudioEndpoint failed")?;
        let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

        // Request exact AirPlay native PCM format: 44100 Hz, 16-bit Signed PCM, 2 channels.
        // Windows WASAPI AUTOCONVERTPCM + SRC_DEFAULT_QUALITY handles 44.1kHz -> 48kHz & speaker layout natively.
        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: 44100,
            nAvgBytesPerSec: 44100 * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };

        // 50ms hardware buffer (500_000 * 100ns) with event-driven callback
        let buffer_duration_100ns = 500_000i64;
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

        audio_client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                buffer_duration_100ns,
                0,
                &wfx,
                None,
            )
            .context("WASAPI Initialize(44.1kHz S16LE AUTOCONVERTPCM) failed")?;

        let event = CreateEventW(None, false, false, None)?;
        audio_client.SetEventHandle(event)?;

        let buffer_frames = audio_client.GetBufferSize()?;
        let render_client: IAudioRenderClient = audio_client.GetService()?;

        // Prime initial buffer with silence before starting
        if let Ok(ptr) = render_client.GetBuffer(buffer_frames) {
            std::ptr::write_bytes(ptr, 0, (buffer_frames as usize) * size_of::<i16>() * 2);
            let _ = render_client.ReleaseBuffer(buffer_frames, 0);
        }

        audio_client.Start()?;
        info!(
            sample_rate = 44100,
            channels = 2,
            buffer_frames,
            "WASAPI Event-Driven 44.1kHz S16LE Audio Output started"
        );

        // Wait until 65ms (~6 AAC-ELD frames) accumulate before starting playout to absorb Wi-Fi bursts
        const PREBUFFER_SAMPLES: usize = 44100 * 2 * 65 / 1000;
        let mut buffering = true;
        let mut last_l: i16 = 0;
        let mut last_r: i16 = 0;

        while running.load(Ordering::Relaxed) {
            // Wake immediately when WASAPI requests samples (timeout 20ms for shutdown check)
            let _ = WaitForSingleObject(event, 20);

            let padding = audio_client.GetCurrentPadding().unwrap_or(0);
            let avail_frames = buffer_frames.saturating_sub(padding);
            if avail_frames == 0 {
                continue;
            }

            let Ok(data_ptr) = render_client.GetBuffer(avail_frames) else {
                continue;
            };

            let out_slice = std::slice::from_raw_parts_mut(
                data_ptr as *mut i16,
                (avail_frames as usize) * 2,
            );

            let enabled = controls.is_enabled();
            let vol = if enabled { controls.volume() } else { 0.0 };

            if let Ok(mut buf) = ring.lock() {
                if buffering {
                    if buf.len() >= PREBUFFER_SAMPLES {
                        buffering = false;
                    } else {
                        out_slice.fill(0);
                    }
                }

                if !buffering {
                    let needed_samples = (avail_frames as usize) * 2;
                    for pair in out_slice[..needed_samples].chunks_exact_mut(2) {
                        if buf.len() >= 2 {
                            last_l = buf.pop_front().unwrap_or(0);
                            last_r = buf.pop_front().unwrap_or(0);
                            if vol >= 0.999 {
                                pair[0] = last_l;
                                pair[1] = last_r;
                            } else if vol <= 0.001 {
                                pair[0] = 0;
                                pair[1] = 0;
                            } else {
                                pair[0] = ((last_l as f32) * vol) as i16;
                                pair[1] = ((last_r as f32) * vol) as i16;
                            }
                        } else {
                            // Smoothly decay last sample on transient Wi-Fi jitter instead of hard 0 cliff
                            last_l = ((last_l as i32 * 7) / 8) as i16;
                            last_r = ((last_r as i32 * 7) / 8) as i16;
                            pair[0] = last_l;
                            pair[1] = last_r;
                            if last_l.abs() < 4 && last_r.abs() < 4 {
                                buffering = true;
                            }
                        }
                    }
                }
            } else {
                out_slice.fill(0);
            }

            let _ = render_client.ReleaseBuffer(avail_frames, 0);
        }

        let _ = audio_client.Stop();
        let _ = CloseHandle(event);
        Ok(())
    }
}
