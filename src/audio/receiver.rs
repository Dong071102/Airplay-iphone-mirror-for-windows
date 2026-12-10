use crate::audio::output::WasapiAudioPlayer;
use crate::protocol::rtsp::StreamKeys;
use aes::Aes128;
use cbc::cipher::{BlockDecryptMut, KeyIvInit};
use sha2::{Digest, Sha512};
use std::sync::Arc;
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

type Aes128CbcDec = cbc::Decryptor<Aes128>;

/// Derives the 16-byte AirPlay audio AES-128-CBC key: `SHA512(aes_key || ecdh_secret)[0..16]`.
pub fn derive_audio_aes_key(keys: &StreamKeys) -> [u8; 16] {
    let mut h = Sha512::new();
    h.update(keys.aes_key);
    h.update(keys.ecdh_secret);
    let digest = h.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[0..16]);
    out
}

/// Decrypts an AirPlay RTP audio payload in-place using AES-128-CBC (no padding; tail < 16 bytes untouched).
pub fn decrypt_rtp_audio_in_place(key: &[u8; 16], iv: &[u8; 16], payload: &mut [u8]) {
    let full_blocks_len = payload.len() & !0x0F;
    if full_blocks_len == 0 {
        return;
    }
    let mut dec = Aes128CbcDec::new(key.into(), iv.into());
    for chunk in payload[..full_blocks_len].chunks_exact_mut(16) {
        dec.decrypt_block_mut(chunk.into());
    }
}

/// Receives RTP audio packets (type 96), deduplicates redundant sequence numbers,
/// decrypts AES-128-CBC in-place, and decodes AAC-ELD / LPCM into the WASAPI player.
pub async fn run_audio_receiver(
    socket: UdpSocket,
    ct: u64,
    _spf: u64,
    keys: StreamKeys,
    player: Arc<WasapiAudioPlayer>,
) {
    let local_port = socket.local_addr().map(|a| a.port()).unwrap_or(0);
    let aes_key = derive_audio_aes_key(&keys);
    let aes_iv = keys.aes_iv;
    info!(port = local_port, ct, "AirPlay Audio UDP RTP receiver listening");

    let mut aac_decoder = AacEldDecoder::new(ct);
    let mut pcm_i16 = vec![0i16; 4096 * 2];
    let mut buf = [0u8; 4096];
    let mut last_seq: Option<u16> = None;
    let mut logged_first_audio = false;

    loop {
        let Ok((len, _peer)) = socket.recv_from(&mut buf).await else {
            break;
        };
        if len <= 12 {
            continue;
        }

        // RTP payload type is in byte 1 (masked 0x7F):
        // - 96 (0x60): normal RTP audio packet (12-byte RTP header)
        // - 86 (0x56): retransmitted RTP audio packet (4-byte resend header + 12-byte RTP header)
        let pt = buf[1] & 0x7F;
        let rtp_offset = match pt {
            96 => 0,
            86 if len > 16 => 4,
            _ => continue,
        };

        let rtp_pkt = &mut buf[rtp_offset..len];
        if rtp_pkt.len() <= 12 {
            continue;
        }

        let seq = u16::from_be_bytes([rtp_pkt[2], rtp_pkt[3]]);
        if let Some(prev) = last_seq {
            let diff = seq.wrapping_sub(prev) as i16;
            // Drop duplicate or old out-of-order redundant packets (AirPlay AudioRedundant)
            if diff <= 0 && diff > -200 {
                continue;
            }
        }
        last_seq = Some(seq);

        let payload = &mut rtp_pkt[12..];
        // Skip AirPlay's 4-byte unencrypted pre-sync marker [0x00, 0x68, 0x34, 0x00]
        if payload == [0x00, 0x68, 0x34, 0x00] {
            continue;
        }

        decrypt_rtp_audio_in_place(&aes_key, &aes_iv, payload);

        if ct == 1 {
            // Uncompressed 44.1kHz S16BE/LE PCM
            pcm_i16.clear();
            for b in payload.chunks_exact(2) {
                pcm_i16.push(i16::from_be_bytes([b[0], b[1]]));
            }
            player.push_stereo_i16_44100(&pcm_i16);
            continue;
        }

        if let Some(dec) = aac_decoder.as_mut() {
            if let Some((decoded_samples, sr, ch)) = dec.decode(payload, &mut pcm_i16) {
                if !logged_first_audio {
                    logged_first_audio = true;
                    info!(
                        first_byte = format_args!("0x{:02X}", payload[0]),
                        packet_bytes = payload.len(),
                        sample_rate = sr,
                        channels = ch,
                        samples = decoded_samples,
                        "First real AAC audio frame decoded cleanly"
                    );
                }
                player.push_stereo_i16_44100(&pcm_i16[..decoded_samples]);
            }
        } else {
            debug!(bytes = payload.len(), ct, "Audio packet skipped (unsupported codec ct)");
        }
    }
}

struct AacEldDecoder {
    handle: fdk_aac_sys::HANDLE_AACDECODER,
}

unsafe impl Send for AacEldDecoder {}

impl AacEldDecoder {
    fn new(ct: u64) -> Option<Self> {
        unsafe {
            let handle = fdk_aac_sys::aacDecoder_Open(fdk_aac_sys::TRANSPORT_TYPE_TT_MP4_RAW, 1);
            if handle.is_null() {
                warn!("aacDecoder_Open(TT_MP4_RAW) failed");
                return None;
            }
            // ct == 4: AAC-LC 44.1kHz/2ch (ASC 0x12 0x10)
            // ct == 8 (default Screen Mirroring): AAC-ELD 44.1kHz/2ch/480 (ASC 0xF8 0xE8 0x50 0x00)
            let asc: &[u8] = if ct == 4 {
                &[0x12, 0x10]
            } else {
                &[0xF8, 0xE8, 0x50, 0x00]
            };
            let mut ptr = asc.as_ptr() as *mut u8;
            let len = asc.len() as u32;
            let err = fdk_aac_sys::aacDecoder_ConfigRaw(handle, &mut ptr, &len);
            if err != fdk_aac_sys::AAC_DECODER_ERROR_AAC_DEC_OK {
                warn!(err, ct, "aacDecoder_ConfigRaw failed");
                fdk_aac_sys::aacDecoder_Close(handle);
                return None;
            }
            // Force stereo interleaved output and disable dynamic range heavy limiting
            let _ = fdk_aac_sys::aacDecoder_SetParam(
                handle,
                fdk_aac_sys::AACDEC_PARAM_AAC_PCM_MIN_OUTPUT_CHANNELS,
                2,
            );
            let _ = fdk_aac_sys::aacDecoder_SetParam(
                handle,
                fdk_aac_sys::AACDEC_PARAM_AAC_PCM_MAX_OUTPUT_CHANNELS,
                2,
            );
            info!(ct, "Initialized FDK-AAC decoder (TT_MP4_RAW)");
            Some(Self { handle })
        }
    }

    fn decode(&mut self, payload: &[u8], out_i16: &mut [i16]) -> Option<(usize, i32, i32)> {
        unsafe {
            let mut in_ptr = payload.as_ptr() as *mut u8;
            let in_len = payload.len() as u32;
            let mut valid = in_len;
            let fill_err =
                fdk_aac_sys::aacDecoder_Fill(self.handle, &mut in_ptr, &in_len, &mut valid);
            if fill_err != fdk_aac_sys::AAC_DECODER_ERROR_AAC_DEC_OK {
                return None;
            }
            let dec_err = fdk_aac_sys::aacDecoder_DecodeFrame(
                self.handle,
                out_i16.as_mut_ptr(),
                out_i16.len() as i32,
                0,
            );
            if dec_err != fdk_aac_sys::AAC_DECODER_ERROR_AAC_DEC_OK {
                // Flush stale bits if a corrupted frame occurred
                let _ = fdk_aac_sys::aacDecoder_DecodeFrame(
                    self.handle,
                    out_i16.as_mut_ptr(),
                    out_i16.len() as i32,
                    fdk_aac_sys::AACDEC_FLUSH as u32,
                );
                return None;
            }
            let info_ptr = fdk_aac_sys::aacDecoder_GetStreamInfo(self.handle);
            if info_ptr.is_null() {
                return None;
            }
            let info = &*info_ptr;
            let samples = (info.frameSize.max(0) as usize) * (info.numChannels.max(0) as usize);
            Some((
                samples.min(out_i16.len()),
                info.sampleRate,
                info.numChannels,
            ))
        }
    }
}

impl Drop for AacEldDecoder {
    fn drop(&mut self) {
        unsafe {
            fdk_aac_sys::aacDecoder_Close(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_cbc_matches_nist_sp800_38a_multiblock_vector() {
        let key = hex::decode("2b7e151628aed2a6abf7158809cf4f3c")
            .unwrap()
            .try_into()
            .unwrap();
        let iv = hex::decode("000102030405060708090a0b0c0d0e0f")
            .unwrap()
            .try_into()
            .unwrap();
        let mut buf = hex::decode(
            "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2aabbcc",
        )
        .unwrap();
        decrypt_rtp_audio_in_place(&key, &iv, &mut buf);
        let expected_pt =
            hex::decode("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51aabbcc")
                .unwrap();
        assert_eq!(buf, expected_pt);
    }
}
