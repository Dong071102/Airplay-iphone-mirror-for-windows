#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod control;
mod discovery;
mod protocol;
mod ui;
mod video;

use crate::audio::output::{AudioControls, WasapiAudioPlayer};
use crate::audio::receiver::run_audio_receiver;
use crate::config::AppConfig;
use crate::control::ble_hid::{
    BleHidController, CONSUMER_HOME, CONSUMER_KEYBOARD_TOGGLE, CONSUMER_SPOTLIGHT,
};
use crate::control::keymap::{keycode_to_hid_usage, modifiers_to_hid, MOD_LGUI};
use crate::discovery::AirPlayDiscovery;
use crate::protocol::rtsp::{run_rtsp_server, MediaHooks, RtspControl, StreamKeys};
use crate::ui::egui_d3d11::EguiD3D11Painter;
use crate::ui::layout::DeviceShellLayout;
use crate::ui::settings::{HudToast, SettingsUi, StreamStats};
use crate::video::decoder::{DecodedGpuFrame, HardwareVideoDecoder};
use crate::video::receiver::{run_video_receiver, VideoPacket};
use crate::video::renderer::D3D11Renderer;
use anyhow::Result;
use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{watch, RwLock};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::WindowsAndMessaging::ClipCursor;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{
    DeviceEvent, DeviceId, ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::windows::WindowAttributesExtWindows;
use winit::window::{CursorGrabMode, Fullscreen, Icon, Window, WindowId, WindowLevel};

#[derive(Default)]
struct SharedVideoOutput {
    connected: bool,
    latest_frame: Option<DecodedGpuFrame>,
    decoded_count: u64,
}

struct AppMediaHooks {
    video_tx: SyncSender<VideoPacket>,
    audio_player: Option<Arc<WasapiAudioPlayer>>,
    audio_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    active_audio_session: AtomicU64,
}

impl MediaHooks for AppMediaHooks {
    fn on_video_stream(
        &self,
        session_id: u64,
        listener: TcpListener,
        keys: StreamKeys,
        active_session_rx: watch::Receiver<u64>,
    ) {
        let tx = self.video_tx.clone();
        tokio::spawn(async move {
            run_video_receiver(session_id, listener, keys, tx, active_session_rx).await;
        });
    }

    fn on_audio_stream(
        &self,
        session_id: u64,
        socket: UdpSocket,
        ct: u64,
        spf: u64,
        keys: StreamKeys,
    ) {
        let Some(player) = self.audio_player.clone() else {
            return;
        };
        self.active_audio_session.store(session_id, Ordering::Relaxed);
        player.clear();
        if let Ok(mut guard) = self.audio_task.lock() {
            if let Some(old) = guard.take() {
                old.abort();
            }
            let handle = tokio::spawn(async move {
                run_audio_receiver(socket, ct, spf, keys, player).await;
            });
            *guard = Some(handle);
        }
    }

    fn on_audio_teardown(&self, session_id: u64) {
        if self.active_audio_session.load(Ordering::Relaxed) == session_id {
            if let Ok(mut guard) = self.audio_task.lock() {
                if let Some(old) = guard.take() {
                    old.abort();
                }
            }
            if let Some(player) = &self.audio_player {
                player.clear();
            }
            info!(session_id, "AirPlay audio stream torn down (video kept active)");
        }
    }

    fn on_video_teardown(&self, session_id: u64) {
        let _ = self.video_tx.send(VideoPacket::Disconnected { session_id });
        info!(session_id, "AirPlay video stream torn down (RTSP session kept alive)");
    }

    fn on_teardown(&self, session_id: u64) {
        self.on_audio_teardown(session_id);
        let _ = self.video_tx.send(VideoPacket::Disconnected { session_id });
        info!(session_id, "AirPlay session torn down");
    }
}

fn spawn_nvdec_decoder_thread(
    d3d_device: ID3D11Device,
    video_rx: Receiver<VideoPacket>,
    shared_out: Arc<Mutex<SharedVideoOutput>>,
    wakeup_proxy: EventLoopProxy<()>,
) {
    std::thread::Builder::new()
        .name("nvdec-decoder".into())
        .spawn(move || {
            unsafe {
                // Pin NVDEC hardware decode thread to P-core priority on hybrid Intel CPUs
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            }
            let mut decoder: Option<HardwareVideoDecoder> = None;
            let mut current_session_id: u64 = 0;
            let mut last_codec = crate::video::receiver::VideoCodec::H264;
            let mut last_dims: (u32, u32) = (0, 0);
            let mut last_sps_pps: Option<Vec<u8>> = None;
            // Strict IDR keyframe gate: after any session start, rotation, or sleep/wake config,
            // wait for an IDR keyframe before feeding P-frames (with a bounded fallback so non-IDR
            // intra-refresh streams never freeze permanently).
            let mut awaiting_idr = true;
            let mut skipped_non_idr: u32 = 0;
            let mut empty_output_streak: u32 = 0;

            while let Ok(first_pkt) = video_rx.recv() {
                let mut newest_frame: Option<DecodedGpuFrame> = None;
                let mut decoded_inc: u64 = 0;
                let mut wake_needed = false;

                let mut cur_pkt = Some(first_pkt);
                while let Some(pkt) = cur_pkt {
                    match pkt {
                        VideoPacket::Config {
                            session_id,
                            codec,
                            annex_b,
                            width,
                            height,
                        } => {
                            if session_id >= current_session_id {
                                let is_new_session = session_id > current_session_id;
                                current_session_id = session_id;
                                last_codec = codec;
                                last_dims = (width, height);
                                if !annex_b.is_empty() {
                                    last_sps_pps = Some(annex_b);
                                }
                                if let Ok(mut out) = shared_out.lock() {
                                    out.connected = true;
                                    if is_new_session {
                                        out.latest_frame = None;
                                    }
                                }

                                let needs_recreate = match &decoder {
                                    None => true,
                                    Some(dec) => is_new_session || dec.dimensions() != (width, height),
                                };

                                if needs_recreate {
                                    awaiting_idr = true;
                                    skipped_non_idr = 0;
                                    empty_output_streak = 0;
                                    decoder = None;
                                    match HardwareVideoDecoder::new(&d3d_device, codec, width, height) {
                                        Ok(dec) => decoder = Some(dec),
                                        Err(err) => {
                                            warn!(%err, "Failed to initialize NVDEC HardwareVideoDecoder")
                                        }
                                    }
                                } else {
                                    // Same session & same dimensions (e.g. phone screen sleep -> wake 0x16):
                                    // Do NOT flush or recreate the MFT and do NOT wait for IDR!
                                    // iOS resumes after wake-up with non-IDR P-frames referencing the existing DPB;
                                    // flushing/recreating wipes the DPB and makes CMSH264DecoderMFT drop all frames.
                                    empty_output_streak = 0;
                                    info!(
                                        session_id,
                                        width,
                                        height,
                                        "Keeping primed hardware video decoder across same-size config/wake"
                                    );
                                }
                                wake_needed = true;
                            }
                        }
                        VideoPacket::Frame {
                            session_id,
                            annex_b,
                            pts_100ns,
                            width,
                            height,
                            is_idr,
                        } => {
                            if session_id >= current_session_id {
                                if session_id > current_session_id {
                                    current_session_id = session_id;
                                    awaiting_idr = true;
                                    skipped_non_idr = 0;
                                }
                                let mut forced_resume = false;
                                let can_decode = if awaiting_idr {
                                    if is_idr {
                                        awaiting_idr = false;
                                        skipped_non_idr = 0;
                                        true
                                    } else {
                                        skipped_non_idr += 1;
                                        if skipped_non_idr >= 10 {
                                            warn!(
                                                session_id,
                                                skipped_non_idr,
                                                "No IDR received after config/wake; resuming decode on non-IDR frame"
                                            );
                                            awaiting_idr = false;
                                            skipped_non_idr = 0;
                                            forced_resume = true;
                                            true
                                        } else {
                                            false
                                        }
                                    }
                                } else {
                                    true
                                };

                                if can_decode {
                                    if decoder.is_none() && width > 0 && height > 0 {
                                        if let Ok(dec) =
                                            HardwareVideoDecoder::new(&d3d_device, last_codec, width, height)
                                        {
                                            decoder = Some(dec);
                                        }
                                    }
                                    if let Some(dec) = decoder.as_mut() {
                                        dec.set_visible_size(width, height);
                                        let feed_buf: Vec<u8>;
                                        let input_slice: &[u8] = if forced_resume {
                                            if let Some(sps) = &last_sps_pps {
                                                feed_buf = [sps.as_slice(), annex_b.as_slice()].concat();
                                                &feed_buf
                                            } else {
                                                &annex_b
                                            }
                                        } else {
                                            &annex_b
                                        };
                                        match dec.decode(input_slice, pts_100ns) {
                                            Ok(mut frames) => {
                                                if let Some(newest) = frames.pop() {
                                                    empty_output_streak = 0;
                                                    decoded_inc += (frames.len() + 1) as u64;
                                                    newest_frame = Some(newest);
                                                    wake_needed = true;
                                                } else {
                                                    empty_output_streak += 1;
                                                    if empty_output_streak >= 60 {
                                                        warn!(
                                                            session_id,
                                                            empty_output_streak,
                                                            "Hardware video decoder stalled with 0 output frames; recreating MFT"
                                                        );
                                                        empty_output_streak = 0;
                                                        let (rw, rh) = if width > 0 && height > 0 {
                                                            (width, height)
                                                        } else {
                                                            last_dims
                                                        };
                                                        decoder = HardwareVideoDecoder::new(
                                                            &d3d_device,
                                                            last_codec,
                                                            rw,
                                                            rh,
                                                        )
                                                        .ok();
                                                        awaiting_idr = true;
                                                        skipped_non_idr = 0;
                                                    }
                                                }
                                            }
                                            Err(err) => {
                                                warn!(%err, "Hardware video decode error; recreating MFT");
                                                empty_output_streak = 0;
                                                let (rw, rh) = if width > 0 && height > 0 {
                                                    (width, height)
                                                } else {
                                                    last_dims
                                                };
                                                decoder = HardwareVideoDecoder::new(
                                                    &d3d_device,
                                                    last_codec,
                                                    rw,
                                                    rh,
                                                )
                                                .ok();
                                                awaiting_idr = true;
                                                skipped_non_idr = 0;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        VideoPacket::Disconnected { session_id } => {
                            if session_id == current_session_id {
                                decoder = None;
                                awaiting_idr = true;
                                skipped_non_idr = 0;
                                empty_output_streak = 0;
                                newest_frame = None;
                                if let Ok(mut out) = shared_out.lock() {
                                    out.connected = false;
                                    out.latest_frame = None;
                                }
                                wake_needed = true;
                            }
                        }
                    }
                    // Conflate Wi-Fi frame bursts: decode all already-arrived packets before waking UI once!
                    cur_pkt = video_rx.try_recv().ok();
                }

                if let Some(newest) = newest_frame {
                    if let Ok(mut out) = shared_out.lock() {
                        out.connected = true;
                        out.latest_frame = Some(newest);
                        out.decoded_count += decoded_inc;
                    }
                }
                if wake_needed {
                    let _ = wakeup_proxy.send_event(());
                }
            }
        })
        .expect("Failed to spawn nvdec-decoder thread");
}

struct AirPlayApp {
    cfg: AppConfig,
    shared_cfg: Arc<RwLock<AppConfig>>,
    ed25519_pk: [u8; 32],
    discovery: Arc<Mutex<Option<AirPlayDiscovery>>>,
    audio_controls: AudioControls,
    ble_hid: BleHidController,
    rtsp_control: RtspControl,
    video_rx: Option<Receiver<VideoPacket>>,
    video_out: Arc<Mutex<SharedVideoOutput>>,
    wakeup_proxy: EventLoopProxy<()>,

    window: Option<Arc<Window>>,
    renderer: Option<D3D11Renderer>,
    egui_ctx: egui::Context,
    egui_painter: Option<EguiD3D11Painter>,
    cached_capture_hud:
        Option<((u32, u32, bool, bool, bool, bool, bool, u32, String), Vec<egui::ClippedPrimitive>)>,
    egui_events: Vec<egui::Event>,
    pointer_pos: egui::Pos2,
    modifiers: ModifiersState,
    settings_ui: SettingsUi,
    stats: StreamStats,
    last_shell_logical: (u32, u32),
    should_exit: bool,
    needs_redraw: bool,
    cursor_captured: bool,
    captured_at: Option<Instant>,
    fullscreen_zoom: f32,
    fullscreen_pan: [f32; 2],
    panning_zoom: bool,
    last_pan_pos: Option<(f32, f32)>,
    last_dbl_click: Option<(Instant, (f32, f32))>,
    pressed_hid_keys: Vec<u8>,
    startup_error: Arc<Mutex<Option<String>>>,
    toast_until: Option<Instant>,
    last_decoded_count: u64,
    fps_timer: Instant,
    start_time: Instant,
}

impl AirPlayApp {
    fn current_shell_layout(&self) -> DeviceShellLayout {
        let mut effective_scale = self.cfg.window_scale;
        if let Some(w) = &self.window {
            if let Some(mon) = w.current_monitor() {
                let ppp = w.scale_factor() as f32;
                let max_h = (mon.size().height as f32 / ppp) * 0.86;
                let probe = DeviceShellLayout::compute(
                    self.stats.video_width,
                    self.stats.video_height,
                    effective_scale,
                    self.cfg.show_sidebar,
                    self.settings_ui.open,
                );
                if probe.window_logical_size.1 > max_h && probe.window_logical_size.1 > 1.0 {
                    effective_scale *= max_h / probe.window_logical_size.1;
                }
            }
        }
        DeviceShellLayout::compute(
            self.stats.video_width,
            self.stats.video_height,
            effective_scale,
            self.cfg.show_sidebar,
            self.settings_ui.open,
        )
    }

    fn sync_window_to_shell(&mut self, shell: &DeviceShellLayout) {
        let Some(window) = &self.window else {
            return;
        };
        if window.fullscreen().is_some() {
            return;
        }
        let target = (
            shell.window_logical_size.0 as u32,
            shell.window_logical_size.1 as u32,
        );
        if target != self.last_shell_logical && target.0 > 0 && target.1 > 0 {
            self.last_shell_logical = target;
            let _ = window.request_inner_size(LogicalSize::new(target.0 as f64, target.1 as f64));
        }
    }

    fn show_info_toast(&mut self, title: impl Into<String>, subtitle: Option<&str>) {
        self.stats.control_toast = Some(HudToast::info(
            title,
            subtitle.map(ToString::to_string),
            None,
        ));
        self.toast_until = Some(Instant::now() + Duration::from_millis(3200));
        self.needs_redraw = true;
    }

    fn disconnect_for_new_device(&mut self) {
        if self.cursor_captured {
            self.set_cursor_captured(false);
        }
        let had_airplay = self.stats.connected;
        let had_ble = self.ble_hid.connected_count() > 0;
        if had_airplay {
            self.rtsp_control.disconnect_active_session();
        }
        if had_ble {
            self.ble_hid.disconnect_active_devices(Some(60));
        } else {
            self.ble_hid.start_pairing_window(60);
        }
        self.show_info_toast(
            "Sẵn sàng cho thiết bị mới",
            Some("Đã ngắt thiết bị cũ · Mở ghép đôi Bluetooth HID 60s"),
        );
    }

    fn show_warning_toast(&mut self, title: impl Into<String>, subtitle: Option<&str>) {
        self.stats.control_toast = Some(HudToast::warning(
            title,
            subtitle.map(ToString::to_string),
        ));
        self.toast_until = Some(Instant::now() + Duration::from_millis(3800));
        self.needs_redraw = true;
    }

    fn reset_fullscreen_zoom(&mut self, show_feedback: bool) {
        self.fullscreen_zoom = 1.0;
        self.fullscreen_pan = [0.0, 0.0];
        self.panning_zoom = false;
        self.last_pan_pos = None;
        if show_feedback {
            self.stats.control_toast = Some(HudToast::info(
                "100%",
                Some("Tỷ lệ gốc".to_string()),
                Some(0.0),
            ));
            self.toast_until = Some(Instant::now() + Duration::from_millis(1200));
        }
        self.needs_redraw = true;
    }

    fn apply_fullscreen_zoom(&mut self, factor: f32) {
        let new_zoom = (self.fullscreen_zoom * factor).clamp(1.0, 4.0);
        if (new_zoom - self.fullscreen_zoom).abs() < 0.001 {
            return;
        }
        self.fullscreen_zoom = new_zoom;
        let (max_pan_x, max_pan_y) = self
            .renderer
            .as_ref()
            .map(|r| {
                let (_, vis, _) = r.fullscreen_zoom_metrics(new_zoom);
                (0.5 * (1.0 - vis[0]), 0.5 * (1.0 - vis[1]))
            })
            .unwrap_or_else(|| {
                let m = 0.5 * (1.0 - 1.0 / new_zoom);
                (m, m)
            });
        self.fullscreen_pan[0] = self.fullscreen_pan[0].clamp(-max_pan_x, max_pan_x);
        self.fullscreen_pan[1] = self.fullscreen_pan[1].clamp(-max_pan_y, max_pan_y);
        if new_zoom <= 1.01 {
            self.fullscreen_zoom = 1.0;
            self.fullscreen_pan = [0.0, 0.0];
            self.panning_zoom = false;
            self.last_pan_pos = None;
            self.stats.control_toast = Some(HudToast::info(
                "100%",
                Some("Tỷ lệ gốc".to_string()),
                Some(0.0),
            ));
        } else {
            let pct = (new_zoom * 100.0).round() as u32;
            let progress = ((new_zoom - 1.0) / 3.0).clamp(0.0, 1.0);
            self.stats.control_toast = Some(HudToast::info(
                format!("{pct}%"),
                Some("Kéo để di chuyển · Ctrl+0 đặt lại".to_string()),
                Some(progress),
            ));
        }
        self.toast_until = Some(Instant::now() + Duration::from_millis(1500));
        self.needs_redraw = true;
    }

    fn opaque_screen_center_physical(&self) -> Option<(i32, i32)> {
        let window = self.window.as_ref()?;
        if window.fullscreen().is_some() {
            let sz = window.inner_size();
            Some(((sz.width / 2) as i32, (sz.height / 2) as i32))
        } else {
            let shell = self.current_shell_layout();
            let ppp = window.scale_factor() as f32;
            let (lcx, lcy) = shell.screen_center_logical();
            Some(((lcx * ppp).round() as i32, (lcy * ppp).round() as i32))
        }
    }

    /// Pins the invisible OS cursor strictly to the opaque center of the mirrored screen (`alpha = 1.0`)
    /// so DirectComposition clicks NEVER pass through transparent margins/gaps to windows behind us!
    fn pin_cursor_to_opaque_screen_center(&self) {
        let (Some(window), Some((cx, cy))) = (&self.window, self.opaque_screen_center_physical())
        else {
            return;
        };

        let _ = window.set_cursor_position(PhysicalPosition::new(cx, cy));
        if let Ok(win_pos) = window.inner_position() {
            let sx = win_pos.x + cx;
            let sy = win_pos.y + cy;
            let clip = RECT {
                left: sx - 12,
                top: sy - 12,
                right: sx + 12,
                bottom: sy + 12,
            };
            unsafe {
                let _ = ClipCursor(Some(&clip));
            }
        }
    }

    fn release_os_cursor_clip() {
        unsafe {
            let _ = ClipCursor(None);
        }
    }

    fn set_cursor_captured(&mut self, captured: bool) {
        if self.cursor_captured == captured {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };

        if captured {
            if !self.cfg.ble_hid_enabled {
                self.show_warning_toast(
                    "Điều khiển Bluetooth đang tắt",
                    Some("Bật lại trong bảng Cài đặt để sử dụng Ctrl+G"),
                );
                if !self.settings_ui.open {
                    self.settings_ui.open = true;
                    let shell = self.current_shell_layout();
                    self.sync_window_to_shell(&shell);
                }
                return;
            }
            if self.ble_hid.connected_count() == 0 {
                if !self.ble_hid.is_advertising() {
                    let diag = self.ble_hid.diagnostic_note();
                    self.show_warning_toast(
                        "Bluetooth HID chưa khả dụng trên máy này",
                        Some(if diag.is_empty() {
                            "Kiểm tra Bluetooth Windows hoặc gắn USB Bluetooth 5.0+"
                        } else {
                            diag.as_str()
                        }),
                    );
                    if !self.settings_ui.open {
                        self.settings_ui.open = true;
                        let shell = self.current_shell_layout();
                        self.sync_window_to_shell(&shell);
                    }
                    return;
                }
                self.ble_hid.start_pairing_window(60);
                self.show_warning_toast(
                    "Đang mở ghép đôi Bluetooth HID (60s)",
                    Some("Mở Cài đặt → Bluetooth trên iPhone/iPad → chọn tên PC để ghép đôi điều khiển"),
                );
                if !self.settings_ui.open {
                    self.settings_ui.open = true;
                    let shell = self.current_shell_layout();
                    self.sync_window_to_shell(&shell);
                }
                return;
            }
            window.focus_window();
            self.settings_ui.open = false;
            let shell = self.current_shell_layout();
            self.sync_window_to_shell(&shell);

            let _ = window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined));
            self.pin_cursor_to_opaque_screen_center();
            window.set_cursor_visible(false);
            self.cursor_captured = true;
            self.captured_at = Some(Instant::now());
            // Clear any residual Ctrl/G state from the Ctrl+G hotkey so no modifier sticks on iOS/iPadOS
            self.pressed_hid_keys.clear();
            self.ble_hid.send_keyboard_report(0, [0; 6]);
            self.stats.control_toast = None;
            self.toast_until = None;
            if self.ble_hid.mouse_connected_count() > 0 {
                self.ble_hid.reveal_pointer_on_capture();
            }
            self.needs_redraw = true;
            info!("Entered BLE HID Remote Control cursor capture mode (Ctrl+G)");
        } else {
            Self::release_os_cursor_clip();
            let _ = window.set_cursor_grab(CursorGrabMode::None);
            window.set_cursor_visible(true);
            self.cursor_captured = false;
            self.captured_at = None;
            self.pressed_hid_keys.clear();
            self.ble_hid.release_all();
            self.needs_redraw = true;
            info!("Exited BLE HID Remote Control cursor capture mode");
        }
    }

    fn sync_latest_gpu_frame(&mut self) {
        self.stats.ble_advertising = self.ble_hid.is_advertising();
        self.stats.ble_clients = self.ble_hid.connected_count();
        self.stats.ble_mouse_clients = self.ble_hid.mouse_connected_count();
        self.stats.ble_keyboard_clients = self.ble_hid.keyboard_connected_count();
        self.stats.ble_pairing_secs = self.ble_hid.pairing_remaining_secs();
        self.stats.ble_has_muted = self.ble_hid.has_muted_devices();
        self.stats.ble_device_names = self.ble_hid.connected_device_names();
        self.stats.ble_diagnostic = self.ble_hid.diagnostic_note();
        self.stats.audio_device_ready = self.audio_controls.is_device_ready();
        self.stats.cursor_captured = self.cursor_captured;
        self.stats.is_fullscreen = self
            .window
            .as_ref()
            .and_then(|w| w.fullscreen())
            .is_some();

        if let Ok(mut err_guard) = self.startup_error.lock() {
            if let Some(msg) = err_guard.take() {
                self.stats.control_toast = Some(HudToast::error("Lỗi khởi động", Some(msg)));
                self.toast_until = None; // Keep visible until closed!
            }
        }
        if let Some(deadline) = self.toast_until {
            let now = Instant::now();
            if now >= deadline {
                self.stats.control_toast = None;
                self.toast_until = None;
            } else {
                let rem = deadline.saturating_duration_since(now).as_secs_f32();
                if let Some(toast) = self.stats.control_toast.as_mut() {
                    toast.alpha = if rem < 0.28 {
                        let t = (rem / 0.28).clamp(0.0, 1.0);
                        t * t * (3.0 - 2.0 * t)
                    } else {
                        1.0
                    };
                }
            }
        }

        if self.cursor_captured && self.stats.ble_clients == 0 {
            self.set_cursor_captured(false);
            self.stats.cursor_captured = false;
        }

        let (connected, new_frame, total_decoded) = if let Ok(mut out) = self.video_out.lock() {
            (out.connected, out.latest_frame.take(), out.decoded_count)
        } else {
            return;
        };

        if !connected {
            if self.stats.connected {
                if self.cursor_captured {
                    self.set_cursor_captured(false);
                }
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.clear_video();
                }
                self.stats.connected = false;
                self.stats.video_width = 0;
                self.stats.video_height = 0;
                self.stats.fps = 0.0;
                self.last_decoded_count = total_decoded;
            }
            return;
        }

        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };

        self.stats.connected = true;
        if let Some(frame) = new_frame {
            if let Err(err) = renderer.upload_gpu_frame(&frame) {
                warn!(%err, "Failed to upload decoded GPU frame");
            } else {
                let (vw, vh) = renderer.video_size();
                self.stats.video_width = vw;
                self.stats.video_height = vh;
            }
        }

        let elapsed = self.fps_timer.elapsed().as_secs_f32();
        if elapsed >= 0.5 {
            let delta_frames = total_decoded.saturating_sub(self.last_decoded_count);
            self.stats.fps = (delta_frames as f32) / elapsed;
            self.last_decoded_count = total_decoded;
            self.fps_timer = Instant::now();
        }
    }

    fn render(&mut self) {
        self.sync_latest_gpu_frame();
        let shell = self.current_shell_layout();
        self.sync_window_to_shell(&shell);

        let (Some(window), Some(renderer)) = (self.window.as_ref(), self.renderer.as_mut()) else {
            return;
        };

        let ppp = window.scale_factor() as f32;
        let physical = window.inner_size();
        let _ = renderer.resize(physical.width, physical.height);
        let (win_w, win_h) = renderer.window_size();
        let is_fullscreen = self.stats.is_fullscreen;
        self.stats.fullscreen_video_overlaps_sidebar =
            if is_fullscreen && self.stats.connected && self.stats.video_width > 0 {
                let (vp, _, _) = renderer.fullscreen_zoom_metrics(self.fullscreen_zoom);
                let video_right_pt = (vp.TopLeftX + vp.Width) / ppp;
                let video_top_pt = vp.TopLeftY / ppp;
                let sidebar_left_pt = (win_w as f32 / ppp) - 68.0;
                video_right_pt >= sidebar_left_pt && video_top_pt <= 510.0
            } else {
                false
            };
        let needs_ui = self.settings_ui.needs_render(&self.cfg, &self.stats);

        let mut ui_actions = None;
        let mut paint_data: Option<(egui::TexturesDelta, Vec<egui::ClippedPrimitive>)> = None;

        // Fast-path during active Ctrl+G remote control: reuse cached static capture HUD mesh
        // so 60fps video frames skip full egui layout/font-shaping/tessellation on the RawInput thread!
        let can_use_hud_cache = self.cursor_captured
            && !self.settings_ui.open
            && self.stats.control_toast.is_none()
            && self.egui_events.is_empty();

        if needs_ui {
            let cache_key = (
                win_w,
                win_h,
                is_fullscreen,
                self.stats.fullscreen_video_overlaps_sidebar,
                self.settings_ui.is_fullscreen_sidebar_expanded(),
                self.cfg.show_sidebar,
                self.cfg.audio_enabled,
                self.stats.fps.round() as u32,
                self.stats.ble_device_names.clone(),
            );
            let cached_hit = if can_use_hud_cache {
                self.cached_capture_hud
                    .as_ref()
                    .filter(|(k, _)| *k == cache_key)
                    .map(|(_, prims)| prims.clone())
            } else {
                None
            };

            if let Some(prims) = cached_hit {
                paint_data = Some((egui::TexturesDelta::default(), prims));
            } else {
                let raw_input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(win_w as f32 / ppp, win_h as f32 / ppp),
                    )),
                    time: Some(self.start_time.elapsed().as_secs_f64()),
                    events: std::mem::take(&mut self.egui_events),
                    ..Default::default()
                };

                let full_output = self.egui_ctx.run(raw_input, |ctx| {
                    ui_actions =
                        Some(self.settings_ui.build(ctx, &mut self.cfg, &self.stats, &shell));
                });
                if full_output
                    .viewport_output
                    .get(&egui::ViewportId::ROOT)
                    .is_some_and(|v| v.repaint_delay.is_zero())
                {
                    self.needs_redraw = true;
                }
                let primitives = self.egui_ctx.tessellate(full_output.shapes, ppp);
                if can_use_hud_cache && full_output.textures_delta.is_empty() {
                    self.cached_capture_hud = Some((cache_key, primitives.clone()));
                }
                paint_data = Some((full_output.textures_delta, primitives));
            }
        } else {
            self.egui_events.clear();
        }

        let sharpness = self.cfg.sharpness;
        let full_range = self.cfg.full_color_range;
        let fs_zoom = self.fullscreen_zoom;
        let fs_pan = self.fullscreen_pan;
        let painter = &mut self.egui_painter;
        let _ = renderer.render_frame(
            &shell,
            ppp,
            is_fullscreen,
            sharpness,
            full_range,
            fs_zoom,
            fs_pan,
            |device, context, rtv, w, h| {
                if let (Some(p), Some((tex_delta, primitives))) = (painter.as_mut(), paint_data) {
                    p.update_textures(device, context, &tex_delta);
                    p.paint(device, context, rtv, w, h, ppp, &primitives);
                }
            },
        );

        if let Some(actions) = ui_actions {
            self.apply_ui_actions(actions);
        }
    }

    fn apply_ui_actions(&mut self, actions: crate::ui::settings::UiActions) {
        if actions.close_app {
            self.set_cursor_captured(false);
            self.should_exit = true;
            return;
        }
        if actions.minimize_window {
            if let Some(w) = &self.window {
                w.set_minimized(true);
            }
        }
        if actions.start_window_drag {
            if let Some(w) = &self.window {
                let _ = w.drag_window();
            }
        }
        if actions.request_cursor_capture {
            let next = !self.cursor_captured;
            self.set_cursor_captured(next);
        }
        if actions.trigger_ios_home {
            if self.ble_hid.connected_count() == 0 {
                self.show_warning_toast(
                    "Chưa kết nối Bluetooth HID",
                    Some("Ghép đôi iPhone/iPad trong Cài đặt Bluetooth Windows"),
                );
            } else {
                self.ble_hid.tap_consumer(CONSUMER_HOME);
            }
        }
        if actions.trigger_ios_spotlight {
            if self.ble_hid.connected_count() == 0 {
                self.show_warning_toast(
                    "Chưa kết nối Bluetooth HID",
                    Some("Ghép đôi iPhone/iPad trong Cài đặt Bluetooth Windows"),
                );
            } else {
                self.ble_hid.tap_consumer(CONSUMER_SPOTLIGHT);
            }
        }
        if actions.trigger_ios_app_switcher {
            if self.ble_hid.connected_count() == 0 {
                self.show_warning_toast(
                    "Chưa kết nối Bluetooth HID",
                    Some("Ghép đôi iPhone/iPad trong Cài đặt Bluetooth Windows"),
                );
            } else {
                self.ble_hid.tap_shortcut(MOD_LGUI, 0x2B);
            }
        }
        if actions.trigger_ios_keyboard {
            if self.ble_hid.connected_count() == 0 {
                self.show_warning_toast(
                    "Chưa kết nối Bluetooth HID",
                    Some("Ghép đôi iPhone/iPad trong Cài đặt Bluetooth Windows"),
                );
            } else {
                self.ble_hid.tap_consumer(CONSUMER_KEYBOARD_TOGGLE);
            }
        }
        if actions.open_windows_bluetooth {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", "ms-settings:bluetooth"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
        if actions.ble_hid_changed {
            self.ble_hid.set_enabled(self.cfg.ble_hid_enabled);
            if !self.cfg.ble_hid_enabled && self.cursor_captured {
                self.set_cursor_captured(false);
            }
        }
        if actions.start_ble_pairing {
            self.ble_hid.start_pairing_window(60);
            self.show_warning_toast(
                "Đang mở ghép đôi Bluetooth HID (60s)",
                Some("Mở Cài đặt → Bluetooth trên iPhone/iPad → chọn tên PC để ghép đôi"),
            );
        }
        if actions.disconnect_airplay {
            if self.cursor_captured {
                self.set_cursor_captured(false);
            }
            self.rtsp_control.disconnect_active_session();
            self.show_info_toast(
                "Đã ngắt kết nối AirPlay",
                Some("Sẵn sàng nhận phản chiếu từ iPhone/iPad khác"),
            );
        }
        if actions.disconnect_ble {
            if self.cursor_captured {
                self.set_cursor_captured(false);
            }
            self.ble_hid.disconnect_active_devices(None);
            self.show_info_toast(
                "Đã ngắt Bluetooth HID",
                Some("Có thể ghép đôi máy mới hoặc bấm Kết nối lại máy cũ trong Cài đặt"),
            );
        }
        if actions.reconnect_ble {
            self.ble_hid.reconnect_muted_devices();
            self.show_info_toast(
                "Đang kết nối lại Bluetooth HID",
                Some("Cho phép thiết bị đã ngắt trước đó kết nối lại"),
            );
        }
        if actions.switch_new_device {
            self.disconnect_for_new_device();
        }
        if actions.audio_changed {
            self.audio_controls.set_enabled(self.cfg.audio_enabled);
            self.audio_controls.set_volume(self.cfg.audio_volume);
        }
        if actions.always_on_top_changed {
            if let Some(w) = &self.window {
                w.set_window_level(if self.cfg.always_on_top {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                });
            }
        }
        if actions.toggle_fullscreen {
            self.toggle_fullscreen();
        }
        if actions.fullscreen_zoom_in {
            self.apply_fullscreen_zoom(1.15);
        }
        if actions.fullscreen_zoom_out {
            self.apply_fullscreen_zoom(1.0 / 1.15);
        }
        if actions.layout_changed {
            let shell = self.current_shell_layout();
            self.sync_window_to_shell(&shell);
            self.needs_redraw = true;
        }
        if actions.config_changed {
            let _ = self.cfg.save(&AppConfig::default_path());
            if let Ok(mut shared) = self.shared_cfg.try_write() {
                *shared = self.cfg.clone();
            }
            self.needs_redraw = true;
        }
        if actions.discovery_changed {
            if let Some(w) = &self.window {
                w.set_title(&format!("AirPlay — {}", self.cfg.device_name));
            }
            if let Ok(mut guard) = self.discovery.lock() {
                if let Some(disc) = guard.as_mut() {
                    if let Err(err) = disc.update(&self.cfg, &self.ed25519_pk) {
                        warn!(%err, "Failed to update mDNS service");
                    }
                }
            }
        }
    }

    fn check_double_click(&mut self, px: f32, py: f32) -> bool {
        let now = Instant::now();
        if let Some((prev_t, (prev_x, prev_y))) = self.last_dbl_click {
            if now.duration_since(prev_t) <= Duration::from_millis(420)
                && (px - prev_x).hypot(py - prev_y) <= 10.0
            {
                self.last_dbl_click = None;
                return true;
            }
        }
        self.last_dbl_click = Some((now, (px, py)));
        false
    }

    fn toggle_fullscreen(&mut self) {
        if let Some(w) = &self.window {
            if w.fullscreen().is_some() {
                w.set_fullscreen(None);
                self.last_shell_logical = (0, 0);
                self.reset_fullscreen_zoom(false);
            } else {
                w.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }
        if self.cursor_captured {
            self.pin_cursor_to_opaque_screen_center();
        }
        self.needs_redraw = true;
    }

    fn forward_hid_keyboard_event(&mut self, physical_key: PhysicalKey, pressed: bool) {
        let PhysicalKey::Code(code) = physical_key else {
            return;
        };

        if matches!(
            code,
            KeyCode::ControlLeft
                | KeyCode::ControlRight
                | KeyCode::ShiftLeft
                | KeyCode::ShiftRight
                | KeyCode::AltLeft
                | KeyCode::AltRight
                | KeyCode::SuperLeft
                | KeyCode::SuperRight
        ) {
            self.emit_current_hid_keyboard_state();
            return;
        }

        let Some(usage) = keycode_to_hid_usage(code) else {
            return;
        };

        if pressed {
            if !self.pressed_hid_keys.contains(&usage) && self.pressed_hid_keys.len() < 6 {
                self.pressed_hid_keys.push(usage);
            }
        } else {
            self.pressed_hid_keys.retain(|&k| k != usage);
        }

        self.emit_current_hid_keyboard_state();
    }

    fn emit_current_hid_keyboard_state(&self) {
        let hid_mods = modifiers_to_hid(self.modifiers, self.cfg.map_ctrl_to_cmd);
        let mut keys = [0u8; 6];
        for (i, &k) in self.pressed_hid_keys.iter().take(6).enumerate() {
            keys[i] = k;
        }
        self.ble_hid.send_keyboard_report(hid_mods, keys);
    }
}

impl Drop for AirPlayApp {
    fn drop(&mut self) {
        Self::release_os_cursor_clip();
        self.ble_hid.release_all();
    }
}

impl ApplicationHandler for AirPlayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let initial_shell = DeviceShellLayout::compute(
            0,
            0,
            self.cfg.window_scale,
            self.cfg.show_sidebar,
            false,
        );
        let (init_w, init_h) = initial_shell.window_logical_size;
        self.last_shell_logical = (init_w as u32, init_h as u32);

        let attrs = Window::default_attributes()
            .with_title(format!("AirPlay — {}", self.cfg.device_name))
            .with_window_icon(build_window_icon())
            .with_decorations(false)
            .with_transparent(true)
            .with_no_redirection_bitmap(true)
            .with_resizable(false)
            .with_inner_size(LogicalSize::new(init_w as f64, init_h as f64))
            .with_visible(true);

        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .expect("Failed to create Win32 window"),
        );
        window.set_visible(true);
        window.focus_window();

        if self.cfg.always_on_top {
            window.set_window_level(WindowLevel::AlwaysOnTop);
        }

        let hwnd = match window.window_handle().unwrap().as_raw() {
            RawWindowHandle::Win32(h) => HWND(h.hwnd.get() as *mut _),
            _ => panic!("Expected Win32 window handle"),
        };

        let size = window.inner_size();
        let renderer =
            D3D11Renderer::new(hwnd, size.width, size.height).expect("D3D11 init failed");
        let painter = EguiD3D11Painter::new(renderer.device()).expect("egui D3D11 init failed");
        SettingsUi::apply_theme_and_fonts(&self.egui_ctx);

        if let Some(rx) = self.video_rx.take() {
            spawn_nvdec_decoder_thread(
                renderer.device().clone(),
                rx,
                self.video_out.clone(),
                self.wakeup_proxy.clone(),
            );
        }

        self.window = Some(window);
        self.renderer = Some(renderer);
        self.egui_painter = Some(painter);
        self.needs_redraw = true;
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        // Fresh NVDEC GPU frame arrived: immediately trigger Present(0) without waiting for timers!
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if !self.cursor_captured {
            return;
        }
        if let Some(w) = &self.window {
            if !w.has_focus() {
                return;
            }
        }
        // Ignore synthetic cursor-warp motion immediately after entering Ctrl+G
        if let Some(t) = self.captured_at {
            if t.elapsed() < Duration::from_millis(45) {
                return;
            }
        }
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            // Reject non-finite or huge absolute-coordinate spikes from virtual HID drivers
            if !dx.is_finite() || !dy.is_finite() || dx.abs() > 400.0 || dy.abs() > 400.0 {
                return;
            }
            let sens = self.cfg.mouse_sensitivity;
            self.ble_hid
                .add_mouse_delta((dx as f32) * sens, (dy as f32) * sens);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let ppp = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0);

        match event {
            WindowEvent::CloseRequested => {
                self.set_cursor_captured(false);
                event_loop.exit();
            }
            WindowEvent::Focused(false) => {
                if self.cursor_captured {
                    self.set_cursor_captured(false);
                }
            }
            WindowEvent::Resized(size) => {
                if let Some(r) = self.renderer.as_mut() {
                    let _ = r.resize(size.width, size.height);
                }
                if self.cursor_captured {
                    self.pin_cursor_to_opaque_screen_center();
                }
                self.needs_redraw = true;
            }
            WindowEvent::ModifiersChanged(m) => {
                self.modifiers = m.state();
                if self.cursor_captured {
                    self.emit_current_hid_keyboard_state();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.cursor_captured {
                    if let Some((cx, cy)) = self.opaque_screen_center_physical() {
                        if (position.x as i32 - cx).abs() > 16
                            || (position.y as i32 - cy).abs() > 16
                        {
                            self.pin_cursor_to_opaque_screen_center();
                        }
                    }
                } else {
                    let nx = position.x as f32 / ppp;
                    let ny = position.y as f32 / ppp;
                    if self.panning_zoom && self.stats.is_fullscreen && self.fullscreen_zoom > 1.01 {
                        if let (Some((lx, ly)), Some(r)) = (self.last_pan_pos, &self.renderer) {
                            let (_, vis, zoomed_sz) = r.fullscreen_zoom_metrics(self.fullscreen_zoom);
                            let dx = (nx - lx) * ppp / zoomed_sz[0];
                            let dy = (ny - ly) * ppp / zoomed_sz[1];
                            let max_pan_x = 0.5 * (1.0 - vis[0]);
                            let max_pan_y = 0.5 * (1.0 - vis[1]);
                            self.fullscreen_pan[0] =
                                (self.fullscreen_pan[0] - dx).clamp(-max_pan_x, max_pan_x);
                            self.fullscreen_pan[1] =
                                (self.fullscreen_pan[1] - dy).clamp(-max_pan_y, max_pan_y);
                        }
                        self.last_pan_pos = Some((nx, ny));
                    }
                    self.pointer_pos = egui::pos2(nx, ny);
                    self.egui_events
                        .push(egui::Event::PointerMoved(self.pointer_pos));
                    self.needs_redraw = true;
                }
            }
            WindowEvent::PinchGesture { delta, .. } => {
                if self.stats.is_fullscreen && !self.cursor_captured {
                    let factor = (1.0 + delta as f32).clamp(0.5, 2.0);
                    self.apply_fullscreen_zoom(factor);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.cursor_captured {
                    self.pin_cursor_to_opaque_screen_center();
                    let pressed = state == ElementState::Pressed;
                    match button {
                        MouseButton::Left => self.ble_hid.set_mouse_button(0x01, pressed),
                        MouseButton::Right => self.ble_hid.set_mouse_button(0x02, pressed),
                        MouseButton::Middle => {
                            if pressed {
                                self.ble_hid.tap_consumer(CONSUMER_HOME);
                            }
                        }
                        MouseButton::Back => self.ble_hid.set_mouse_button(0x08, pressed),
                        MouseButton::Forward => self.ble_hid.set_mouse_button(0x10, pressed),
                        _ => {}
                    }
                    return;
                }

                // Fullscreen mode: double-click empty space (outside screen) to restore window;
                // drag inside screen when zoomed (> 100%) to pan.
                if self.stats.is_fullscreen && button == MouseButton::Left {
                    if state == ElementState::Pressed && !self.egui_ctx.is_pointer_over_area() {
                        if self.settings_ui.is_fullscreen_sidebar_expanded() && !self.settings_ui.open
                        {
                            self.settings_ui.collapse_fullscreen_sidebar();
                            self.needs_redraw = true;
                        }
                        let px = self.pointer_pos.x;
                        let py = self.pointer_pos.y;
                        let inside_video = self.renderer.as_ref().is_some_and(|r| {
                            r.is_inside_fullscreen_video(px * ppp, py * ppp, self.fullscreen_zoom)
                        });
                        if !inside_video {
                            if self.check_double_click(px, py) {
                                self.toggle_fullscreen();
                                return;
                            }
                        } else {
                            self.last_dbl_click = None;
                            if self.fullscreen_zoom > 1.01 {
                                self.panning_zoom = true;
                                self.last_pan_pos = Some((px, py));
                                return;
                            }
                        }
                    } else if state == ElementState::Released && self.panning_zoom {
                        self.panning_zoom = false;
                        self.last_pan_pos = None;
                        return;
                    }
                }

                // Normal mode: double-click the iPhone/iPad bezel to enter Fullscreen;
                // single click + drag anywhere on chassis focuses & moves the window (never auto-captures).
                if state == ElementState::Pressed
                    && button == MouseButton::Left
                    && !self.stats.is_fullscreen
                    && !self.egui_ctx.is_pointer_over_area()
                {
                    let shell = self.current_shell_layout();
                    let px = self.pointer_pos.x;
                    let py = self.pointer_pos.y;
                    if shell.is_on_bezel(px, py) && self.check_double_click(px, py) {
                        self.toggle_fullscreen();
                        return;
                    }
                    if shell.is_inside_chassis(px, py) {
                        if !shell.is_on_bezel(px, py) {
                            self.last_dbl_click = None;
                        }
                        if let Some(w) = &self.window {
                            w.focus_window();
                            let _ = w.drag_window();
                            return;
                        }
                    }
                }

                let egui_btn = match button {
                    MouseButton::Left => Some(egui::PointerButton::Primary),
                    MouseButton::Right => Some(egui::PointerButton::Secondary),
                    MouseButton::Middle => Some(egui::PointerButton::Middle),
                    _ => None,
                };
                if let Some(btn) = egui_btn {
                    self.egui_events.push(egui::Event::PointerButton {
                        pos: self.pointer_pos,
                        button: btn,
                        pressed: state == ElementState::Pressed,
                        modifiers: egui::Modifiers::NONE,
                    });
                    self.needs_redraw = true;
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.cursor_captured {
                    let s = self.cfg.scroll_sensitivity;
                    let (raw_x, raw_y) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => (x * 3.0 * s, y * 3.0 * s),
                        MouseScrollDelta::PixelDelta(p) => {
                            ((p.x as f32) / 10.0 * s, (p.y as f32) / 10.0 * s)
                        }
                    };
                    let (pan_h, scroll_v) = if self.cfg.natural_scroll {
                        (raw_x, -raw_y)
                    } else {
                        (-raw_x, raw_y)
                    };
                    self.ble_hid.add_scroll(scroll_v, pan_h);
                    return;
                }

                // Fullscreen GPU Zoom via Ctrl + Mouse Scroll OR Windows 11 Precision Touchpad 2-finger pinch!
                if self.stats.is_fullscreen && self.modifiers.control_key() {
                    let factor = match delta {
                        MouseScrollDelta::LineDelta(_, y) => 1.12_f32.powf(y),
                        MouseScrollDelta::PixelDelta(p) => 1.004_f32.powf(p.y as f32),
                    };
                    self.apply_fullscreen_zoom(factor);
                    return;
                }

                let vec = match delta {
                    MouseScrollDelta::LineDelta(x, y) => egui::vec2(x * 24.0, y * 24.0),
                    MouseScrollDelta::PixelDelta(p) => egui::vec2(p.x as f32 / ppp, p.y as f32 / ppp),
                };
                self.egui_events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec,
                    modifiers: egui::Modifiers::NONE,
                });
                self.needs_redraw = true;
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key,
                        physical_key,
                        state,
                        repeat,
                        text,
                        ..
                    },
                ..
            } => {
                let pressed = state == ElementState::Pressed;
                let ctrl = self.modifiers.control_key();
                let alt = self.modifiers.alt_key();

                if pressed {
                    if matches!(logical_key, Key::Named(NamedKey::Escape)) && self.cursor_captured {
                        self.set_cursor_captured(false);
                        return;
                    }
                    // Prevent Alt+Tab from leaking to iPad/iPhone before Windows switches focus
                    if alt && matches!(logical_key, Key::Named(NamedKey::Tab)) && self.cursor_captured
                    {
                        self.set_cursor_captured(false);
                        return;
                    }
                    if matches!(logical_key, Key::Named(NamedKey::F2)) {
                        if self.ble_hid.connected_count() == 0 {
                            self.show_warning_toast(
                                "Chưa kết nối Bluetooth HID",
                                Some("Ghép đôi iPhone/iPad trong Cài đặt Bluetooth Windows"),
                            );
                        } else {
                            self.ble_hid.tap_consumer(CONSUMER_KEYBOARD_TOGGLE);
                        }
                        return;
                    }
                    // Check both PhysicalKey::Code(KeyG) and logical_key "g" so Vietnamese IME (Telex/VNI)
                    // NEVER swallows Ctrl+G!
                    let is_key_g = matches!(physical_key, PhysicalKey::Code(KeyCode::KeyG))
                        || matches!(&logical_key, Key::Character(c) if c.eq_ignore_ascii_case("g"));
                    if ctrl && is_key_g {
                        if !repeat {
                            let target = !self.cursor_captured;
                            self.set_cursor_captured(target);
                        }
                        return;
                    }
                }

                if self.cursor_captured {
                    if pressed && matches!(logical_key, Key::Named(NamedKey::F11)) {
                        self.toggle_fullscreen();
                        return;
                    }
                    // Drop Windows auto-repeat frames: iOS/iPadOS handles key-repeat natively!
                    if pressed && repeat {
                        return;
                    }
                    self.forward_hid_keyboard_event(physical_key, pressed);
                    return;
                }

                if !pressed {
                    return;
                }
                self.needs_redraw = true;

                match &logical_key {
                    Key::Named(NamedKey::F11) => self.toggle_fullscreen(),
                    Key::Named(NamedKey::Enter) if alt => self.toggle_fullscreen(),
                    Key::Character(c) if ctrl && c.eq_ignore_ascii_case("d") => {
                        self.disconnect_for_new_device();
                    }
                    Key::Character(c) if ctrl && c.eq_ignore_ascii_case("b") => {
                        self.cfg.show_sidebar = !self.cfg.show_sidebar;
                        let shell = self.current_shell_layout();
                        self.sync_window_to_shell(&shell);
                        let _ = self.cfg.save(&AppConfig::default_path());
                    }
                    Key::Character(c) if ctrl && c == "0" => {
                        if self.stats.is_fullscreen {
                            self.reset_fullscreen_zoom(true);
                        }
                    }
                    Key::Character(c) if ctrl && (c == "=" || c == "+") => {
                        if self.stats.is_fullscreen {
                            self.apply_fullscreen_zoom(1.15);
                        } else {
                            self.cfg.window_scale = (self.cfg.window_scale + 0.10).clamp(0.60, 1.40);
                            let shell = self.current_shell_layout();
                            self.sync_window_to_shell(&shell);
                            let _ = self.cfg.save(&AppConfig::default_path());
                        }
                    }
                    Key::Character(c) if ctrl && c == "-" => {
                        if self.stats.is_fullscreen {
                            self.apply_fullscreen_zoom(1.0 / 1.15);
                        } else {
                            self.cfg.window_scale = (self.cfg.window_scale - 0.10).clamp(0.60, 1.40);
                            let shell = self.current_shell_layout();
                            self.sync_window_to_shell(&shell);
                            let _ = self.cfg.save(&AppConfig::default_path());
                        }
                    }
                    Key::Character(c) if ctrl && c == "," => {
                        self.settings_ui.open = !self.settings_ui.open;
                        let shell = self.current_shell_layout();
                        self.sync_window_to_shell(&shell);
                    }
                    Key::Character(c) if ctrl && c.eq_ignore_ascii_case("m") => {
                        self.cfg.audio_enabled = !self.cfg.audio_enabled;
                        self.audio_controls.set_enabled(self.cfg.audio_enabled);
                        let _ = self.cfg.save(&AppConfig::default_path());
                    }
                    Key::Character(c) if ctrl && c.eq_ignore_ascii_case("t") => {
                        self.cfg.always_on_top = !self.cfg.always_on_top;
                        if let Some(w) = &self.window {
                            w.set_window_level(if self.cfg.always_on_top {
                                WindowLevel::AlwaysOnTop
                            } else {
                                WindowLevel::Normal
                            });
                        }
                        let _ = self.cfg.save(&AppConfig::default_path());
                    }
                    Key::Character(c) if ctrl && c.eq_ignore_ascii_case("i") => {
                        self.cfg.show_stats = !self.cfg.show_stats;
                        let _ = self.cfg.save(&AppConfig::default_path());
                    }
                    Key::Named(NamedKey::Backspace) => {
                        self.egui_events.push(egui::Event::Key {
                            key: egui::Key::Backspace,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    Key::Named(NamedKey::Delete) => {
                        self.egui_events.push(egui::Event::Key {
                            key: egui::Key::Delete,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        self.egui_events.push(egui::Event::Key {
                            key: egui::Key::ArrowLeft,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        self.egui_events.push(egui::Event::Key {
                            key: egui::Key::ArrowRight,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    _ => {
                        if !ctrl && !alt {
                            if let Some(txt) = text {
                                let clean: String =
                                    txt.chars().filter(|c| !c.is_control()).collect();
                                if !clean.is_empty() {
                                    self.egui_events.push(egui::Event::Text(clean));
                                }
                            }
                        }
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                self.render();
                if self.should_exit {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.should_exit {
            event_loop.exit();
            return;
        }

        // Check periodic status updates (BLE connection badge, toast timeout, startup warning)
        if self.ble_hid.connected_count() != self.stats.ble_clients
            || self.ble_hid.is_advertising() != self.stats.ble_advertising
            || self.ble_hid.pairing_remaining_secs() != self.stats.ble_pairing_secs
            || self.ble_hid.has_muted_devices() != self.stats.ble_has_muted
            || self.audio_controls.is_device_ready() != self.stats.audio_device_ready
        {
            self.needs_redraw = true;
        }
        let mut fade_animating = false;
        if let Some(deadline) = self.toast_until {
            let now = Instant::now();
            if now >= deadline {
                self.needs_redraw = true;
            } else if deadline.saturating_duration_since(now).as_secs_f32() < 0.28 {
                self.needs_redraw = true;
                fade_animating = true;
            }
        }
        if let Ok(g) = self.startup_error.lock() {
            if g.is_some() {
                self.needs_redraw = true;
            }
        }

        if self.needs_redraw {
            self.needs_redraw = false;
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        }

        // Event-driven low-latency sleep: keeps the Win32 message pump 100% free for 1000Hz WM_INPUT
        // and EventLoopProxy NVDEC frame wakeups instead of blocking inside VSync!
        let wait_ms = if fade_animating { 16 } else { 200 };
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(wait_ms),
        ));
    }
}

fn build_window_icon() -> Option<Icon> {
    let size = 64u32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let idx = ((y * size + x) * 4) as usize;

            // Rounded squircle SDF (center 32,32, half 29, radius 14)
            let qx = (fx - 32.0).abs() - 15.0;
            let qy = (fy - 32.0).abs() - 15.0;
            let dist = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - 14.0;
            if dist > 0.7 {
                continue;
            }
            let alpha = (0.7 - dist).clamp(0.0, 1.0);

            // Base obsidian-slate gradient
            let t = fy / 64.0;
            let mut r = 20.0 * (1.0 - t) + 12.0 * t;
            let mut g = 25.0 * (1.0 - t) + 15.0 * t;
            let mut b = 36.0 * (1.0 - t) + 22.0 * t;

            // Screen frame outline (x: 13..51, y: 15..41, thickness 3.2, bottom gap 22..42 for AirPlay triangle)
            let in_outer_box = (12.5..=51.5).contains(&fx) && (14.5..=41.5).contains(&fy);
            let in_inner_box = (16.0..=48.0).contains(&fx) && (18.0..=38.0).contains(&fy);
            let in_bottom_gap = fy > 36.0 && (22.0..=42.0).contains(&fx);
            if in_outer_box && !in_inner_box && !in_bottom_gap {
                r = 236.0;
                g = 242.0;
                b = 250.0;
            }

            // Crisp electric-blue AirPlay upward triangle (apex at (32, 31), base y=49, half-width 11)
            if (31.0..=49.5).contains(&fy) {
                let tri_half_w = ((fy - 31.0) / 18.5) * 11.2;
                if (fx - 32.0).abs() <= tri_half_w {
                    r = 59.0;
                    g = 130.0;
                    b = 246.0;
                }
            }

            rgba[idx] = r as u8;
            rgba[idx + 1] = g as u8;
            rgba[idx + 2] = b as u8;
            rgba[idx + 3] = (alpha * 255.0) as u8;
        }
    }
    Icon::from_rgba(rgba, size, size).ok()
}

fn main() -> Result<()> {
    let log_path = AppConfig::app_data_dir().join("airplay.log");
    if let Ok(log_file) = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
    {
        let _ = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(Mutex::new(log_file))
            .with_env_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
            )
            .try_init();
    }

    let cfg_path = AppConfig::default_path();
    let cfg = AppConfig::load_or_default(&cfg_path);
    let (w, h) = cfg.resolution.dimensions();
    info!(
        device = %cfg.device_name,
        resolution = %format!("{w}x{h}@{}fps", cfg.max_fps),
        audio = cfg.audio_enabled,
        "Starting AirPlay Screen Mirroring Receiver"
    );

    let signing_key = SigningKey::generate(&mut OsRng);
    let ed25519_pk = signing_key.verifying_key().to_bytes();

    let discovery = Arc::new(Mutex::new(Some(AirPlayDiscovery::start(&cfg, &ed25519_pk)?)));
    let shared_cfg = Arc::new(RwLock::new(cfg.clone()));

    let audio_controls = AudioControls::new(cfg.audio_enabled, cfg.audio_volume);
    let audio_player = match WasapiAudioPlayer::start(audio_controls.clone()) {
        Ok(p) => Some(Arc::new(p)),
        Err(err) => {
            warn!(%err, "WASAPI audio player unavailable; running video-only");
            None
        }
    };

    // Always release OS ClipCursor even if an unexpected panic occurs while captured
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        AirPlayApp::release_os_cursor_clip();
        prev_hook(info);
    }));

    let ble_hid = BleHidController::start(cfg.ble_hid_enabled);
    let (video_tx, video_rx) = mpsc::sync_channel::<VideoPacket>(180);

    let hooks: Arc<dyn MediaHooks> = Arc::new(AppMediaHooks {
        video_tx,
        audio_player,
        audio_task: Mutex::new(None),
        active_audio_session: AtomicU64::new(0),
    });
    let rtsp_control = RtspControl::new(hooks);

    let startup_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let startup_err_net = startup_error.clone();
    let rt_cfg = shared_cfg.clone();
    let rt_ctrl = rtsp_control.clone();
    std::thread::Builder::new()
        .name("airplay-net".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("Failed to create Tokio runtime");
            rt.block_on(async move {
                if let Err(err) = run_rtsp_server(rt_cfg, signing_key, rt_ctrl).await {
                    warn!(%err, "RTSP server exited with error");
                    if let Ok(mut g) = startup_err_net.lock() {
                        *g = Some(
                            "Cổng 7000 đang bận (có bản AirPlay khác đang chạy nền). Hãy đóng bản cũ trước.".to_string(),
                        );
                    }
                }
            });
        })?;

    let event_loop = EventLoop::new()?;
    let wakeup_proxy = event_loop.create_proxy();

    let mut app = AirPlayApp {
        settings_ui: SettingsUi::new(&cfg.device_name),
        cfg,
        shared_cfg,
        ed25519_pk,
        discovery,
        audio_controls,
        ble_hid,
        rtsp_control,
        video_rx: Some(video_rx),
        video_out: Arc::new(Mutex::new(SharedVideoOutput::default())),
        wakeup_proxy,
        window: None,
        renderer: None,
        egui_ctx: egui::Context::default(),
        egui_painter: None,
        cached_capture_hud: None,
        egui_events: Vec::new(),
        pointer_pos: egui::Pos2::ZERO,
        modifiers: ModifiersState::empty(),
        stats: StreamStats::default(),
        last_shell_logical: (0, 0),
        should_exit: false,
        needs_redraw: true,
        cursor_captured: false,
        captured_at: None,
        fullscreen_zoom: 1.0,
        fullscreen_pan: [0.0, 0.0],
        panning_zoom: false,
        last_pan_pos: None,
        last_dbl_click: None,
        pressed_hid_keys: Vec::new(),
        startup_error,
        toast_until: None,
        last_decoded_count: 0,
        fps_timer: Instant::now(),
        start_time: Instant::now(),
    };

    event_loop.run_app(&mut app)?;
    Ok(())
}
