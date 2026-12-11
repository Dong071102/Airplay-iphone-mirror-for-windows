use crate::protocol::rtsp::{configure_tcp_keepalive, StreamKeys};
use aes::Aes128;
use anyhow::{bail, Result};
use ctr::cipher::{KeyIvInit, StreamCipher};
use sha2::{Digest, Sha512};
use std::sync::mpsc::SyncSender;
use tokio::io::{AsyncReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{debug, info, warn};

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum VideoCodec {
    H264,
    Hevc,
}

/// Decrypted, Annex-B formatted video payload tagged with monotonic `session_id`
/// so multi-device switches never interleave or tear down the newer device's decoder.
#[derive(Debug)]
pub enum VideoPacket {
    Config {
        session_id: u64,
        codec: VideoCodec,
        annex_b: Vec<u8>,
        width: u32,
        height: u32,
    },
    Frame {
        session_id: u64,
        annex_b: Vec<u8>,
        pts_100ns: i64,
        width: u32,
        height: u32,
        is_idr: bool,
    },
    Disconnected {
        session_id: u64,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct AirPlayVideoHeader {
    pub payload_size: usize,
    /// `hdr[4]`: `0x00` = encrypted video frame, `0x01` = unencrypted SPS/PPS, `0x02` = heartbeat, `0x05` = report.
    pub packet_type: u8,
    /// `hdr[5]`: `0x10` = IDR keyframe flag on `packet_type == 0x00`.
    pub frame_flags: u8,
    /// `hdr[6]`: `0x16`/`0x1e` = active SPS/PPS, `0x56`/`0x5e` = device screen entering sleep/standby!
    pub option_lo: u8,
    pub ntp_timestamp: u64,
    pub width_source: u32,
    pub height_source: u32,
}

impl AirPlayVideoHeader {
    pub fn parse(hdr: &[u8; 128]) -> Self {
        let payload_size = u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize;
        let packet_type = hdr[4];
        let frame_flags = hdr[5];
        let option_lo = hdr[6];
        let ntp_timestamp = u64::from_le_bytes(hdr[8..16].try_into().unwrap());

        // NOTE: Only `packet_type == 0x01` (SPS/PPS config) carries valid display dimensions in `hdr[16..64]`!
        let (width_source, height_source) = if packet_type == 0x01 {
            let w0 = f32::from_le_bytes(hdr[16..20].try_into().unwrap()).round() as u32;
            let h0 = f32::from_le_bytes(hdr[20..24].try_into().unwrap()).round() as u32;
            if w0 > 0 && h0 > 0 {
                (w0, h0)
            } else {
                let w1 = f32::from_le_bytes(hdr[56..60].try_into().unwrap()).round() as u32;
                let h1 = f32::from_le_bytes(hdr[60..64].try_into().unwrap()).round() as u32;
                (w1, h1)
            }
        } else {
            (0, 0)
        };

        Self {
            payload_size,
            packet_type,
            frame_flags,
            option_lo,
            ntp_timestamp,
            width_source,
            height_source,
        }
    }
}

pub fn derive_video_stream_cipher(keys: &StreamKeys) -> ([u8; 16], [u8; 16]) {
    let mut h_eaes = Sha512::new();
    h_eaes.update(keys.aes_key);
    h_eaes.update(keys.ecdh_secret);
    let eaes_hash = h_eaes.finalize();
    let eaes_key = &eaes_hash[0..16];

    let key_salt = format!("AirPlayStreamKey{}", keys.stream_connection_id);
    let mut h_key = Sha512::new();
    h_key.update(key_salt.as_bytes());
    h_key.update(eaes_key);
    let key_hash = h_key.finalize();

    let iv_salt = format!("AirPlayStreamIV{}", keys.stream_connection_id);
    let mut h_iv = Sha512::new();
    h_iv.update(iv_salt.as_bytes());
    h_iv.update(eaes_key);
    let iv_hash = h_iv.finalize();

    let mut key = [0u8; 16];
    let mut iv = [0u8; 16];
    key.copy_from_slice(&key_hash[0..16]);
    iv.copy_from_slice(&iv_hash[0..16]);
    (key, iv)
}

pub async fn run_video_receiver(
    session_id: u64,
    listener: TcpListener,
    keys: StreamKeys,
    tx: SyncSender<VideoPacket>,
    mut active_session_rx: watch::Receiver<u64>,
) {
    let accept_res = tokio::select! {
        res = listener.accept() => res,
        _ = wait_until_superseded(&mut active_session_rx, session_id) => {
            return;
        }
    };
    let Ok((raw_stream, peer)) = accept_res else {
        let _ = tx.send(VideoPacket::Disconnected { session_id });
        return;
    };
    let _ = raw_stream.set_nodelay(true);
    configure_tcp_keepalive(&raw_stream);
    let mut stream = BufReader::with_capacity(256 * 1024, raw_stream);

    info!(
        session_id,
        %peer,
        stream_id = keys.stream_connection_id,
        "Video mirroring TCP stream connected"
    );

    let (aes_key, aes_iv) = derive_video_stream_cipher(&keys);
    let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());

    let mut hdr_buf = [0u8; 128];
    let mut payload_buf = Vec::with_capacity(256 * 1024);
    let mut first_ntp: Option<u64> = None;
    let mut current_w = 0u32;
    let mut current_h = 0u32;
    let mut cached_sps_pps: Option<Vec<u8>> = None;
    let mut need_prepend_config = false;
    let mut logged_first_frame = false;

    loop {
        let hdr_read = tokio::select! {
            res = stream.read_exact(&mut hdr_buf) => res,
            _ = wait_until_superseded(&mut active_session_rx, session_id) => {
                info!(session_id, "Preempting video TCP stream because a newer device connected");
                break;
            }
        };
        if let Err(err) = hdr_read {
            debug!(session_id, %err, "Video stream header read ended");
            break;
        }

        let hdr = AirPlayVideoHeader::parse(&hdr_buf);
        if hdr.payload_size > 16 * 1024 * 1024 {
            warn!(session_id, size = hdr.payload_size, "Rejecting abnormally large video packet");
            break;
        }

        payload_buf.resize(hdr.payload_size, 0);
        if hdr.payload_size > 0 {
            if let Err(err) = stream.read_exact(&mut payload_buf).await {
                debug!(session_id, %err, "Video stream payload read ended");
                break;
            }
        }

        match hdr.packet_type {
            // Unencrypted Codec Config (AVCDecoderConfigurationRecord)
            0x01 => {
                if hdr.width_source > 0 && hdr.height_source > 0 {
                    current_w = hdr.width_source;
                    current_h = hdr.height_source;
                }
                // `0x56` / `0x5E` means the iPad/iPhone screen just locked / entered sleep standby!
                // Do NOT tear down or recreate the NVDEC decoder on sleep — simply cache SPS/PPS
                // and wait for the wake-up `0x16` + IDR keyframe!
                if hdr.option_lo == 0x56 || hdr.option_lo == 0x5E {
                    if let Ok(annex_b) = parse_avcc_to_annex_b(&payload_buf) {
                        cached_sps_pps = Some(annex_b);
                    }
                    need_prepend_config = true;
                    info!(session_id, "Device screen entered sleep/standby (holding last frame)");
                    continue;
                }

                match parse_avcc_to_annex_b(&payload_buf) {
                    Ok(annex_b) => {
                        info!(
                            session_id,
                            width = current_w,
                            height = current_h,
                            option = format_args!("0x{:02X}", hdr.option_lo),
                            config_bytes = annex_b.len(),
                            "Received H.264 SPS/PPS codec configuration"
                        );
                        cached_sps_pps = Some(annex_b.clone());
                        need_prepend_config = true;
                        let _ = tx.send(VideoPacket::Config {
                            session_id,
                            codec: VideoCodec::H264,
                            annex_b,
                            width: current_w,
                            height: current_h,
                        });
                    }
                    Err(err) => warn!(session_id, %err, "Failed to parse video codec config packet"),
                }
            }
            // Encrypted Video Frame (`hdr[5] == 0x10` IDR keyframe, `0x00` P-frame)
            0x00 => {
                // Always advance the continuous AES-128-CTR stream cipher by exact payload_buf length!
                cipher.apply_keystream(&mut payload_buf);

                let Some((nal_annex_b, has_idr_nal)) = avcc_nalus_to_validated_annex_b(&payload_buf)
                else {
                    warn!(
                        session_id,
                        raw_len = payload_buf.len(),
                        "Skipping invalid/corrupted H.264 NALU packet"
                    );
                    continue;
                };

                let is_idr = hdr.frame_flags == 0x10 || has_idr_nal;
                if !logged_first_frame {
                    logged_first_frame = true;
                    let preview_len = payload_buf.len().min(12);
                    info!(
                        session_id,
                        raw_len = payload_buf.len(),
                        annex_b_len = nal_annex_b.len(),
                        is_idr,
                        raw_head = %hex::encode(&payload_buf[..preview_len]),
                        "First decrypted video frame received"
                    );
                }

                let mut annex_b = if need_prepend_config || is_idr {
                    need_prepend_config = false;
                    if let Some(cfg_bytes) = &cached_sps_pps {
                        let mut combined =
                            Vec::with_capacity(cfg_bytes.len() + nal_annex_b.len() + 6);
                        combined.extend_from_slice(cfg_bytes);
                        combined.extend_from_slice(&nal_annex_b);
                        combined
                    } else {
                        nal_annex_b
                    }
                } else {
                    nal_annex_b
                };

                // Append H.264 Access Unit Delimiter (00 00 00 01 09 F0) so Windows Media Foundation MFT
                // flushes single static wake-up IDR frames immediately with 0-frame buffering!
                annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x09, 0xF0]);

                let base = *first_ntp.get_or_insert(hdr.ntp_timestamp);
                let delta_ntp = hdr.ntp_timestamp.saturating_sub(base);
                let pts_100ns = ((delta_ntp as u128 * 10_000_000) >> 32) as i64;

                if tx
                    .send(VideoPacket::Frame {
                        session_id,
                        annex_b,
                        pts_100ns,
                        width: current_w,
                        height: current_h,
                        is_idr,
                    })
                    .is_err()
                {
                    break;
                }
            }
            0x02 | 0x05 => {
                // Heartbeat / streaming report
            }
            other => {
                debug!(session_id, packet_type = other, size = hdr.payload_size, "Ignoring AirPlay video packet type");
            }
        }
    }

    let _ = tx.send(VideoPacket::Disconnected { session_id });
    info!(session_id, "Video mirroring TCP stream closed");
}

async fn wait_until_superseded(rx: &mut watch::Receiver<u64>, my_session: u64) {
    loop {
        if *rx.borrow_and_update() > my_session {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// Converts an ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` into Annex-B SPS + PPS NAL units.
pub fn parse_avcc_to_annex_b(avcc: &[u8]) -> Result<Vec<u8>> {
    if avcc.len() < 7 {
        bail!("AVCC record too short: {} bytes", avcc.len());
    }
    let mut out = Vec::with_capacity(avcc.len() + 16);
    let num_sps = (avcc[5] & 0x1F) as usize;
    let mut pos = 6;

    for _ in 0..num_sps {
        if pos + 2 > avcc.len() {
            bail!("Truncated SPS length in AVCC");
        }
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if pos + len > avcc.len() {
            bail!("Truncated SPS data in AVCC");
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&avcc[pos..pos + len]);
        pos += len;
    }

    if pos >= avcc.len() {
        return Ok(out);
    }
    let num_pps = avcc[pos] as usize;
    pos += 1;

    for _ in 0..num_pps {
        if pos + 2 > avcc.len() {
            bail!("Truncated PPS length in AVCC");
        }
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if pos + len > avcc.len() {
            bail!("Truncated PPS data in AVCC");
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&avcc[pos..pos + len]);
        pos += len;
    }

    Ok(out)
}

/// Validates and converts 4-byte big-endian length-prefixed AVCC NAL units into Annex-B (`00 00 00 01`),
/// returning `(annex_b_bytes, contains_idr_slice)`. Rejects malformed/corrupted packets (`None`).
pub fn avcc_nalus_to_validated_annex_b(data: &[u8]) -> Option<(Vec<u8>, bool)> {
    if data.len() < 5 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() + 8);
    let mut pos = 0;
    let mut has_idr = false;

    while pos < data.len() {
        if pos + 4 > data.len() {
            return None;
        }
        let len =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if len == 0 || pos + len > data.len() {
            return None;
        }
        let nal_hdr = data[pos];
        // H.264 `forbidden_zero_bit` (bit 7) MUST be 0
        if (nal_hdr & 0x80) != 0 {
            return None;
        }
        let nal_type = nal_hdr & 0x1F;
        if nal_type == 5 {
            has_idr = true;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[pos..pos + len]);
        pos += len;
    }

    if out.is_empty() {
        None
    } else {
        Some((out, has_idr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avcc_config_converts_to_annex_b() {
        let avcc = [
            0x01, 0x42, 0x00, 0x1F, 0xFF, 0xE1, 0x00, 0x03, 0x67, 0x42, 0x00, 0x01, 0x00, 0x02,
            0x68, 0xCE,
        ];
        let annex_b = parse_avcc_to_annex_b(&avcc).unwrap();
        assert_eq!(
            annex_b,
            vec![0, 0, 0, 1, 0x67, 0x42, 0x00, 0, 0, 0, 1, 0x68, 0xCE]
        );
    }

    #[test]
    fn avcc_frame_nalus_convert_and_detect_idr() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&3u32.to_be_bytes());
        frame.extend_from_slice(&[0x65, 0x88, 0x84]); // NAL type 5 = IDR
        frame.extend_from_slice(&2u32.to_be_bytes());
        frame.extend_from_slice(&[0x41, 0x9A]); // NAL type 1 = non-IDR
        let (annex_b, has_idr) = avcc_nalus_to_validated_annex_b(&frame).unwrap();
        assert!(has_idr);
        assert_eq!(
            annex_b,
            vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0, 0, 0, 1, 0x41, 0x9A]
        );
    }
}
