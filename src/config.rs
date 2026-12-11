use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Target display resolution presets advertised to iPad/iPhone via AirPlay `/info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionPreset {
    /// 1920 x 1080 (Full HD)
    Fhd1080p,
    /// 2560 x 1440 (QHD)
    Qhd1440p,
    /// 2420 x 1668 (Native iPad Pro M4 11-inch)
    IpadProM4Native,
    /// 3840 x 2160 (4K UHD)
    Uhd4k,
}

impl ResolutionPreset {
    pub const ALL: [ResolutionPreset; 4] = [
        ResolutionPreset::Fhd1080p,
        ResolutionPreset::Qhd1440p,
        ResolutionPreset::IpadProM4Native,
        ResolutionPreset::Uhd4k,
    ];

    pub fn dimensions(self) -> (u32, u32) {
        match self {
            ResolutionPreset::Fhd1080p => (1920, 1080),
            ResolutionPreset::Qhd1440p => (2560, 1440),
            ResolutionPreset::IpadProM4Native => (2420, 1668),
            ResolutionPreset::Uhd4k => (3840, 2160),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ResolutionPreset::Fhd1080p => "1920 × 1080 (1080p)",
            ResolutionPreset::Qhd1440p => "2560 × 1440 (1440p)",
            ResolutionPreset::IpadProM4Native => "2420 × 1668 (iPad Pro M4)",
            ResolutionPreset::Uhd4k => "3840 × 2160 (4K UHD)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// Name shown in iPad/iPhone Control Center -> Screen Mirroring
    pub device_name: String,
    /// Target resolution advertised in `/info`
    pub resolution: ResolutionPreset,
    /// Target max frame rate (60 recommended for AirPlay Mirroring)
    pub max_fps: u32,
    /// Enable/disable audio playback (can be toggled live)
    pub audio_enabled: bool,
    /// Output volume (0.0 ..= 1.0)
    pub audio_volume: f32,
    /// Keep mirroring window always on top
    pub always_on_top: bool,
    /// Show mini latency/FPS stats overlay
    pub show_stats: bool,
    /// RTSP / AirPlay control TCP port
    pub rtsp_port: u16,
    /// Simulated MAC address (6 bytes hex, e.g. "AA:BB:CC:DD:EE:FF") persisted so iPad remembers receiver
    pub hw_address: String,
    /// Contrast-Adaptive Sharpening strength (0.0 = off, 0.45 = crisp text/line-art, 1.0 = max)
    #[serde(default = "default_sharpness")]
    pub sharpness: f32,
    /// Use Full-Range (0..255) BT.709 color (Apple AirPlay Mirroring default; prevents crushed blacks & clipped white text)
    #[serde(default = "default_full_range")]
    pub full_color_range: bool,
    /// BLE HID relative mouse sensitivity multiplier (0.3 ..= 3.0)
    #[serde(default = "default_mouse_sensitivity")]
    pub mouse_sensitivity: f32,
    /// Invert scroll wheel direction to match iPadOS/iOS natural touch scrolling
    #[serde(default = "default_natural_scroll")]
    pub natural_scroll: bool,
    /// Show the detached floating action bar on the right side of the iPhone/iPad frame (`Ctrl+B` toggles)
    #[serde(default = "default_show_sidebar")]
    pub show_sidebar: bool,
    /// Floating device frame zoom scale (0.60 ..= 1.40)
    #[serde(default = "default_window_scale")]
    pub window_scale: f32,
    /// Enable/disable BLE HID 0x1812 peripheral service (security kill-switch)
    #[serde(default = "default_ble_hid_enabled")]
    pub ble_hid_enabled: bool,
    /// Map Windows Ctrl to Apple Command (⌘) for familiar Ctrl+C/V/A/Z shortcuts on iPadOS/iOS
    #[serde(default = "default_map_ctrl_to_cmd")]
    pub map_ctrl_to_cmd: bool,
    /// BLE HID scroll wheel / touchpad pan sensitivity multiplier (0.3 ..= 3.0)
    #[serde(default = "default_scroll_sensitivity")]
    pub scroll_sensitivity: f32,
}

fn default_sharpness() -> f32 {
    0.45
}

fn default_full_range() -> bool {
    true
}

fn default_mouse_sensitivity() -> f32 {
    1.25
}

fn default_natural_scroll() -> bool {
    true
}

fn default_show_sidebar() -> bool {
    true
}

fn default_window_scale() -> f32 {
    1.0
}

fn default_ble_hid_enabled() -> bool {
    true
}

fn default_map_ctrl_to_cmd() -> bool {
    true
}

fn default_scroll_sensitivity() -> f32 {
    1.0
}

impl Default for AppConfig {
    fn default() -> Self {
        let host = std::env::var("COMPUTERNAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Windows".to_string());
        Self {
            device_name: format!("AirPlay ({host})"),
            resolution: ResolutionPreset::IpadProM4Native,
            max_fps: 60,
            audio_enabled: true,
            audio_volume: 1.0,
            always_on_top: false,
            show_stats: true,
            rtsp_port: 7000,
            hw_address: generate_local_mac(),
            sharpness: default_sharpness(),
            full_color_range: default_full_range(),
            mouse_sensitivity: default_mouse_sensitivity(),
            natural_scroll: default_natural_scroll(),
            show_sidebar: default_show_sidebar(),
            window_scale: default_window_scale(),
            ble_hid_enabled: default_ble_hid_enabled(),
            map_ctrl_to_cmd: default_map_ctrl_to_cmd(),
            scroll_sensitivity: default_scroll_sensitivity(),
        }
    }
}

impl AppConfig {
    /// Returns `%LOCALAPPDATA%\AirPlayMirroring` (creating it if needed) so the installed app
    /// works cleanly from `Program Files` or Start Menu without write-permission errors.
    pub fn app_data_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join("AirPlayMirroring");
        let _ = fs::create_dir_all(&dir);
        dir
    }

    pub fn default_path() -> PathBuf {
        let target = Self::app_data_dir().join("config.toml");
        // Seamlessly migrate local dev `config.toml` on first launch if `target` doesn't exist yet
        if !target.exists() {
            let local_dev = Path::new("config.toml");
            if local_dev.exists() {
                let _ = fs::copy(local_dev, &target);
            }
        }
        target
    }

    pub fn load_or_default(path: &Path) -> Self {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(cfg) = toml::from_str::<AppConfig>(&content) {
                return cfg;
            }
        }
        let cfg = Self::default();
        let _ = cfg.save(path);
        cfg
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let serialized = toml::to_string_pretty(self)?;
        fs::write(path, serialized)?;
        Ok(())
    }

    /// Returns MAC address without colons (e.g. "AABBCCDDEEFF") for RAOP service prefix.
    pub fn hw_address_compact(&self) -> String {
        self.hw_address.replace(':', "").to_uppercase()
    }

    /// Unique per-machine AirPlay persistent UUID derived from `hw_address` so a desktop PC
    /// and a laptop on the same Wi-Fi never collide in iOS/iPadOS Screen Mirroring.
    pub fn persistent_id(&self) -> String {
        let hex = self.hw_address_compact().to_lowercase();
        let tail = if hex.len() >= 12 {
            &hex[..12]
        } else {
            "25dd4a43d536"
        };
        format!("2e388006-13ba-4041-9a67-{tail}")
    }
}

/// Generates a deterministic-looking locally administered unicast MAC address.
fn generate_local_mac() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    // Set locally administered bit (0x02), clear multicast bit (0x01)
    bytes[0] = (bytes[0] & 0xFE) | 0x02;
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_presets_return_expected_dimensions() {
        assert_eq!(ResolutionPreset::IpadProM4Native.dimensions(), (2420, 1668));
        assert_eq!(ResolutionPreset::Uhd4k.dimensions(), (3840, 2160));
    }

    #[test]
    fn config_roundtrips_toml() {
        let cfg = AppConfig::default();
        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(cfg.device_name, parsed.device_name);
        assert_eq!(cfg.resolution, parsed.resolution);
        assert_eq!(cfg.hw_address, parsed.hw_address);
        assert_eq!(parsed.hw_address_compact().len(), 12);
    }
}
