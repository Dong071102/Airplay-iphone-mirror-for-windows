use anyhow::Result;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

/// Seconds between 1900-01-01 (NTP epoch) and 1970-01-01 (Unix epoch).
const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;

/// Returns current time in 64-bit NTP timestamp format (32-bit seconds, 32-bit fraction).
pub fn now_ntp() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs().wrapping_add(NTP_EPOCH_OFFSET);
    let frac = ((dur.subsec_nanos() as u64) << 32) / 1_000_000_000;
    (secs << 32) | (frac & 0xFFFF_FFFF)
}

/// Spawns a UDP NTP timing responder on an ephemeral port and returns `(local_port, JoinHandle)`.
pub async fn spawn_timing_server() -> Result<(u16, JoinHandle<()>)> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    let local_port = socket.local_addr()?.port();
    debug!(port = local_port, "Started AirPlay NTP timing server");

    let handle = tokio::spawn(async move {
        let mut buf = [0u8; 64];
        loop {
            let Ok((len, peer)) = socket.recv_from(&mut buf).await else {
                break;
            };
            if len < 32 {
                continue;
            }
            // NTP Timing Request has payload type 0xD2 (0x80, 0xD2, ...)
            if buf[1] == 0xD2 {
                let recv_ts = now_ntp();
                let mut resp = [0u8; 32];
                resp[0] = 0x80;
                resp[1] = 0xD3; // Timing Response
                resp[2..4].copy_from_slice(&buf[2..4]); // sequence number
                // Reference timestamp = 0
                // Originate timestamp = client's transmit timestamp (bytes 24..32)
                resp[8..16].copy_from_slice(&buf[24..32]);
                // Receive timestamp
                resp[16..24].copy_from_slice(&recv_ts.to_be_bytes());
                // Transmit timestamp
                let tx_ts = now_ntp();
                resp[24..32].copy_from_slice(&tx_ts.to_be_bytes());

                if let Err(err) = socket.send_to(&resp, peer).await {
                    warn!(%err, "Failed to send NTP timing response");
                }
            }
        }
    });

    Ok((local_port, handle))
}
