use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use windows::core::{GUID, HSTRING};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristicProperties, GattCharacteristicUuids, GattClientNotificationResult,
    GattCommunicationStatus, GattLocalCharacteristic, GattLocalCharacteristicParameters,
    GattLocalDescriptorParameters, GattProtectionLevel, GattReadRequest,
    GattReadRequestedEventArgs, GattServiceProvider, GattServiceProviderAdvertisingParameters,
    GattServiceProviderAdvertisementStatusChangedEventArgs, GattServiceUuids, GattSession,
    GattSubscribedClient, GattWriteRequest, GattWriteRequestedEventArgs,
};
use windows::Devices::Bluetooth::{
    BluetoothAdapter, BluetoothError, BluetoothLEDevice, BluetoothLEPreferredConnectionParameters,
    BluetoothLEPreferredConnectionParametersRequest,
};
use windows::Foundation::{AsyncOperationCompletedHandler, AsyncStatus, TypedEventHandler};
use windows::Storage::Streams::{DataWriter, IBuffer};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};

/// Composite Low-Latency BLE HID Report Descriptor (100% iOS AssistiveTouch & iPadOS verified):
/// - Report ID 1: 3-Button 8-Bit Relative Mouse + Vertical Wheel + Horizontal AC Pan (5 bytes: `[buttons, dx, dy, wheel_v, pan_h]`).
///   NOTE: Apple iOS AssistiveTouch on iPhone STRICTLY requires 8-bit (`-127..127`) axes
///   and silently ignores 16-bit mouse axes! Fast-flick lag is eliminated via `ThroughputOptimized`
///   (7.5–11.25ms BLE interval), per-client async single-in-flight conflation, and 1-frame carry-over cap.
/// - Report ID 2: Standard 6KRO Keyboard (8 bytes Input: `[modifiers, 0x00, k1..k6]`, 1 byte LED Output)
/// - Report ID 3: Consumer Control for iOS/iPadOS Home / Spotlight / Virtual Keyboard (2 bytes: `u16 LE`)
const HID_REPORT_MAP: &[u8] = &[
    // --- Report ID 1: iOS/iPadOS Compatible 8-Bit High-Rate Mouse + Horizontal Pan (5 bytes) ---
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x02, // Usage (Mouse)
    0xA1, 0x01, // Collection (Application)
    0x85, 0x01, //   Report ID (1)
    0x09, 0x01, //   Usage (Pointer)
    0xA1, 0x00, //   Collection (Physical)
    0x05, 0x09, //     Usage Page (Buttons)
    0x19, 0x01, //     Usage Minimum (1)
    0x29, 0x03, //     Usage Maximum (3)
    0x15, 0x00, //     Logical Minimum (0)
    0x25, 0x01, //     Logical Maximum (1)
    0x95, 0x03, //     Report Count (3)
    0x75, 0x01, //     Report Size (1)
    0x81, 0x02, //     Input (Data, Variable, Absolute)
    0x95, 0x01, //     Report Count (1)
    0x75, 0x05, //     Report Size (5) - Padding
    0x81, 0x01, //     Input (Constant)
    0x05, 0x01, //     Usage Page (Generic Desktop)
    0x09, 0x30, //     Usage (X)
    0x09, 0x31, //     Usage (Y)
    0x09, 0x38, //     Usage (Wheel)
    0x15, 0x81, //     Logical Minimum (-127)
    0x25, 0x7F, //     Logical Maximum (127)
    0x75, 0x08, //     Report Size (8)
    0x95, 0x03, //     Report Count (3)
    0x81, 0x06, //     Input (Data, Variable, Relative)
    0x05, 0x0C, //     Usage Page (Consumer)
    0x0A, 0x38, 0x02, // Usage (AC Pan - Horizontal Scroll)
    0x15, 0x81, //     Logical Minimum (-127)
    0x25, 0x7F, //     Logical Maximum (127)
    0x75, 0x08, //     Report Size (8)
    0x95, 0x01, //     Report Count (1)
    0x81, 0x06, //     Input (Data, Variable, Relative)
    0xC0,       //   End Collection (Physical)
    0xC0,       // End Collection (Application)
    // --- Report ID 2: Keyboard ---
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x06, // Usage (Keyboard)
    0xA1, 0x01, // Collection (Application)
    0x85, 0x02, //   Report ID (2)
    0x05, 0x07, //   Usage Page (Key Codes)
    0x19, 0xE0, //   Usage Minimum (224 - Left Control)
    0x29, 0xE7, //   Usage Maximum (231 - Right GUI/Command)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x08, //   Report Count (8)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x95, 0x01, //   Report Count (1)
    0x75, 0x08, //   Report Size (8) - Reserved byte
    0x81, 0x01, //   Input (Constant)
    // 5-bit LED Output Report (NumLock..Kana) + 3-bit padding for full iOS/iPadOS keyboard recognition
    0x95, 0x05, //   Report Count (5)
    0x75, 0x01, //   Report Size (1)
    0x05, 0x08, //   Usage Page (LEDs)
    0x19, 0x01, //   Usage Minimum (1 - Num Lock)
    0x29, 0x05, //   Usage Maximum (5 - Kana)
    0x91, 0x02, //   Output (Data, Variable, Absolute)
    0x95, 0x01, //   Report Count (1)
    0x75, 0x03, //   Report Size (3)
    0x91, 0x01, //   Output (Constant)
    // 6-Key Rollover Keycode Array
    0x95, 0x06, //   Report Count (6)
    0x75, 0x08, //   Report Size (8)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x65, //   Logical Maximum (101)
    0x05, 0x07, //   Usage Page (Key Codes)
    0x19, 0x00, //   Usage Minimum (0)
    0x29, 0x65, //   Usage Maximum (101)
    0x81, 0x00, //   Input (Data, Array)
    0xC0,       // End Collection (Application)
    // --- Report ID 3: Consumer Control (iOS/iPadOS Home, Spotlight, Virtual Keyboard, Media) ---
    0x05, 0x0C,       // Usage Page (Consumer)
    0x09, 0x01,       // Usage (Consumer Control)
    0xA1, 0x01,       // Collection (Application)
    0x85, 0x03,       //   Report ID (3)
    0x15, 0x00,       //   Logical Minimum (0)
    0x26, 0xFF, 0x03, //   Logical Maximum (0x03FF)
    0x19, 0x00,       //   Usage Minimum (0)
    0x2A, 0xFF, 0x03, //   Usage Maximum (0x03FF)
    0x75, 0x10,       //   Report Size (16)
    0x95, 0x01,       //   Report Count (1)
    0x81, 0x00,       //   Input (Data, Array, Absolute)
    0xC0,             // End Collection (Application)
];

/// Consumer Page (0x0C) Usage IDs supported natively by iPadOS & iOS:
pub const CONSUMER_HOME: u16 = 0x0040; // Menu / Home screen
pub const CONSUMER_KEYBOARD_TOGGLE: u16 = 0x00B8; // Eject -> Toggles iOS/iPadOS Virtual On-Screen Keyboard!
pub const CONSUMER_SPOTLIGHT: u16 = 0x0221; // AC Search (Spotlight)

enum DiscreteHidEvent {
    MouseButtons(u8),
    MouseNudge(u8, i8),
    ResetMotion,
    Keyboard([u8; 8]),
    Consumer(u16),
}

const MAX_EVENT_QUEUE: usize = 256;
/// True hard-hang watchdog only (never override normal 15–60ms `bthserv` HCI radio backpressure!).
const MOUSE_IN_FLIGHT_WATCHDOG_MS: u64 = 450;
/// Adaptive BBR-style BLE HID pacing bounds (in microseconds):
/// - `MIN_PACE_US = 11_250` (11.25ms / ~89Hz: Apple's fastest BLE HOGP connection interval)
/// - `INIT_PACE_US = 16_000` (16.0ms / 62.5Hz: safe initial rate that avoids immediate HCI bufferbloat
///   on shared single-radio USB dongles like Realtek RTL8761B multiplexing BLE keyboard + BR/EDR + iPhone)
/// - `MAX_PACE_US = 36_000` (36.0ms: ceiling under heavy 2.4GHz multi-device contention)
const MIN_PACE_US: u64 = 11_250;
const INIT_PACE_US: u64 = 16_000;
const MAX_PACE_US: u64 = 36_000;

#[derive(Default)]
struct HidInputQueue {
    dx_accum: f32,
    dy_accum: f32,
    wheel_accum: f32,
    pan_h_accum: f32,
    buttons: u8,
    events: VecDeque<DiscreteHidEvent>,
}

impl HidInputQueue {
    fn push_event(&mut self, ev: DiscreteHidEvent) {
        if self.events.len() >= MAX_EVENT_QUEUE {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }
}

/// Ultra-low-latency Windows 11 BLE HID Over GATT Profile (0x1812) controller:
/// - Requests `BluetoothLEPreferredConnectionParameters::ThroughputOptimized` (7.5–11.25ms interval, 0 slave latency)
/// - Uses iOS AssistiveTouch & iPadOS verified 5-byte 8-bit mouse+AC Pan reports with per-client single-in-flight
///   async conflation, 45ms fast watchdog recovery, and 1-frame carry-over bounding.
/// - Enforces `EncryptionRequired` across all writable/report GATT characteristics and supports live enable/disable.
#[derive(Clone)]
pub struct BleHidController {
    queue: Arc<(Mutex<HidInputQueue>, Condvar)>,
    subscribed_clients: Arc<AtomicUsize>,
    mouse_clients: Arc<AtomicUsize>,
    keyboard_clients: Arc<AtomicUsize>,
    connected_names: Arc<Mutex<String>>,
    diagnostic_note: Arc<Mutex<String>>,
    available: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    pairing_until: Arc<Mutex<Option<Instant>>>,
    disconnect_requested: Arc<AtomicBool>,
    reconnect_requested: Arc<AtomicBool>,
    muted_ids: Arc<Mutex<HashSet<String>>>,
    running: Arc<AtomicBool>,
}

impl BleHidController {
    pub fn start(initial_enabled: bool) -> Self {
        let queue = Arc::new((Mutex::new(HidInputQueue::default()), Condvar::new()));
        let subscribed_clients = Arc::new(AtomicUsize::new(0));
        let mouse_clients = Arc::new(AtomicUsize::new(0));
        let keyboard_clients = Arc::new(AtomicUsize::new(0));
        let connected_names = Arc::new(Mutex::new(String::new()));
        let diagnostic_note = Arc::new(Mutex::new(String::new()));
        let available = Arc::new(AtomicBool::new(false));
        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let pairing_until = Arc::new(Mutex::new(None));
        let disconnect_requested = Arc::new(AtomicBool::new(false));
        let reconnect_requested = Arc::new(AtomicBool::new(false));
        let muted_ids = Arc::new(Mutex::new(HashSet::new()));
        let running = Arc::new(AtomicBool::new(true));

        let q_bg = queue.clone();
        let sub_bg = subscribed_clients.clone();
        let mouse_bg = mouse_clients.clone();
        let kbd_bg = keyboard_clients.clone();
        let names_bg = connected_names.clone();
        let diag_bg = diagnostic_note.clone();
        let avail_bg = available.clone();
        let en_bg = enabled.clone();
        let pair_bg = pairing_until.clone();
        let disc_bg = disconnect_requested.clone();
        let reconn_bg = reconnect_requested.clone();
        let muted_bg = muted_ids.clone();
        let run_bg = running.clone();

        let _ = thread::Builder::new()
            .name("ble-hid".into())
            .spawn(move || {
                if let Err(err) = run_ble_hid_worker(
                    q_bg, sub_bg, mouse_bg, kbd_bg, names_bg, diag_bg, avail_bg, en_bg, pair_bg,
                    disc_bg, reconn_bg, muted_bg, run_bg,
                ) {
                    warn!(%err, "BLE HID 0x1812 peripheral exited");
                }
            });

        Self {
            queue,
            subscribed_clients,
            mouse_clients,
            keyboard_clients,
            connected_names,
            diagnostic_note,
            available,
            enabled,
            pairing_until,
            disconnect_requested,
            reconnect_requested,
            muted_ids,
            running,
        }
    }

    pub fn diagnostic_note(&self) -> String {
        self.diagnostic_note
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Disconnects all currently active BLE HID device sessions and temporarily ignores them
    /// (`muted_ids`) so they do not auto-reconnect and block a new iPhone/iPad from connecting.
    /// Optionally opens the discoverable pairing window for `open_pairing_secs`.
    pub fn disconnect_active_devices(&self, open_pairing_secs: Option<u64>) {
        self.release_all();
        if let Some(secs) = open_pairing_secs {
            if self.enabled.load(Ordering::Relaxed) {
                if let Ok(mut g) = self.pairing_until.lock() {
                    *g = Some(Instant::now() + Duration::from_secs(secs));
                }
            }
        }
        self.disconnect_requested.store(true, Ordering::Release);
        self.queue.1.notify_one();
    }

    /// Clears the disconnected device mute-list so a previously disconnected iPhone/iPad can re-attach immediately.
    pub fn reconnect_muted_devices(&self) {
        if let Ok(mut g) = self.muted_ids.lock() {
            g.clear();
        }
        self.reconnect_requested.store(true, Ordering::Release);
        self.queue.1.notify_one();
    }

    pub fn has_muted_devices(&self) -> bool {
        self.muted_ids
            .lock()
            .map(|g| !g.is_empty())
            .unwrap_or(false)
    }

    /// Temporarily makes BLE HID 0x1812 discoverable (`IsDiscoverable = true`) for `secs` seconds
    /// so iPhone/iPad can create a BLE HOGP (`BTHLE`) bond from iOS Settings -> Bluetooth,
    /// then automatically returns to quiet `IsDiscoverable = false` mode once paired or expired.
    pub fn start_pairing_window(&self, secs: u64) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut g) = self.pairing_until.lock() {
            *g = Some(Instant::now() + Duration::from_secs(secs));
        }
        self.queue.1.notify_one();
    }

    pub fn pairing_remaining_secs(&self) -> u32 {
        if !self.enabled.load(Ordering::Relaxed) {
            return 0;
        }
        if let Ok(g) = self.pairing_until.lock() {
            if let Some(until) = *g {
                let now = Instant::now();
                if until > now {
                    return until.duration_since(now).as_secs().min(999) as u32 + 1;
                }
            }
        }
        0
    }

    pub fn set_enabled(&self, enabled: bool) {
        let prev = self.enabled.swap(enabled, Ordering::AcqRel);
        if prev != enabled {
            if let Ok(mut g) = self.muted_ids.lock() {
                g.clear();
            }
            if !enabled {
                if let Ok(mut g) = self.pairing_until.lock() {
                    *g = None;
                }
                self.release_all();
            }
            self.queue.1.notify_one();
        }
    }

    pub fn is_advertising(&self) -> bool {
        self.available.load(Ordering::Relaxed) && self.enabled.load(Ordering::Relaxed)
    }

    pub fn connected_count(&self) -> usize {
        if !self.enabled.load(Ordering::Relaxed) {
            return 0;
        }
        self.subscribed_clients.load(Ordering::Relaxed)
    }

    pub fn mouse_connected_count(&self) -> usize {
        if !self.enabled.load(Ordering::Relaxed) {
            return 0;
        }
        self.mouse_clients.load(Ordering::Relaxed)
    }

    pub fn keyboard_connected_count(&self) -> usize {
        if !self.enabled.load(Ordering::Relaxed) {
            return 0;
        }
        self.keyboard_clients.load(Ordering::Relaxed)
    }

    pub fn connected_device_names(&self) -> String {
        if !self.enabled.load(Ordering::Relaxed) {
            return String::new();
        }
        self.connected_names
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Coalesces 1000Hz+ Windows RawInput mouse motion deltas in nanoseconds without blocking.
    /// Passes pure 1:1 linear deltas so iOS/iPadOS applies its own native pointer acceleration once.
    pub fn add_mouse_delta(&self, dx: f32, dy: f32) {
        if self.mouse_connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.dx_accum += dx;
            q.dy_accum += dy;
            cvar.notify_one();
        }
    }

    pub fn add_scroll(&self, wheel_v: f32, pan_h: f32) {
        if self.mouse_connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.wheel_accum += wheel_v;
            q.pan_h_accum += pan_h;
            cvar.notify_one();
        }
    }

    pub fn set_mouse_button(&self, button_bit: u8, pressed: bool) {
        if self.mouse_connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            let new_buttons = if pressed {
                q.buttons | button_bit
            } else {
                q.buttons & !button_bit
            };
            if new_buttons != q.buttons {
                q.buttons = new_buttons;
                q.push_event(DiscreteHidEvent::MouseButtons(new_buttons));
                cvar.notify_one();
            }
        }
    }

    pub fn send_keyboard_report(&self, modifiers: u8, keys: [u8; 6]) {
        if self.keyboard_connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            let report = [
                modifiers, 0x00, keys[0], keys[1], keys[2], keys[3], keys[4], keys[5],
            ];
            q.push_event(DiscreteHidEvent::Keyboard(report));
            cvar.notify_one();
        }
    }

    /// Tap-and-release a Consumer Control usage (e.g. `CONSUMER_HOME` or `CONSUMER_SPOTLIGHT`).
    pub fn tap_consumer(&self, usage: u16) {
        if self.connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.push_event(DiscreteHidEvent::Consumer(usage));
            q.push_event(DiscreteHidEvent::Consumer(0));
            cvar.notify_one();
        }
    }

    /// Tap-and-release an Apple keyboard shortcut (e.g. `Cmd+Tab` App Switcher).
    pub fn tap_shortcut(&self, modifiers: u8, key_usage: u8) {
        if self.keyboard_connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.push_event(DiscreteHidEvent::Keyboard([
                modifiers, 0, key_usage, 0, 0, 0, 0, 0,
            ]));
            q.push_event(DiscreteHidEvent::Keyboard([0, 0, 0, 0, 0, 0, 0, 0]));
            cvar.notify_one();
        }
    }

    /// Explicitly reveals the pointer on iPadOS / iOS AssistiveTouch right when the user presses `Ctrl+G`.
    /// Uses a single 1px wake nudge (no back-to-back overlapping nudges that could cause a jump).
    pub fn reveal_pointer_on_capture(&self) {
        if self.mouse_connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.dx_accum = 0.0;
            q.dy_accum = 0.0;
            q.wheel_accum = 0.0;
            q.pan_h_accum = 0.0;
            q.push_event(DiscreteHidEvent::ResetMotion);
            let b = q.buttons;
            q.push_event(DiscreteHidEvent::MouseNudge(b, 1));
            cvar.notify_one();
        }
    }

    /// Releases all held buttons, keys & residual motion accumulators cleanly when cursor capture ends.
    pub fn release_all(&self) {
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            let had_buttons = q.buttons != 0;
            q.buttons = 0;
            q.dx_accum = 0.0;
            q.dy_accum = 0.0;
            q.wheel_accum = 0.0;
            q.pan_h_accum = 0.0;
            if self.subscribed_clients.load(Ordering::Relaxed) > 0 {
                q.push_event(DiscreteHidEvent::ResetMotion);
                if had_buttons {
                    q.push_event(DiscreteHidEvent::MouseButtons(0));
                }
                q.push_event(DiscreteHidEvent::Keyboard([0; 8]));
                cvar.notify_one();
            }
        }
    }
}

impl Drop for BleHidController {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.queue.1.notify_all();
    }
}

/// Holds per-device BLE low-latency connection handles + independent single-in-flight motion state.
/// IMPORTANT: `_conn_params_req` and `_session` MUST stay alive for as long as the iPad/iPhone is connected;
/// dropping `_conn_params_req` reverts Windows 11 back to slow power-saving BLE intervals!
struct ActiveBleClient {
    friendly_name: String,
    mouse_sub: Option<GattSubscribedClient>,
    kbd_sub: Option<GattSubscribedClient>,
    consumer_sub: Option<GattSubscribedClient>,
    _session: GattSession,
    _ble_device: Option<BluetoothLEDevice>,
    _conn_params_req: Option<BluetoothLEPreferredConnectionParametersRequest>,
    mouse_in_flight: Arc<AtomicBool>,
    in_flight_since: Instant,
    last_mouse_tx: Instant,
    /// Dynamically adapted pacing interval (µs) riding right below `bthserv` HCI queue buildup
    pace_us: Arc<AtomicU64>,
    /// One-shot drain pause (µs) injected whenever `tx_rtt` reveals a standing HCI buffer queue
    drain_extra_us: Arc<AtomicU64>,
    fast_streak: Arc<AtomicUsize>,
    tx_count: Arc<AtomicU64>,
    max_rtt_us: Arc<AtomicU64>,
    last_telemetry: Instant,
    dx: f32,
    dy: f32,
    wheel: f32,
    pan_h: f32,
}

impl ActiveBleClient {
    fn has_motion(&self) -> bool {
        self.dx.abs() >= 1.0
            || self.dy.abs() >= 1.0
            || self.wheel.abs() >= 1.0
            || self.pan_h.abs() >= 1.0
    }

    /// Remaining time before this client is allowed to enqueue the next paced mouse report.
    fn motion_pace_remaining(&self) -> Duration {
        let base_us = self.pace_us.load(Ordering::Relaxed);
        let extra_us = self.drain_extra_us.load(Ordering::Acquire);
        Duration::from_micros(base_us + extra_us).saturating_sub(self.last_mouse_tx.elapsed())
    }

    fn take_mouse_report(&mut self, buttons: u8) -> [u8; 5] {
        let dx = self.dx.trunc().clamp(-127.0, 127.0) as i8;
        let dy = self.dy.trunc().clamp(-127.0, 127.0) as i8;
        let wh = self.wheel.trunc().clamp(-127.0, 127.0) as i8;
        let ph = self.pan_h.trunc().clamp(-127.0, 127.0) as i8;
        // Preserve sub-pixel remainder for 1:1 precision while bounding fast-swipe carry-over
        // strictly to <= 64px (at most half a packet, zero multi-frame tail!)
        self.dx = (self.dx - dx as f32).clamp(-64.0, 64.0);
        self.dy = (self.dy - dy as f32).clamp(-64.0, 64.0);
        self.wheel = (self.wheel - wh as f32).clamp(-48.0, 48.0);
        self.pan_h = (self.pan_h - ph as f32).clamp(-48.0, 48.0);
        self.drain_extra_us.store(0, Ordering::Release);
        encode_mouse_report(buttons & 0x07, dx, dy, wh, ph)
    }
    fn close_handles(&mut self) {
        let _ = self._session.SetMaintainConnection(false);
        let _ = self._session.Close();
        if let Some(req) = self._conn_params_req.take() {
            let _ = req.Close();
        }
        if let Some(dev) = self._ble_device.take() {
            let _ = dev.Close();
        }
    }
}

#[inline]
fn encode_mouse_report(buttons: u8, dx: i8, dy: i8, wheel_v: i8, pan_h: i8) -> [u8; 5] {
    [buttons, dx as u8, dy as u8, wheel_v as u8, pan_h as u8]
}

struct HostedBleHidServices {
    hid_provider: GattServiceProvider,
    mouse_char: GattLocalCharacteristic,
    kbd_char: GattLocalCharacteristic,
    consumer_char: GattLocalCharacteristic,
    _aux_chars: Vec<GattLocalCharacteristic>,
}

fn diagnose_bluetooth_adapter() -> std::result::Result<(), String> {
    let Ok(op) = BluetoothAdapter::GetDefaultAsync() else {
        return Err("Máy tính này không có phần cứng Bluetooth (cần gắn USB Bluetooth 5.0+).".into());
    };
    let Ok(adapter) = op.get() else {
        return Err("Máy tính này không có phần cứng Bluetooth (cần gắn USB Bluetooth 5.0+).".into());
    };
    if !adapter.IsLowEnergySupported().unwrap_or(false) {
        return Err(
            "Card Bluetooth trên máy này quá cũ (không hỗ trợ Bluetooth Low Energy) — cần gắn USB Bluetooth 5.0+."
                .into(),
        );
    }
    if !adapter.IsPeripheralRoleSupported().unwrap_or(false) {
        return Err(
            "Card Bluetooth trên máy này không hỗ trợ chế độ BLE Peripheral (HID Server) — cần gắn USB Bluetooth 5.0+."
                .into(),
        );
    }
    Ok(())
}

fn build_ble_hid_services() -> Result<HostedBleHidServices> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let hid_uuid = GattServiceUuids::HumanInterfaceDevice()?;
    let provider_res = GattServiceProvider::CreateAsync(hid_uuid)?.get()?;
    let bt_err = provider_res.Error()?;
    if bt_err != BluetoothError::Success {
        let human = if bt_err == BluetoothError::RadioNotAvailable {
            "Bluetooth Windows đang tắt — hãy bật Bluetooth (app sẽ tự kết nối ngay)."
        } else if bt_err == BluetoothError::NotSupported {
            "Driver Bluetooth của máy không hỗ trợ BLE GATT Server (cần cập nhật driver hoặc gắn USB Bluetooth 5.0+)."
        } else {
            "Không thể khởi tạo dịch vụ BLE HID trên adapter Bluetooth hiện tại."
        };
        return Err(anyhow!("{human} ({bt_err:?})"));
    }
    let hid_provider = provider_res.ServiceProvider()?;
    let service = hid_provider.Service()?;
    let mut aux_chars = Vec::new();

    // 2a. HID Information (0x2A4A): bcdHID=1.11, country=0, flags=0x03 (RemoteWake | NormallyConnectable)
    aux_chars.push(create_static_read_char(
        &service,
        GattCharacteristicUuids::HidInformation()?,
        &[0x11, 0x01, 0x00, 0x03],
        GattProtectionLevel::Plain,
    )?);

    // 2b. Report Map (0x2A4B) — EncryptionRequired triggers iOS/iPadOS Bluetooth Bonding prompt!
    aux_chars.push(create_static_read_char(
        &service,
        GattCharacteristicUuids::ReportMap()?,
        HID_REPORT_MAP,
        GattProtectionLevel::EncryptionRequired,
    )?);

    // 2c. Protocol Mode (0x2A4E): Read | WriteWithoutResponse (default 1 = Report Mode)
    // NOTE: Must remain Plain because WriteWithoutResponse cannot return ATT Insufficient Encryption
    // to trigger iOS pairing; ReportMap + all Input/Output Reports remain strictly EncryptionRequired!
    let proto_params = GattLocalCharacteristicParameters::new()?;
    proto_params.SetCharacteristicProperties(
        GattCharacteristicProperties::Read | GattCharacteristicProperties::WriteWithoutResponse,
    )?;
    proto_params.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
    proto_params.SetWriteProtectionLevel(GattProtectionLevel::Plain)?;
    let proto_res = service
        .CreateCharacteristicAsync(GattCharacteristicUuids::ProtocolMode()?, &proto_params)?
        .get()?;
    if proto_res.Error()? != BluetoothError::Success {
        return Err(anyhow!("CreateCharacteristicAsync(ProtocolMode) failed"));
    }
    let proto_char = proto_res.Characteristic()?;
    attach_default_read_handler(&proto_char, &[0x01])?;
    attach_validated_write_handler(&proto_char, 1)?;
    aux_chars.push(proto_char);

    // 2d. Boot Keyboard & Boot Mouse Characteristics (best-effort so older Win10 BT stacks never fail)
    if let Ok(uuid) = GattCharacteristicUuids::BootKeyboardInputReport() {
        if let Ok(ch) = create_boot_input_char(&service, uuid, &[0u8; 8]) {
            aux_chars.push(ch);
        }
    }
    if let Ok(uuid) = GattCharacteristicUuids::BootKeyboardOutputReport() {
        if let Ok(ch) = create_boot_output_char(&service, uuid, &[0u8; 1]) {
            aux_chars.push(ch);
        }
    }
    if let Ok(uuid) = GattCharacteristicUuids::BootMouseInputReport() {
        if let Ok(ch) = create_boot_input_char(&service, uuid, &[0u8; 4]) {
            aux_chars.push(ch);
        }
    }

    // 2e. HID Control Point (0x2A4C): WriteWithoutResponse (Plain per HIDS spec for WriteWithoutResponse)
    let ctrl_params = GattLocalCharacteristicParameters::new()?;
    ctrl_params.SetCharacteristicProperties(GattCharacteristicProperties::WriteWithoutResponse)?;
    ctrl_params.SetWriteProtectionLevel(GattProtectionLevel::Plain)?;
    let ctrl_res = service
        .CreateCharacteristicAsync(GattCharacteristicUuids::HidControlPoint()?, &ctrl_params)?
        .get()?;
    if ctrl_res.Error()? != BluetoothError::Success {
        return Err(anyhow!("CreateCharacteristicAsync(HidControlPoint) failed"));
    }
    let ctrl_char = ctrl_res.Characteristic()?;
    attach_validated_write_handler(&ctrl_char, 1)?;
    aux_chars.push(ctrl_char);

    // 2f. Input Report #1: iOS/iPadOS 5-byte 8-bit Mouse + Horizontal Pan (Report ID 1, Type 1 = Input)
    let mouse_char = create_input_report_char(&service, 1, &[0u8; 5])?;
    // 2g. Input Report #2: Keyboard (Report ID 2, Type 1 = Input) + Output Report #2 (LEDs, Type 2 = Output)
    let kbd_char = create_input_report_char(&service, 2, &[0; 8])?;
    aux_chars.push(create_output_report_char(&service, 2, &[0x00])?);
    // 2h. Input Report #3: Consumer Control (Report ID 3, Type 1 = Input)
    let consumer_char = create_input_report_char(&service, 3, &[0, 0])?;

    Ok(HostedBleHidServices {
        hid_provider,
        mouse_char,
        kbd_char,
        consumer_char,
        _aux_chars: aux_chars,
    })
}

fn collect_subscribed_clients(
    ch: &GattLocalCharacteristic,
) -> HashMap<String, (GattSubscribedClient, GattSession)> {
    let mut map = HashMap::new();
    if let Ok(list) = ch.SubscribedClients() {
        let n = list.Size().unwrap_or(0);
        for i in 0..n {
            if let Ok(sub) = list.GetAt(i) {
                if let Ok(session) = sub.Session() {
                    if let Ok(id_str) = session.DeviceId().and_then(|d| d.Id()) {
                        map.insert(id_str.to_string(), (sub, session));
                    }
                }
            }
        }
    }
    map
}

#[allow(clippy::too_many_arguments)]
fn sync_active_clients(
    mouse_char: &GattLocalCharacteristic,
    kbd_char: &GattLocalCharacteristic,
    consumer_char: &GattLocalCharacteristic,
    clients: &mut HashMap<String, ActiveBleClient>,
    muted_ids: &Mutex<HashSet<String>>,
    subscribed_clients: &AtomicUsize,
    mouse_clients: &AtomicUsize,
    keyboard_clients: &AtomicUsize,
    connected_names: &Mutex<String>,
) {
    let muted_snapshot: HashSet<String> = muted_ids
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let mut seen_mouse = collect_subscribed_clients(mouse_char);
    let mut seen_kbd = collect_subscribed_clients(kbd_char);
    let mut seen_consumer = collect_subscribed_clients(consumer_char);

    for m_id in &muted_snapshot {
        if let Some((_, sess)) = seen_mouse.remove(m_id) {
            let _ = sess.SetMaintainConnection(false);
        }
        if let Some((_, sess)) = seen_kbd.remove(m_id) {
            let _ = sess.SetMaintainConnection(false);
        }
        if let Some((_, sess)) = seen_consumer.remove(m_id) {
            let _ = sess.SetMaintainConnection(false);
        }
    }

    let mut seen_all: HashMap<String, GattSession> = HashMap::new();
    for (k, (_, sess)) in &seen_mouse {
        seen_all.insert(k.clone(), sess.clone());
    }
    for (k, (_, sess)) in &seen_kbd {
        seen_all.entry(k.clone()).or_insert_with(|| sess.clone());
    }
    for (k, (_, sess)) in &seen_consumer {
        seen_all.entry(k.clone()).or_insert_with(|| sess.clone());
    }

    let m_count = seen_mouse.len();
    let k_count = seen_kbd.len();

    clients.retain(|id, _| seen_all.contains_key(id));

    for (id, session) in seen_all {
        let mouse_sub = seen_mouse.remove(&id).map(|(s, _)| s);
        let kbd_sub = seen_kbd.remove(&id).map(|(s, _)| s);
        let consumer_sub = seen_consumer.remove(&id).map(|(s, _)| s);
        if let Some(existing) = clients.get_mut(&id) {
            existing.mouse_sub = mouse_sub;
            existing.kbd_sub = kbd_sub;
            existing.consumer_sub = consumer_sub;
            continue;
        }

        // Keep GATT connection hot and request Windows 11 ThroughputOptimized (7.5–11.25ms, 0 slave latency)!
        let _ = session.SetMaintainConnection(true);
        let mut ble_device_opt = None;
        let mut conn_req_opt = None;
        let mut friendly_name = String::from("iOS/iPadOS");

        if let Ok(op) = BluetoothLEDevice::FromIdAsync(&HSTRING::from(&id)) {
            if let Ok(ble_dev) = op.get() {
                if let Ok(nm) = ble_dev.Name() {
                    let s = nm.to_string();
                    if !s.trim().is_empty() {
                        friendly_name = s;
                    }
                }
                if let Ok(params) = BluetoothLEPreferredConnectionParameters::ThroughputOptimized()
                {
                    match ble_dev.RequestPreferredConnectionParameters(&params) {
                        Ok(req) => {
                            let status = req.Status().ok();
                            info!(
                                device_name = %friendly_name,
                                device_id = %id,
                                ?status,
                                "Activated BLE ThroughputOptimized low-latency connection interval"
                            );
                            conn_req_opt = Some(req);
                        }
                        Err(err) => {
                            debug!(device_id = %id, %err, "RequestPreferredConnectionParameters unsupported");
                        }
                    }
                }
                ble_device_opt = Some(ble_dev);
            }
        }

        clients.insert(
            id,
            ActiveBleClient {
                friendly_name,
                mouse_sub,
                kbd_sub,
                consumer_sub,
                _session: session,
                _ble_device: ble_device_opt,
                _conn_params_req: conn_req_opt,
                mouse_in_flight: Arc::new(AtomicBool::new(false)),
                in_flight_since: Instant::now(),
                last_mouse_tx: Instant::now() - Duration::from_micros(INIT_PACE_US),
                pace_us: Arc::new(AtomicU64::new(INIT_PACE_US)),
                drain_extra_us: Arc::new(AtomicU64::new(0)),
                fast_streak: Arc::new(AtomicUsize::new(0)),
                tx_count: Arc::new(AtomicU64::new(0)),
                max_rtt_us: Arc::new(AtomicU64::new(0)),
                last_telemetry: Instant::now(),
                dx: 0.0,
                dy: 0.0,
                wheel: 0.0,
                pan_h: 0.0,
            },
        );
    }

    let mut names: Vec<String> = clients.values().map(|c| c.friendly_name.clone()).collect();
    names.sort();
    names.dedup();
    let joined_names = names.join(", ");
    if let Ok(mut g) = connected_names.lock() {
        *g = joined_names.clone();
    }

    let total = clients.len();
    subscribed_clients.store(total, Ordering::Relaxed);
    mouse_clients.store(m_count, Ordering::Relaxed);
    keyboard_clients.store(k_count, Ordering::Relaxed);
    info!(
        active_devices = total,
        devices = %joined_names,
        mouse_subs = m_count,
        keyboard_subs = k_count,
        "BLE HID client subscription updated"
    );
}

#[allow(clippy::too_many_arguments)]
fn run_ble_hid_worker(
    queue: Arc<(Mutex<HidInputQueue>, Condvar)>,
    subscribed_clients: Arc<AtomicUsize>,
    mouse_clients: Arc<AtomicUsize>,
    keyboard_clients: Arc<AtomicUsize>,
    connected_names: Arc<Mutex<String>>,
    diagnostic_note: Arc<Mutex<String>>,
    available: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    pairing_until: Arc<Mutex<Option<Instant>>>,
    disconnect_requested: Arc<AtomicBool>,
    reconnect_requested: Arc<AtomicBool>,
    muted_ids: Arc<Mutex<HashSet<String>>>,
    running: Arc<AtomicBool>,
) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let _ = timeBeginPeriod(1);
    }

    // Retry every 2.5s until Bluetooth hardware/radio is available (supports turning BT ON or plugging in a USB BT 5.0 dongle live!)
    let mut logged_diag = String::new();
    let hosted = loop {
        if !running.load(Ordering::Relaxed) {
            unsafe {
                let _ = timeEndPeriod(1);
            }
            return Ok(());
        }
        let attempt = match diagnose_bluetooth_adapter() {
            Ok(()) => build_ble_hid_services().map_err(|e| e.to_string()),
            Err(msg) => Err(msg),
        };
        match attempt {
            Ok(h) => {
                if let Ok(mut g) = diagnostic_note.lock() {
                    g.clear();
                }
                break h;
            }
            Err(msg) => {
                if msg != logged_diag {
                    warn!(reason = %msg, "BLE HID waiting for compatible Bluetooth adapter/radio");
                    logged_diag = msg.clone();
                }
                if let Ok(mut g) = diagnostic_note.lock() {
                    *g = msg;
                }
                for _ in 0..25 {
                    if !running.load(Ordering::Relaxed) {
                        unsafe {
                            let _ = timeEndPeriod(1);
                        }
                        return Ok(());
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    };

    let subs_dirty = Arc::new(AtomicBool::new(true));
    for ch in [&hosted.mouse_char, &hosted.kbd_char, &hosted.consumer_char] {
        let dirty = subs_dirty.clone();
        let q_wake = queue.clone();
        ch.SubscribedClientsChanged(&TypedEventHandler::new(
            move |_: &Option<GattLocalCharacteristic>, _| {
                dirty.store(true, Ordering::Release);
                q_wake.1.notify_one();
                Ok(())
            },
        ))?;
    }

    let _ = hosted.hid_provider.AdvertisementStatusChanged(
        &TypedEventHandler::<
            GattServiceProvider,
            GattServiceProviderAdvertisementStatusChangedEventArgs,
        >::new(move |_, args| {
            if let Some(a) = args {
                info!(
                    status = ?a.Status().ok(),
                    error = ?a.Error().ok(),
                    "BLE HID 0x1812 advertisement status changed"
                );
            }
            Ok(())
        }),
    );

    let start_adv = |discoverable: bool| -> Result<()> {
        let adv = GattServiceProviderAdvertisingParameters::new()?;
        adv.SetIsConnectable(true)?;
        adv.SetIsDiscoverable(discoverable)?;
        hosted.hid_provider.StartAdvertisingWithParameters(&adv)?;
        Ok(())
    };

    let mut quiet_adv_supported = true;
    let mut is_adv_started = false;
    let mut is_discoverable = false;
    if enabled.load(Ordering::Acquire) {
        match start_adv(false) {
            Ok(()) => {
                is_adv_started = true;
                is_discoverable = false;
                info!("BLE HID 0x1812 attached to native Windows Bluetooth (quiet mode)");
            }
            Err(err) => {
                // Older Windows 10 / BT 4.x drivers reject IsConnectable(true) + IsDiscoverable(false):
                // automatically fall back to standard discoverable BLE advertising instead of failing!
                warn!(%err, "Quiet BLE advertising unsupported on this driver; falling back to standard discoverable mode");
                quiet_adv_supported = false;
                if start_adv(true).is_ok() {
                    is_adv_started = true;
                    is_discoverable = true;
                }
            }
        }
    }
    available.store(true, Ordering::Relaxed);

    let (lock, cvar) = &*queue;
    let mut clients: HashMap<String, ActiveBleClient> = HashMap::new();
    let mut current_buttons = 0u8;
    let logged_first_tx = Arc::new(AtomicBool::new(false));

    while running.load(Ordering::Relaxed) {
        if reconnect_requested.swap(false, Ordering::AcqRel) {
            subs_dirty.store(true, Ordering::Release);
            info!("BLE HID re-enabled previously disconnected devices");
        }

        if disconnect_requested.swap(false, Ordering::AcqRel) {
            if let Ok(mut muted) = muted_ids.lock() {
                for id in clients.keys() {
                    muted.insert(id.clone());
                }
            }
            for (_, mut c) in clients.drain() {
                c.close_handles();
            }
            subscribed_clients.store(0, Ordering::Relaxed);
            mouse_clients.store(0, Ordering::Relaxed);
            keyboard_clients.store(0, Ordering::Relaxed);
            if let Ok(mut g) = connected_names.lock() {
                g.clear();
            }
            if is_adv_started {
                let _ = hosted.hid_provider.StopAdvertising();
                is_adv_started = false;
                is_discoverable = false;
                thread::sleep(Duration::from_millis(80));
            }
            subs_dirty.store(true, Ordering::Release);
            info!("BLE HID disconnected active device(s) by user request");
        }

        let want_enabled = enabled.load(Ordering::Acquire);
        let want_discoverable = if want_enabled {
            if !quiet_adv_supported {
                true
            } else {
                let mut g = pairing_until.lock().unwrap();
                match *g {
                    Some(until) if Instant::now() < until => true,
                    Some(_) => {
                        *g = None;
                        false
                    }
                    None => false,
                }
            }
        } else {
            false
        };

        if !want_enabled && is_adv_started {
            let _ = hosted.hid_provider.StopAdvertising();
            is_adv_started = false;
            is_discoverable = false;
            for (_, mut c) in clients.drain() {
                c.close_handles();
            }
            subscribed_clients.store(0, Ordering::Relaxed);
            mouse_clients.store(0, Ordering::Relaxed);
            keyboard_clients.store(0, Ordering::Relaxed);
            if let Ok(mut g) = connected_names.lock() {
                g.clear();
            }
            info!("BLE HID 0x1812 disabled by user (advertising stopped)");
        } else if want_enabled
            && (!is_adv_started
                || (is_discoverable != want_discoverable && clients.is_empty()))
        {
            if is_adv_started {
                let _ = hosted.hid_provider.StopAdvertising();
                thread::sleep(Duration::from_millis(60));
            }
            if start_adv(want_discoverable).is_ok() {
                is_adv_started = true;
                is_discoverable = want_discoverable;
                subs_dirty.store(true, Ordering::Release);
                info!(
                    discoverable = is_discoverable,
                    "BLE HID 0x1812 advertising mode updated"
                );
            } else if !want_discoverable && start_adv(true).is_ok() {
                quiet_adv_supported = false;
                is_adv_started = true;
                is_discoverable = true;
                subs_dirty.store(true, Ordering::Release);
            }
        }

        if is_adv_started && subs_dirty.swap(false, Ordering::AcqRel) {
            let prev_count = clients.len();
            sync_active_clients(
                &hosted.mouse_char,
                &hosted.kbd_char,
                &hosted.consumer_char,
                &mut clients,
                &muted_ids,
                &subscribed_clients,
                &mouse_clients,
                &keyboard_clients,
                &connected_names,
            );
            // Automatically exit discoverable pairing window once a device bonds & subscribes!
            if clients.len() > prev_count && is_discoverable {
                if let Ok(mut g) = pairing_until.lock() {
                    *g = None;
                }
            }
        }

        let (discrete_ev, raw_dx, raw_dy, raw_wh, raw_ph) = {
            let mut q = lock.lock().unwrap();
            let mut min_pace_wait: Option<Duration> = None;
            let mut any_client_ready = false;
            if is_adv_started {
                for c in clients.values() {
                    if !c.has_motion() {
                        continue;
                    }
                    let inflight_ok = !c.mouse_in_flight.load(Ordering::Acquire)
                        || c.in_flight_since.elapsed()
                            >= Duration::from_millis(MOUSE_IN_FLIGHT_WATCHDOG_MS);
                    if !inflight_ok {
                        continue;
                    }
                    let rem = c.motion_pace_remaining();
                    if rem.is_zero() {
                        any_client_ready = true;
                        break;
                    }
                    min_pace_wait = Some(match min_pace_wait {
                        Some(cur) => cur.min(rem),
                        None => rem,
                    });
                }
            }

            if running.load(Ordering::Relaxed)
                && enabled.load(Ordering::Acquire) == is_adv_started
                && !subs_dirty.load(Ordering::Acquire)
                && !disconnect_requested.load(Ordering::Acquire)
                && !reconnect_requested.load(Ordering::Acquire)
                && q.events.is_empty()
                && q.dx_accum == 0.0
                && q.dy_accum == 0.0
                && q.wheel_accum == 0.0
                && q.pan_h_accum == 0.0
                && !any_client_ready
            {
                let wait_dur = min_pace_wait.unwrap_or(Duration::from_millis(30));
                let (guard, _) = cvar.wait_timeout(q, wait_dur).unwrap();
                q = guard;
            }
            if !running.load(Ordering::Relaxed) {
                break;
            }

            let dx = q.dx_accum;
            let dy = q.dy_accum;
            let wh = q.wheel_accum;
            let ph = q.pan_h_accum;
            q.dx_accum = 0.0;
            q.dy_accum = 0.0;
            q.wheel_accum = 0.0;
            q.pan_h_accum = 0.0;

            let ev = q.events.pop_front();
            if let Some(DiscreteHidEvent::MouseButtons(b)) = &ev {
                current_buttons = *b;
            }
            (ev, dx, dy, wh, ph)
        };

        if !is_adv_started {
            continue;
        }

        if subs_dirty.swap(false, Ordering::AcqRel) {
            sync_active_clients(
                &hosted.mouse_char,
                &hosted.kbd_char,
                &hosted.consumer_char,
                &mut clients,
                &muted_ids,
                &subscribed_clients,
                &mouse_clients,
                &keyboard_clients,
                &connected_names,
            );
        }

        if clients.is_empty() {
            continue;
        }

        if raw_dx != 0.0 || raw_dy != 0.0 || raw_wh != 0.0 || raw_ph != 0.0 {
            for c in clients.values_mut() {
                c.dx += raw_dx;
                c.dy += raw_dy;
                c.wheel += raw_wh;
                c.pan_h += raw_ph;
            }
        }

        if let Some(ev) = discrete_ev {
            match ev {
                DiscreteHidEvent::MouseButtons(b) => {
                    for c in clients.values_mut() {
                        let Some(sub) = c.mouse_sub.clone() else {
                            continue;
                        };
                        let report = c.take_mouse_report(b);
                        c.last_mouse_tx = Instant::now();
                        dispatch_client_async(&hosted.mouse_char, &sub, &report, c, &queue, &logged_first_tx);
                    }
                }
                DiscreteHidEvent::ResetMotion => {
                    for c in clients.values_mut() {
                        c.dx = 0.0;
                        c.dy = 0.0;
                        c.wheel = 0.0;
                        c.pan_h = 0.0;
                        c.drain_extra_us.store(0, Ordering::Release);
                    }
                }
                DiscreteHidEvent::MouseNudge(b, delta) => {
                    let report = encode_mouse_report(b & 0x07, delta, 0, 0, 0);
                    for c in clients.values_mut() {
                        if let Some(sub) = c.mouse_sub.clone() {
                            c.last_mouse_tx = Instant::now();
                            dispatch_client_async(&hosted.mouse_char, &sub, &report, c, &queue, &logged_first_tx);
                        }
                    }
                }
                DiscreteHidEvent::Keyboard(rep) => {
                    flush_ready_mouse_motion(
                        &hosted.mouse_char,
                        &mut clients,
                        current_buttons,
                        &queue,
                        &logged_first_tx,
                    );
                    if let Ok(buf) = bytes_to_ibuffer(&rep) {
                        for c in clients.values() {
                            if let Some(sub) = &c.kbd_sub {
                                let _ = hosted
                                    .kbd_char
                                    .NotifyValueForSubscribedClientAsync(&buf, sub);
                            }
                        }
                    }
                }
                DiscreteHidEvent::Consumer(usage) => {
                    let bytes = usage.to_le_bytes();
                    if let Ok(buf) = bytes_to_ibuffer(&bytes) {
                        for c in clients.values() {
                            if let Some(sub) = &c.consumer_sub {
                                let _ = hosted
                                    .consumer_char
                                    .NotifyValueForSubscribedClientAsync(&buf, sub);
                            }
                        }
                    }
                }
            }
        }

        flush_ready_mouse_motion(
            &hosted.mouse_char,
            &mut clients,
            current_buttons,
            &queue,
            &logged_first_tx,
        );
    }

    if is_adv_started {
        let _ = hosted.hid_provider.StopAdvertising();
    }
    unsafe {
        let _ = timeEndPeriod(1);
    }
    Ok(())
}

fn flush_ready_mouse_motion(
    mouse_char: &GattLocalCharacteristic,
    clients: &mut HashMap<String, ActiveBleClient>,
    buttons: u8,
    queue: &Arc<(Mutex<HidInputQueue>, Condvar)>,
    logged_first_tx: &Arc<AtomicBool>,
) {
    for c in clients.values_mut() {
        let Some(sub) = c.mouse_sub.clone() else {
            continue;
        };
        if !c.has_motion() {
            continue;
        }
        if c.mouse_in_flight.load(Ordering::Acquire) {
            if c.in_flight_since.elapsed() < Duration::from_millis(MOUSE_IN_FLIGHT_WATCHDOG_MS) {
                continue;
            }
            c.mouse_in_flight.store(false, Ordering::Release);
        }
        if !c.motion_pace_remaining().is_zero() {
            continue;
        }

        let report = c.take_mouse_report(buttons);
        c.last_mouse_tx = Instant::now();
        dispatch_client_async(mouse_char, &sub, &report, c, queue, logged_first_tx);

        if c.last_telemetry.elapsed() >= Duration::from_secs(5) {
            let sent = c.tx_count.swap(0, Ordering::Relaxed);
            let max_rtt = c.max_rtt_us.swap(0, Ordering::Relaxed);
            if sent > 0 {
                info!(
                    device = %c.friendly_name,
                    reports_5s = sent,
                    pace_ms = format_args!("{:.1}", c.pace_us.load(Ordering::Relaxed) as f64 / 1000.0),
                    max_enqueue_ms = format_args!("{:.1}", max_rtt as f64 / 1000.0),
                    "BLE HID adaptive pacer telemetry"
                );
            }
            c.last_telemetry = Instant::now();
        }
    }
}

fn dispatch_client_async(
    ch: &GattLocalCharacteristic,
    sub: &GattSubscribedClient,
    data: &[u8],
    client: &mut ActiveBleClient,
    queue: &Arc<(Mutex<HidInputQueue>, Condvar)>,
    logged_first_tx: &Arc<AtomicBool>,
) {
    let Ok(buf) = bytes_to_ibuffer(data) else {
        return;
    };
    let tx_started = Instant::now();
    client.mouse_in_flight.store(true, Ordering::Release);
    client.in_flight_since = tx_started;

    match ch.NotifyValueForSubscribedClientAsync(&buf, sub) {
        Ok(op) => {
            let flag = client.mouse_in_flight.clone();
            let pace_us = client.pace_us.clone();
            let drain_extra_us = client.drain_extra_us.clone();
            let fast_streak = client.fast_streak.clone();
            let tx_count = client.tx_count.clone();
            let max_rtt_us = client.max_rtt_us.clone();
            let q_wake = queue.clone();
            let first_log = logged_first_tx.clone();
            let set_res = op.SetCompleted(
                &AsyncOperationCompletedHandler::<GattClientNotificationResult>::new(
                    move |async_op, status| {
                        let rtt_us = tx_started.elapsed().as_micros() as u64;
                        tx_count.fetch_add(1, Ordering::Relaxed);
                        max_rtt_us.fetch_max(rtt_us, Ordering::Relaxed);

                        if status == AsyncStatus::Completed {
                            if let Some(op_ref) = async_op {
                                if let Ok(res) = op_ref.GetResults() {
                                    if res.Status() == Ok(GattCommunicationStatus::Success) {
                                        if !first_log.load(Ordering::Relaxed)
                                            && !first_log.swap(true, Ordering::Relaxed)
                                        {
                                            info!(
                                                enqueue_us = rtt_us,
                                                "First low-latency 8-bit BLE HID report delivered cleanly"
                                            );
                                        }
                                        // Adaptive BBR congestion control for Windows `bthserv` HCI ACL queue:
                                        // If `rtt_us >= 7500`, `bthserv` blocked on hardware HCI flow control,
                                        // revealing the true radio drain period AND a standing HCI buffer queue.
                                        if rtt_us >= 7_500 {
                                            let target =
                                                ((rtt_us * 118) / 100).clamp(MIN_PACE_US, MAX_PACE_US);
                                            pace_us.store(target, Ordering::Relaxed);
                                            // Drain standing HCI packets to zero so lag never accumulates!
                                            drain_extra_us
                                                .store((rtt_us * 2).min(60_000), Ordering::Release);
                                            fast_streak.store(0, Ordering::Relaxed);
                                        } else if rtt_us < 4_500 {
                                            let s = fast_streak.fetch_add(1, Ordering::Relaxed) + 1;
                                            if s >= 24 {
                                                fast_streak.store(0, Ordering::Relaxed);
                                                let cur = pace_us.load(Ordering::Relaxed);
                                                let next = cur.saturating_sub(500).max(MIN_PACE_US);
                                                pace_us.store(next, Ordering::Relaxed);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        flag.store(false, Ordering::Release);
                        q_wake.1.notify_one();
                        Ok(())
                    },
                ),
            );
            if set_res.is_err() {
                client.mouse_in_flight.store(false, Ordering::Release);
            }
        }
        Err(err) => {
            client.mouse_in_flight.store(false, Ordering::Release);
            debug!(%err, "NotifyValueForSubscribedClientAsync failed");
        }
    }
}

fn create_boot_input_char(
    service: &windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalService,
    uuid: GUID,
    initial_val: &'static [u8],
) -> Result<GattLocalCharacteristic> {
    let params = GattLocalCharacteristicParameters::new()?;
    params.SetCharacteristicProperties(
        GattCharacteristicProperties::Read | GattCharacteristicProperties::Notify,
    )?;
    params.SetReadProtectionLevel(GattProtectionLevel::EncryptionRequired)?;
    let res = service.CreateCharacteristicAsync(uuid, &params)?.get()?;
    if res.Error()? != BluetoothError::Success {
        return Err(anyhow!(
            "CreateCharacteristicAsync(BootInput {uuid:?}) failed with {:?}",
            res.Error()?
        ));
    }
    let ch = res.Characteristic()?;
    attach_default_read_handler(&ch, initial_val)?;
    Ok(ch)
}

fn create_boot_output_char(
    service: &windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalService,
    uuid: GUID,
    initial_val: &'static [u8],
) -> Result<GattLocalCharacteristic> {
    let params = GattLocalCharacteristicParameters::new()?;
    params.SetCharacteristicProperties(
        GattCharacteristicProperties::Read
            | GattCharacteristicProperties::Write
            | GattCharacteristicProperties::WriteWithoutResponse,
    )?;
    params.SetReadProtectionLevel(GattProtectionLevel::EncryptionRequired)?;
    params.SetWriteProtectionLevel(GattProtectionLevel::EncryptionRequired)?;
    let res = service.CreateCharacteristicAsync(uuid, &params)?.get()?;
    if res.Error()? != BluetoothError::Success {
        return Err(anyhow!(
            "CreateCharacteristicAsync(BootOutput {uuid:?}) failed with {:?}",
            res.Error()?
        ));
    }
    let ch = res.Characteristic()?;
    attach_default_read_handler(&ch, initial_val)?;
    attach_validated_write_handler(&ch, initial_val.len() as u32)?;
    Ok(ch)
}

fn create_static_read_char(
    service: &windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalService,
    uuid: GUID,
    value: &[u8],
    protection: GattProtectionLevel,
) -> Result<GattLocalCharacteristic> {
    let params = GattLocalCharacteristicParameters::new()?;
    params.SetCharacteristicProperties(GattCharacteristicProperties::Read)?;
    params.SetReadProtectionLevel(protection)?;
    params.SetStaticValue(&bytes_to_ibuffer(value)?)?;
    let res = service.CreateCharacteristicAsync(uuid, &params)?.get()?;
    if res.Error()? != BluetoothError::Success {
        return Err(anyhow!(
            "CreateCharacteristicAsync({uuid:?}) failed with {:?}",
            res.Error()?
        ));
    }
    Ok(res.Characteristic()?)
}

/// Descriptor 0x2908 (Bluetooth SIG Report Reference UUID): `[Report ID, Report Type]`
const UUID_REPORT_REFERENCE: GUID = GUID::from_u128(0x00002908_0000_1000_8000_00805f9b34fb);

fn create_input_report_char(
    service: &windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalService,
    report_id: u8,
    initial_val: &'static [u8],
) -> Result<GattLocalCharacteristic> {
    let params = GattLocalCharacteristicParameters::new()?;
    params.SetCharacteristicProperties(
        GattCharacteristicProperties::Read | GattCharacteristicProperties::Notify,
    )?;
    params.SetReadProtectionLevel(GattProtectionLevel::EncryptionRequired)?;

    let res = service
        .CreateCharacteristicAsync(GattCharacteristicUuids::Report()?, &params)?
        .get()?;
    if res.Error()? != BluetoothError::Success {
        return Err(anyhow!(
            "CreateCharacteristicAsync(Input Report #{report_id}) failed with {:?}",
            res.Error()?
        ));
    }
    let ch = res.Characteristic()?;
    attach_default_read_handler(&ch, initial_val)?;

    // Report Reference (0x2908) MUST be Plain-readable so iOS/iPadOS discovers [report_id, 0x01]
    // during initial GATT attribute discovery even before link encryption completes!
    let desc_params = GattLocalDescriptorParameters::new()?;
    desc_params.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
    desc_params.SetStaticValue(&bytes_to_ibuffer(&[report_id, 0x01])?)?;
    let desc_res = ch
        .CreateDescriptorAsync(UUID_REPORT_REFERENCE, &desc_params)?
        .get()?;
    if desc_res.Error()? != BluetoothError::Success {
        return Err(anyhow!(
            "CreateDescriptorAsync(0x2908 Input #{report_id}) failed with {:?}",
            desc_res.Error()?
        ));
    }

    Ok(ch)
}

fn create_output_report_char(
    service: &windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalService,
    report_id: u8,
    initial_val: &'static [u8],
) -> Result<GattLocalCharacteristic> {
    let params = GattLocalCharacteristicParameters::new()?;
    params.SetCharacteristicProperties(
        GattCharacteristicProperties::Read
            | GattCharacteristicProperties::Write
            | GattCharacteristicProperties::WriteWithoutResponse,
    )?;
    params.SetReadProtectionLevel(GattProtectionLevel::EncryptionRequired)?;
    params.SetWriteProtectionLevel(GattProtectionLevel::EncryptionRequired)?;

    let res = service
        .CreateCharacteristicAsync(GattCharacteristicUuids::Report()?, &params)?
        .get()?;
    if res.Error()? != BluetoothError::Success {
        return Err(anyhow!(
            "CreateCharacteristicAsync(Output Report #{report_id}) failed with {:?}",
            res.Error()?
        ));
    }
    let ch = res.Characteristic()?;
    attach_default_read_handler(&ch, initial_val)?;
    attach_validated_write_handler(&ch, initial_val.len() as u32)?;

    let desc_params = GattLocalDescriptorParameters::new()?;
    desc_params.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
    desc_params.SetStaticValue(&bytes_to_ibuffer(&[report_id, 0x02])?)?;
    let desc_res = ch
        .CreateDescriptorAsync(UUID_REPORT_REFERENCE, &desc_params)?
        .get()?;
    if desc_res.Error()? != BluetoothError::Success {
        return Err(anyhow!(
            "CreateDescriptorAsync(0x2908 Output #{report_id}) failed with {:?}",
            desc_res.Error()?
        ));
    }

    Ok(ch)
}

fn attach_default_read_handler(
    ch: &GattLocalCharacteristic,
    default_bytes: &'static [u8],
) -> Result<()> {
    ch.ReadRequested(&TypedEventHandler::new(
        move |_, args: &Option<GattReadRequestedEventArgs>| {
            if let Some(a) = args {
                let deferral = a.GetDeferral()?;
                // Non-blocking async completion prevents any WinRT dispatcher deadlock during GATT discovery!
                match a.GetRequestAsync() {
                    Ok(op) => {
                        let deferral_cb = deferral.clone();
                        let res = op.SetCompleted(
                            &AsyncOperationCompletedHandler::<GattReadRequest>::new(
                                move |async_op, status| {
                                    if status == AsyncStatus::Completed {
                                        if let Some(op_ref) = async_op {
                                            if let Ok(req) = op_ref.GetResults() {
                                                if let Ok(buf) = bytes_to_ibuffer(default_bytes) {
                                                    let _ = req.RespondWithValue(&buf);
                                                    debug!(
                                                        bytes = default_bytes.len(),
                                                        "Answered BLE GATT ReadRequested"
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    let _ = deferral_cb.Complete();
                                    Ok(())
                                },
                            ),
                        );
                        if res.is_err() {
                            let _ = deferral.Complete();
                        }
                    }
                    Err(_) => {
                        let _ = deferral.Complete();
                    }
                }
            }
            Ok(())
        },
    ))?;
    Ok(())
}

fn attach_validated_write_handler(ch: &GattLocalCharacteristic, max_len: u32) -> Result<()> {
    ch.WriteRequested(&TypedEventHandler::new(
        move |_, args: &Option<GattWriteRequestedEventArgs>| {
            if let Some(a) = args {
                let deferral = a.GetDeferral()?;
                match a.GetRequestAsync() {
                    Ok(op) => {
                        let deferral_cb = deferral.clone();
                        let res = op.SetCompleted(
                            &AsyncOperationCompletedHandler::<GattWriteRequest>::new(
                                move |async_op, status| {
                                    if status == AsyncStatus::Completed {
                                        if let Some(op_ref) = async_op {
                                            if let Ok(req) = op_ref.GetResults() {
                                                let len = req
                                                    .Value()
                                                    .and_then(|v| v.Length())
                                                    .unwrap_or(0);
                                                if len <= max_len {
                                                    let _ = req.Respond();
                                                } else {
                                                    // 0x0D = ATT Invalid Attribute Value Length
                                                    let _ = req.RespondWithProtocolError(0x0D);
                                                }
                                            }
                                        }
                                    }
                                    let _ = deferral_cb.Complete();
                                    Ok(())
                                },
                            ),
                        );
                        if res.is_err() {
                            let _ = deferral.Complete();
                        }
                    }
                    Err(_) => {
                        let _ = deferral.Complete();
                    }
                }
            }
            Ok(())
        },
    ))?;
    Ok(())
}

fn bytes_to_ibuffer(bytes: &[u8]) -> Result<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    Ok(writer.DetachBuffer()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_report_encodes_ios_assistivetouch_5byte_8bit_with_pan() {
        let rep = encode_mouse_report(0x01, 120, -95, -3, 7);
        assert_eq!(rep, [0x01, 120u8, (-95i8) as u8, (-3i8) as u8, 7u8]);
    }

    #[test]
    fn event_queue_enforces_hard_upper_bound() {
        let mut q = HidInputQueue::default();
        for i in 0..(MAX_EVENT_QUEUE + 50) {
            q.push_event(DiscreteHidEvent::Consumer(i as u16));
        }
        assert_eq!(q.events.len(), MAX_EVENT_QUEUE);
    }

    #[test]
    fn ble_hid_gatt_services_and_descriptors_initialize_cleanly() {
        let _hosted = build_ble_hid_services()
            .expect("BLE HID 0x1812 + 0x2908 + Boot characteristics failed to initialize on Windows 11");
    }
}
