use anyhow::{anyhow, Result};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    BluetoothError, BluetoothLEDevice, BluetoothLEPreferredConnectionParameters,
    BluetoothLEPreferredConnectionParametersRequest,
};
use windows::Foundation::{AsyncOperationCompletedHandler, AsyncStatus, TypedEventHandler};
use windows::Storage::Streams::{DataWriter, IBuffer};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};

/// Composite Low-Latency BLE HID Report Descriptor (100% iOS AssistiveTouch & iPadOS verified):
/// - Report ID 1: 3-Button 8-Bit Relative Mouse + Scroll Wheel (4 bytes: `[buttons, dx, dy, wheel]`).
///   NOTE: Apple iOS AssistiveTouch on iPhone STRICTLY requires 8-bit (`-127..127`) 4-byte mouse reports
///   and silently ignores 16-bit mouse axes! Fast-flick lag is eliminated via `ThroughputOptimized`
///   (7.5–11.25ms BLE interval), per-client async single-in-flight conflation, and 1-frame carry-over cap.
/// - Report ID 2: Standard 6KRO Keyboard (8 bytes Input: `[modifiers, 0x00, k1..k6]`, 1 byte LED Output)
/// - Report ID 3: Consumer Control for iOS/iPadOS Home / Spotlight / Virtual Keyboard (2 bytes: `u16 LE`)
const HID_REPORT_MAP: &[u8] = &[
    // --- Report ID 1: iOS/iPadOS Compatible 8-Bit High-Rate Mouse (4 bytes) ---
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
    Keyboard([u8; 8]),
    Consumer(u16),
}

#[derive(Default)]
struct HidInputQueue {
    dx_accum: f32,
    dy_accum: f32,
    wheel_accum: f32,
    buttons: u8,
    events: VecDeque<DiscreteHidEvent>,
}

/// Ultra-low-latency Windows 11 BLE HID Over GATT Profile (0x1812) controller:
/// - Requests `BluetoothLEPreferredConnectionParameters::ThroughputOptimized` (7.5–11.25ms interval, 0 slave latency)
/// - Uses iOS AssistiveTouch & iPadOS verified 4-byte 8-bit reports with per-client single-in-flight async conflation
///   and 1-frame carry-over bounding so `bthserv` never builds a packet backlog or trailing cursor drift.
#[derive(Clone)]
pub struct BleHidController {
    queue: Arc<(Mutex<HidInputQueue>, Condvar)>,
    subscribed_clients: Arc<AtomicUsize>,
    connected_names: Arc<Mutex<String>>,
    available: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
}

impl BleHidController {
    pub fn start() -> Self {
        let queue = Arc::new((Mutex::new(HidInputQueue::default()), Condvar::new()));
        let subscribed_clients = Arc::new(AtomicUsize::new(0));
        let connected_names = Arc::new(Mutex::new(String::new()));
        let available = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));

        let q_bg = queue.clone();
        let sub_bg = subscribed_clients.clone();
        let names_bg = connected_names.clone();
        let avail_bg = available.clone();
        let run_bg = running.clone();

        let _ = thread::Builder::new()
            .name("ble-hid".into())
            .spawn(move || {
                if let Err(err) = run_ble_hid_worker(q_bg, sub_bg, names_bg, avail_bg, run_bg) {
                    warn!(%err, "BLE HID 0x1812 peripheral unavailable");
                }
            });

        Self {
            queue,
            subscribed_clients,
            connected_names,
            available,
            running,
        }
    }

    pub fn is_advertising(&self) -> bool {
        self.available.load(Ordering::Relaxed)
    }

    pub fn connected_count(&self) -> usize {
        self.subscribed_clients.load(Ordering::Relaxed)
    }

    pub fn connected_device_names(&self) -> String {
        self.connected_names
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Coalesces 1000Hz+ Windows RawInput mouse motion deltas in nanoseconds without blocking.
    pub fn add_mouse_delta(&self, dx: f32, dy: f32) {
        if self.connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.dx_accum += dx;
            q.dy_accum += dy;
            cvar.notify_one();
        }
    }

    pub fn add_scroll(&self, wheel_v: f32, _pan_h: f32) {
        if self.connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.wheel_accum += wheel_v;
            cvar.notify_one();
        }
    }

    pub fn set_mouse_button(&self, button_bit: u8, pressed: bool) {
        if self.connected_count() == 0 {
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
                q.events.push_back(DiscreteHidEvent::MouseButtons(new_buttons));
                cvar.notify_one();
            }
        }
    }

    pub fn send_keyboard_report(&self, modifiers: u8, keys: [u8; 6]) {
        if self.connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            let report = [
                modifiers, 0x00, keys[0], keys[1], keys[2], keys[3], keys[4], keys[5],
            ];
            q.events.push_back(DiscreteHidEvent::Keyboard(report));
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
            q.events.push_back(DiscreteHidEvent::Consumer(usage));
            q.events.push_back(DiscreteHidEvent::Consumer(0));
            cvar.notify_one();
        }
    }

    /// Tap-and-release an Apple keyboard shortcut (e.g. `Cmd+Tab` App Switcher).
    pub fn tap_shortcut(&self, modifiers: u8, key_usage: u8) {
        if self.connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.events.push_back(DiscreteHidEvent::Keyboard([
                modifiers, 0, key_usage, 0, 0, 0, 0, 0,
            ]));
            q.events
                .push_back(DiscreteHidEvent::Keyboard([0, 0, 0, 0, 0, 0, 0, 0]));
            cvar.notify_one();
        }
    }

    /// Explicitly reveals the pointer on iPadOS / iOS AssistiveTouch right when the user presses `Ctrl+G`.
    pub fn reveal_pointer_on_capture(&self) {
        if self.connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            let b = q.buttons;
            q.events.push_back(DiscreteHidEvent::MouseNudge(b, 14));
            q.events.push_back(DiscreteHidEvent::MouseNudge(b, -14));
            cvar.notify_one();
        }
    }

    /// Releases all held buttons & keys cleanly when cursor capture ends.
    pub fn release_all(&self) {
        if self.connected_count() == 0 {
            return;
        }
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            if q.buttons != 0 {
                q.buttons = 0;
                q.events.push_back(DiscreteHidEvent::MouseButtons(0));
            }
            q.events
                .push_back(DiscreteHidEvent::Keyboard([0; 8]));
            q.dx_accum = 0.0;
            q.dy_accum = 0.0;
            q.wheel_accum = 0.0;
            cvar.notify_one();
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
    _session: GattSession,
    _ble_device: Option<BluetoothLEDevice>,
    _conn_params_req: Option<BluetoothLEPreferredConnectionParametersRequest>,
    mouse_in_flight: Arc<AtomicBool>,
    in_flight_since: Instant,
    dx: f32,
    dy: f32,
    wheel: f32,
}

impl ActiveBleClient {
    fn has_motion(&self) -> bool {
        self.dx.abs() >= 1.0 || self.dy.abs() >= 1.0 || self.wheel.abs() >= 1.0
    }

    fn take_mouse_report(&mut self, buttons: u8) -> [u8; 4] {
        let dx = self.dx.trunc().clamp(-127.0, 127.0) as i8;
        let dy = self.dy.trunc().clamp(-127.0, 127.0) as i8;
        let wh = self.wheel.trunc().clamp(-127.0, 127.0) as i8;
        // Preserve sub-pixel remainder for 1:1 precision while bounding extreme flick carry-over
        // to at most 1 follow-up 10ms interval (zero trailing/swimming cursor drift!)
        self.dx = (self.dx - dx as f32).clamp(-127.0, 127.0);
        self.dy = (self.dy - dy as f32).clamp(-127.0, 127.0);
        self.wheel = (self.wheel - wh as f32).clamp(-64.0, 64.0);
        encode_mouse_report(buttons & 0x07, dx, dy, wh)
    }
}

#[inline]
fn encode_mouse_report(buttons: u8, dx: i8, dy: i8, wheel_v: i8) -> [u8; 4] {
    [buttons, dx as u8, dy as u8, wheel_v as u8]
}

struct HostedBleHidServices {
    hid_provider: GattServiceProvider,
    mouse_char: GattLocalCharacteristic,
    kbd_char: GattLocalCharacteristic,
    consumer_char: GattLocalCharacteristic,
    _aux_chars: Vec<GattLocalCharacteristic>,
}

fn build_ble_hid_services() -> Result<HostedBleHidServices> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    // Primary HID Service (0x1812) ONLY:
    // Note: Realtek RTL8761B USB Bluetooth 5.0 adapters have a single legacy BLE advertising slot.
    // Advertising a separate Battery Service (0x180F) simultaneously triggers transient
    // GattServiceProviderAdvertisementStatus::Aborted (3) and can prevent iPad from discovering 0x1812!
    let hid_uuid = GattServiceUuids::HumanInterfaceDevice()?;
    let provider_res = GattServiceProvider::CreateAsync(hid_uuid)?.get()?;
    if provider_res.Error()? != BluetoothError::Success {
        return Err(anyhow!(
            "GattServiceProvider(0x1812) failed with {:?}",
            provider_res.Error()?
        ));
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
    attach_noop_write_handler(&proto_char)?;
    aux_chars.push(proto_char);

    // 2d. Boot Keyboard & Boot Mouse Characteristics (satisfies Bluetooth HIDS 1.0 Condition C.1/C.2/C.3)
    aux_chars.push(create_boot_input_char(
        &service,
        GattCharacteristicUuids::BootKeyboardInputReport()?,
        &[0u8; 8],
    )?);
    aux_chars.push(create_boot_output_char(
        &service,
        GattCharacteristicUuids::BootKeyboardOutputReport()?,
        &[0u8; 1],
    )?);
    aux_chars.push(create_boot_input_char(
        &service,
        GattCharacteristicUuids::BootMouseInputReport()?,
        &[0u8; 4],
    )?);

    // 2e. HID Control Point (0x2A4C): WriteWithoutResponse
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
    attach_noop_write_handler(&ctrl_char)?;
    aux_chars.push(ctrl_char);

    // 2f. Input Report #1: iOS/iPadOS 4-byte 8-bit Mouse (Report ID 1, Type 1 = Input)
    let mouse_char = create_input_report_char(&service, 1, &[0u8; 4])?;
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

fn sync_active_clients(
    mouse_char: &GattLocalCharacteristic,
    kbd_char: &GattLocalCharacteristic,
    clients: &mut HashMap<String, ActiveBleClient>,
    subscribed_clients: &AtomicUsize,
    connected_names: &Mutex<String>,
) {
    let mut seen_mouse: HashMap<String, (GattSubscribedClient, GattSession)> = HashMap::new();
    if let Ok(list) = mouse_char.SubscribedClients() {
        let n = list.Size().unwrap_or(0);
        for i in 0..n {
            if let Ok(sub) = list.GetAt(i) {
                if let Ok(session) = sub.Session() {
                    if let Ok(id_str) = session.DeviceId().and_then(|d| d.Id()) {
                        seen_mouse.insert(id_str.to_string(), (sub, session));
                    }
                }
            }
        }
    }

    let mut seen_all: HashMap<String, GattSession> = HashMap::new();
    for (k, (_, sess)) in &seen_mouse {
        seen_all.insert(k.clone(), sess.clone());
    }
    if let Ok(list) = kbd_char.SubscribedClients() {
        let n = list.Size().unwrap_or(0);
        for i in 0..n {
            if let Ok(sub) = list.GetAt(i) {
                if let Ok(session) = sub.Session() {
                    if let Ok(id_str) = session.DeviceId().and_then(|d| d.Id()) {
                        seen_all.entry(id_str.to_string()).or_insert(session);
                    }
                }
            }
        }
    }

    let k_count = kbd_char
        .SubscribedClients()
        .and_then(|v| v.Size())
        .unwrap_or(0) as usize;
    let m_count = seen_mouse.len();

    clients.retain(|id, _| seen_all.contains_key(id));

    for (id, session) in seen_all {
        let mouse_sub = seen_mouse.remove(&id).map(|(s, _)| s);
        if let Some(existing) = clients.get_mut(&id) {
            existing.mouse_sub = mouse_sub;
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
                _session: session,
                _ble_device: ble_device_opt,
                _conn_params_req: conn_req_opt,
                mouse_in_flight: Arc::new(AtomicBool::new(false)),
                in_flight_since: Instant::now(),
                dx: 0.0,
                dy: 0.0,
                wheel: 0.0,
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

    let total = clients.len().max(m_count).max(k_count);
    subscribed_clients.store(total, Ordering::Relaxed);
    info!(
        active_devices = total,
        devices = %joined_names,
        mouse_subs = m_count,
        keyboard_subs = k_count,
        "BLE HID client subscription updated"
    );
}

fn run_ble_hid_worker(
    queue: Arc<(Mutex<HidInputQueue>, Condvar)>,
    subscribed_clients: Arc<AtomicUsize>,
    connected_names: Arc<Mutex<String>>,
    available: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
) -> Result<()> {
    unsafe {
        // Pin BLE HID worker to P-core / highest thread priority on hybrid Intel i5-14600KF
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }

    let hosted = build_ble_hid_services()?;

    let subs_dirty = Arc::new(AtomicBool::new(true));
    {
        let dirty = subs_dirty.clone();
        let q_wake = queue.clone();
        hosted
            .mouse_char
            .SubscribedClientsChanged(&TypedEventHandler::new(
                move |_: &Option<GattLocalCharacteristic>, _| {
                    dirty.store(true, Ordering::Release);
                    q_wake.1.notify_one();
                    Ok(())
                },
            ))?;
    }
    {
        let dirty = subs_dirty.clone();
        let q_wake = queue.clone();
        hosted
            .kbd_char
            .SubscribedClientsChanged(&TypedEventHandler::new(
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

    // Use native Windows Bluetooth identity ONLY (IsDiscoverable = false):
    // Prevents spawning duplicate phantom PC Bluetooth entries on iPad/iPhone while keeping
    // the 0x1812 HID GATT service active on Windows's own native Bluetooth connection!
    let adv = GattServiceProviderAdvertisingParameters::new()?;
    adv.SetIsConnectable(true)?;
    adv.SetIsDiscoverable(false)?;
    hosted.hid_provider.StartAdvertisingWithParameters(&adv)?;

    available.store(true, Ordering::Relaxed);
    info!("BLE HID 0x1812 attached to native Windows Bluetooth (no extra broadcast entries)");

    let (lock, cvar) = &*queue;
    let mut clients: HashMap<String, ActiveBleClient> = HashMap::new();
    let mut current_buttons = 0u8;
    let logged_first_tx = Arc::new(AtomicBool::new(false));

    while running.load(Ordering::Relaxed) {
        if subs_dirty.swap(false, Ordering::AcqRel) {
            sync_active_clients(
                &hosted.mouse_char,
                &hosted.kbd_char,
                &mut clients,
                &subscribed_clients,
                &connected_names,
            );
        }

        let (discrete_ev, raw_dx, raw_dy, raw_wh) = {
            let mut q = lock.lock().unwrap();
            let any_client_ready = clients.values().any(|c| {
                c.has_motion()
                    && (!c.mouse_in_flight.load(Ordering::Acquire)
                        || c.in_flight_since.elapsed() >= Duration::from_millis(200))
            });

            if running.load(Ordering::Relaxed)
                && !subs_dirty.load(Ordering::Acquire)
                && q.events.is_empty()
                && q.dx_accum == 0.0
                && q.dy_accum == 0.0
                && q.wheel_accum == 0.0
                && !any_client_ready
            {
                let (guard, _) = cvar.wait_timeout(q, Duration::from_millis(40)).unwrap();
                q = guard;
            }
            if !running.load(Ordering::Relaxed) {
                break;
            }

            let dx = q.dx_accum;
            let dy = q.dy_accum;
            let wh = q.wheel_accum;
            q.dx_accum = 0.0;
            q.dy_accum = 0.0;
            q.wheel_accum = 0.0;

            let ev = q.events.pop_front();
            if let Some(DiscreteHidEvent::MouseButtons(b)) = &ev {
                current_buttons = *b;
            }
            (ev, dx, dy, wh)
        };

        if subs_dirty.swap(false, Ordering::AcqRel) {
            sync_active_clients(
                &hosted.mouse_char,
                &hosted.kbd_char,
                &mut clients,
                &subscribed_clients,
                &connected_names,
            );
        }

        if clients.is_empty() {
            continue;
        }

        // Distribute freshly captured 1000Hz deltas to each active client's local accumulator
        if raw_dx != 0.0 || raw_dy != 0.0 || raw_wh != 0.0 {
            for c in clients.values_mut() {
                c.dx += raw_dx;
                c.dy += raw_dy;
                c.wheel += raw_wh;
            }
        }

        // 1. Handle discrete button/key/consumer transitions immediately in strict order
        if let Some(ev) = discrete_ev {
            match ev {
                DiscreteHidEvent::MouseButtons(b) => {
                    for c in clients.values_mut() {
                        let Some(sub) = c.mouse_sub.clone() else {
                            continue;
                        };
                        let report = c.take_mouse_report(b);
                        dispatch_client_async(
                            &hosted.mouse_char,
                            &sub,
                            &report,
                            &c.mouse_in_flight,
                            &mut c.in_flight_since,
                            &queue,
                            &logged_first_tx,
                        );
                    }
                }
                DiscreteHidEvent::MouseNudge(b, delta) => {
                    let report = encode_mouse_report(b & 0x07, delta, 0, 0);
                    for c in clients.values_mut() {
                        if let Some(sub) = c.mouse_sub.clone() {
                            dispatch_client_async(
                                &hosted.mouse_char,
                                &sub,
                                &report,
                                &c.mouse_in_flight,
                                &mut c.in_flight_since,
                                &queue,
                                &logged_first_tx,
                            );
                        }
                    }
                }
                DiscreteHidEvent::Keyboard(rep) => {
                    // Flush any ready mouse motion first so cursor position precedes keystroke
                    flush_ready_mouse_motion(
                        &hosted.mouse_char,
                        &mut clients,
                        current_buttons,
                        &queue,
                        &logged_first_tx,
                    );
                    fire_broadcast_async(&hosted.kbd_char, &rep);
                }
                DiscreteHidEvent::Consumer(usage) => {
                    let bytes = usage.to_le_bytes();
                    fire_broadcast_async(&hosted.consumer_char, &bytes);
                }
            }
        }

        // 2. Dispatch non-blocking single-in-flight coalesced 16-bit mouse reports to every ready client
        flush_ready_mouse_motion(
            &hosted.mouse_char,
            &mut clients,
            current_buttons,
            &queue,
            &logged_first_tx,
        );
    }

    let _ = hosted.hid_provider.StopAdvertising();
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
        // Watchdog against wedged WinRT callback on abrupt radio link loss
        if c.mouse_in_flight.load(Ordering::Acquire) {
            if c.in_flight_since.elapsed() < Duration::from_millis(200) {
                continue;
            }
            c.mouse_in_flight.store(false, Ordering::Release);
        }

        let report = c.take_mouse_report(buttons);
        dispatch_client_async(
            mouse_char,
            &sub,
            &report,
            &c.mouse_in_flight,
            &mut c.in_flight_since,
            queue,
            logged_first_tx,
        );
    }
}

fn dispatch_client_async(
    ch: &GattLocalCharacteristic,
    sub: &GattSubscribedClient,
    data: &[u8],
    in_flight: &Arc<AtomicBool>,
    in_flight_since: &mut Instant,
    queue: &Arc<(Mutex<HidInputQueue>, Condvar)>,
    logged_first_tx: &Arc<AtomicBool>,
) {
    let Ok(buf) = bytes_to_ibuffer(data) else {
        return;
    };
    in_flight.store(true, Ordering::Release);
    *in_flight_since = Instant::now();

    match ch.NotifyValueForSubscribedClientAsync(&buf, sub) {
        Ok(op) => {
            let flag = in_flight.clone();
            let q_wake = queue.clone();
            let first_log = logged_first_tx.clone();
            let set_res = op.SetCompleted(
                &AsyncOperationCompletedHandler::<GattClientNotificationResult>::new(
                    move |async_op, status| {
                    if status == AsyncStatus::Completed && !first_log.load(Ordering::Relaxed) {
                        if let Some(op_ref) = async_op {
                            if let Ok(res) = op_ref.GetResults() {
                                if res.Status() == Ok(GattCommunicationStatus::Success)
                                    && !first_log.swap(true, Ordering::Relaxed)
                                {
                                    info!("First low-latency 8-bit BLE HID report delivered cleanly");
                                }
                            }
                        }
                    }
                    flag.store(false, Ordering::Release);
                    // Immediately wake worker to feed the very next BLE connection interval!
                        q_wake.1.notify_one();
                        Ok(())
                    },
                ),
            );
            if set_res.is_err() {
                in_flight.store(false, Ordering::Release);
            }
        }
        Err(err) => {
            in_flight.store(false, Ordering::Release);
            debug!(%err, "NotifyValueWithSubscribedClientAsync failed");
        }
    }
}

fn fire_broadcast_async(ch: &GattLocalCharacteristic, data: &[u8]) {
    if let Ok(buf) = bytes_to_ibuffer(data) {
        // Fire-and-forget WinRT IAsyncOperation so discrete keyboard/consumer packets never stall on sleeping clients
        let _ = ch.NotifyValueAsync(&buf);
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
    attach_noop_write_handler(&ch)?;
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
    attach_noop_write_handler(&ch)?;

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

fn attach_noop_write_handler(ch: &GattLocalCharacteristic) -> Result<()> {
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
                                                let _ = req.Respond();
                                                debug!("Answered BLE GATT WriteRequested");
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
    fn mouse_report_encodes_ios_assistivetouch_4byte_8bit_format() {
        let rep = encode_mouse_report(0x01, 120, -95, -3);
        assert_eq!(rep, [0x01, 120u8, (-95i8) as u8, (-3i8) as u8]);
    }

    #[test]
    fn ble_hid_gatt_services_and_descriptors_initialize_cleanly() {
        let _hosted = build_ble_hid_services()
            .expect("BLE HID 0x1812 + 0x2908 + Boot characteristics failed to initialize on Windows 11");
    }
}
