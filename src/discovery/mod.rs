use crate::config::AppConfig;
use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use tracing::info;

/// Standard AirPlay Screen Mirroring feature flags (legacy transient pairing + video + audio + screen + rotation).
pub const AIRPLAY_FEATURES_LO: u32 = 0x5A7F_FEE6;
pub const AIRPLAY_FEATURES_STR: &str = "0x5A7FFEE6,0x0";
pub const AIRPLAY_SRCVERS: &str = "220.68";
pub const AIRPLAY_MODEL: &str = "AppleTV3,2";

pub struct AirPlayDiscovery {
    daemon: ServiceDaemon,
    airplay_fullname: String,
    raop_fullname: String,
}

impl AirPlayDiscovery {
    /// Registers `_airplay._tcp.local.` and `_raop._tcp.local.` on all local network interfaces.
    pub fn start(cfg: &AppConfig, ed25519_pk: &[u8; 32]) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let (airplay_fullname, raop_fullname) = register_services(&daemon, cfg, ed25519_pk)?;
        info!(
            device = %cfg.device_name,
            port = cfg.rtsp_port,
            mac = %cfg.hw_address,
            "mDNS AirPlay & RAOP services advertised"
        );
        Ok(Self {
            daemon,
            airplay_fullname,
            raop_fullname,
        })
    }

    /// Re-registers mDNS services when the user changes device name or port in Settings.
    pub fn update(&mut self, cfg: &AppConfig, ed25519_pk: &[u8; 32]) -> Result<()> {
        let _ = self.daemon.unregister(&self.airplay_fullname);
        let _ = self.daemon.unregister(&self.raop_fullname);
        let (airplay_fullname, raop_fullname) = register_services(&self.daemon, cfg, ed25519_pk)?;
        self.airplay_fullname = airplay_fullname;
        self.raop_fullname = raop_fullname;
        info!(device = %cfg.device_name, "mDNS services updated");
        Ok(())
    }
}

impl Drop for AirPlayDiscovery {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.airplay_fullname);
        let _ = self.daemon.unregister(&self.raop_fullname);
        let _ = self.daemon.shutdown();
    }
}

fn register_services(
    daemon: &ServiceDaemon,
    cfg: &AppConfig,
    ed25519_pk: &[u8; 32],
) -> Result<(String, String)> {
    let pk_hex = hex::encode(ed25519_pk);
    let host_name = format!("{}.local.", cfg.hw_address_compact());
    let pi = cfg.persistent_id();

    // 1. _airplay._tcp.local.
    let airplay_props = [
        ("deviceid", cfg.hw_address.as_str()),
        ("features", AIRPLAY_FEATURES_STR),
        ("flags", "0x44"),
        ("model", AIRPLAY_MODEL),
        ("pi", pi.as_str()),
        ("pk", pk_hex.as_str()),
        ("srcvers", AIRPLAY_SRCVERS),
        ("vv", "2"),
    ];
    let airplay_info = ServiceInfo::new(
        "_airplay._tcp.local.",
        &cfg.device_name,
        &host_name,
        "",
        cfg.rtsp_port,
        &airplay_props[..],
    )?
    .enable_addr_auto();
    let airplay_fullname = airplay_info.get_fullname().to_string();
    daemon.register(airplay_info)?;

    // 2. _raop._tcp.local. (instance name format: "<MAC_NO_COLONS>@<DeviceName>")
    let raop_instance = format!("{}@{}", cfg.hw_address_compact(), cfg.device_name);
    let raop_props = [
        ("ch", "2"),
        ("cn", "0,1,2,3"),
        ("da", "true"),
        ("et", "0,3,5"),
        ("ft", AIRPLAY_FEATURES_STR),
        ("md", "0,1,2"),
        ("am", AIRPLAY_MODEL),
        ("pk", pk_hex.as_str()),
        ("sf", "0x4"),
        ("sr", "44100"),
        ("ss", "16"),
        ("sv", "false"),
        ("tp", "UDP"),
        ("txtvers", "1"),
        ("vn", "65537"),
        ("vs", AIRPLAY_SRCVERS),
        ("vv", "2"),
    ];
    let raop_info = ServiceInfo::new(
        "_raop._tcp.local.",
        &raop_instance,
        &host_name,
        "",
        cfg.rtsp_port,
        &raop_props[..],
    )?
    .enable_addr_auto();
    let raop_fullname = raop_info.get_fullname().to_string();
    daemon.register(raop_info)?;

    Ok((airplay_fullname, raop_fullname))
}

/// Encodes DNS-SD TXT key=value pairs in wire format (1-byte length prefix per entry)
/// for the `txtAirPlay` field in `GET /info`.
pub fn build_airplay_txt_bytes(cfg: &AppConfig, ed25519_pk: &[u8; 32]) -> Vec<u8> {
    let pk_hex = hex::encode(ed25519_pk);
    let pi = cfg.persistent_id();
    let pairs = [
        ("deviceid", cfg.hw_address.as_str()),
        ("features", AIRPLAY_FEATURES_STR),
        ("flags", "0x44"),
        ("model", AIRPLAY_MODEL),
        ("pi", pi.as_str()),
        ("pk", pk_hex.as_str()),
        ("srcvers", AIRPLAY_SRCVERS),
        ("vv", "2"),
    ];
    encode_dns_txt(&pairs)
}

/// Encodes DNS-SD TXT wire bytes for `txtRAOP` in `GET /info`.
pub fn build_raop_txt_bytes(ed25519_pk: &[u8; 32]) -> Vec<u8> {
    let pk_hex = hex::encode(ed25519_pk);
    let pairs = [
        ("ch", "2"),
        ("cn", "0,1,2,3"),
        ("da", "true"),
        ("et", "0,3,5"),
        ("ft", AIRPLAY_FEATURES_STR),
        ("md", "0,1,2"),
        ("am", AIRPLAY_MODEL),
        ("pk", pk_hex.as_str()),
        ("sf", "0x4"),
        ("sr", "44100"),
        ("ss", "16"),
        ("sv", "false"),
        ("tp", "UDP"),
        ("txtvers", "1"),
        ("vn", "65537"),
        ("vs", AIRPLAY_SRCVERS),
        ("vv", "2"),
    ];
    encode_dns_txt(&pairs)
}

fn encode_dns_txt(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    for (k, v) in pairs {
        let entry = format!("{k}={v}");
        if entry.len() <= 255 {
            out.push(entry.len() as u8);
            out.extend_from_slice(entry.as_bytes());
        }
    }
    out
}
