use aes::Aes128;
use anyhow::{bail, Result};
use ctr::cipher::{KeyIvInit, StreamCipher};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use sha2::{Digest, Sha512};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret as X25519Secret};

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

/// Handles AirPlay Screen Mirroring `POST /pair-setup` and `POST /pair-verify`.
pub struct PairingState {
    ed_signing: SigningKey,
    shared_secret: Option<[u8; 32]>,
    client_curve_pk: Option<[u8; 32]>,
    server_curve_pk: Option<[u8; 32]>,
    client_ed_pk: Option<[u8; 32]>,
    verified: bool,
}

impl PairingState {
    pub fn new() -> Self {
        Self::with_signing_key(SigningKey::generate(&mut OsRng))
    }

    pub fn with_signing_key(ed_signing: SigningKey) -> Self {
        Self {
            ed_signing,
            shared_secret: None,
            client_curve_pk: None,
            server_curve_pk: None,
            client_ed_pk: None,
            verified: false,
        }
    }

    /// 32-byte Ed25519 public key advertised as `pk` in mDNS TXT records and `/pair-setup`.
    pub fn ed25519_public_bytes(&self) -> [u8; 32] {
        self.ed_signing.verifying_key().to_bytes()
    }

    /// 32-byte Curve25519 ECDH shared secret (used to derive stream decryption keys).
    pub fn shared_secret(&self) -> Option<[u8; 32]> {
        self.shared_secret
    }

    pub fn is_verified(&self) -> bool {
        self.verified
    }

    /// `POST /pair-setup` (transient mirroring): returns our 32-byte Ed25519 public key.
    pub fn handle_pair_setup(&self) -> [u8; 32] {
        self.ed25519_public_bytes()
    }

    /// `POST /pair-verify`:
    /// - Flag `0x01` (68 bytes): `[0x01, 0x00, 0x00, 0x00] || client_curve_pk(32) || client_ed_pk(32)`
    ///   Returns 96 bytes: `server_curve_pk(32) || encrypted_signature(64)`
    /// - Flag `0x00` (68 bytes): `[0x00, 0x00, 0x00, 0x00] || encrypted_client_signature(64)`
    ///   Returns empty `Vec` on success.
    pub fn handle_pair_verify(&mut self, req: &[u8]) -> Result<Vec<u8>> {
        if req.len() < 68 {
            bail!("pair-verify payload too short: {} bytes", req.len());
        }
        let flag = req[0];
        match flag {
            0x01 => {
                let mut client_curve = [0u8; 32];
                client_curve.copy_from_slice(&req[4..36]);
                let mut client_ed = [0u8; 32];
                client_ed.copy_from_slice(&req[36..68]);

                let server_secret = X25519Secret::random_from_rng(OsRng);
                let server_public = X25519Public::from(&server_secret);
                let shared = server_secret.diffie_hellman(&X25519Public::from(client_curve));

                let (aes_key, aes_iv) = derive_pair_verify_aes(shared.as_bytes());

                // Sign (server_curve_pk || client_curve_pk)
                let mut msg = [0u8; 64];
                msg[0..32].copy_from_slice(server_public.as_bytes());
                msg[32..64].copy_from_slice(&client_curve);
                let mut sig_bytes = self.ed_signing.sign(&msg).to_bytes();

                let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());
                cipher.apply_keystream(&mut sig_bytes);

                self.shared_secret = Some(*shared.as_bytes());
                self.client_curve_pk = Some(client_curve);
                self.server_curve_pk = Some(*server_public.as_bytes());
                self.client_ed_pk = Some(client_ed);
                self.verified = false;

                let mut resp = Vec::with_capacity(96);
                resp.extend_from_slice(server_public.as_bytes());
                resp.extend_from_slice(&sig_bytes);
                Ok(resp)
            }
            0x00 => {
                let (Some(shared), Some(client_curve), Some(server_curve), Some(client_ed)) = (
                    self.shared_secret,
                    self.client_curve_pk,
                    self.server_curve_pk,
                    self.client_ed_pk,
                ) else {
                    bail!("pair-verify stage 2 called before stage 1");
                };

                let (aes_key, aes_iv) = derive_pair_verify_aes(&shared);
                let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());

                // Advance keystream past the 64-byte server signature from stage 1
                let mut discard = [0u8; 64];
                cipher.apply_keystream(&mut discard);

                let mut client_sig = [0u8; 64];
                client_sig.copy_from_slice(&req[4..68]);
                cipher.apply_keystream(&mut client_sig);

                let mut msg = [0u8; 64];
                msg[0..32].copy_from_slice(&client_curve);
                msg[32..64].copy_from_slice(&server_curve);

                let verifying_key = VerifyingKey::from_bytes(&client_ed)?;
                let sig = Signature::from_bytes(&client_sig);
                verifying_key.verify(&msg, &sig)?;

                self.verified = true;
                Ok(Vec::new())
            }
            other => bail!("Unexpected pair-verify flag: 0x{other:02X}"),
        }
    }
}

fn derive_pair_verify_aes(shared_secret: &[u8; 32]) -> ([u8; 16], [u8; 16]) {
    let mut hasher_key = Sha512::new();
    hasher_key.update(b"Pair-Verify-AES-Key");
    hasher_key.update(shared_secret);
    let key_hash = hasher_key.finalize();

    let mut hasher_iv = Sha512::new();
    hasher_iv.update(b"Pair-Verify-AES-IV");
    hasher_iv.update(shared_secret);
    let iv_hash = hasher_iv.finalize();

    let mut key = [0u8; 16];
    let mut iv = [0u8; 16];
    key.copy_from_slice(&key_hash[0..16]);
    iv.copy_from_slice(&iv_hash[0..16]);
    (key, iv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_verify_full_handshake_succeeds() {
        let mut server = PairingState::new();
        let client_ed = SigningKey::generate(&mut OsRng);
        let client_curve_secret = X25519Secret::random_from_rng(OsRng);
        let client_curve_pub = X25519Public::from(&client_curve_secret);

        // Stage 1 request
        let mut req1 = vec![0x01, 0x00, 0x00, 0x00];
        req1.extend_from_slice(client_curve_pub.as_bytes());
        req1.extend_from_slice(client_ed.verifying_key().as_bytes());

        let res1 = server.handle_pair_verify(&req1).unwrap();
        assert_eq!(res1.len(), 96);

        let mut server_curve_pub = [0u8; 32];
        server_curve_pub.copy_from_slice(&res1[0..32]);
        let shared = client_curve_secret.diffie_hellman(&X25519Public::from(server_curve_pub));
        let (aes_key, aes_iv) = derive_pair_verify_aes(shared.as_bytes());

        // Verify server signature
        let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());
        let mut server_sig = [0u8; 64];
        server_sig.copy_from_slice(&res1[32..96]);
        cipher.apply_keystream(&mut server_sig);

        let mut server_msg = [0u8; 64];
        server_msg[0..32].copy_from_slice(&server_curve_pub);
        server_msg[32..64].copy_from_slice(client_curve_pub.as_bytes());
        let server_vk = VerifyingKey::from_bytes(&server.ed25519_public_bytes()).unwrap();
        server_vk
            .verify(&server_msg, &Signature::from_bytes(&server_sig))
            .unwrap();

        // Stage 2 request: sign (client_curve || server_curve) and encrypt continuing CTR stream
        let mut client_msg = [0u8; 64];
        client_msg[0..32].copy_from_slice(client_curve_pub.as_bytes());
        client_msg[32..64].copy_from_slice(&server_curve_pub);
        let mut client_sig = client_ed.sign(&client_msg).to_bytes();
        cipher.apply_keystream(&mut client_sig);

        let mut req2 = vec![0x00, 0x00, 0x00, 0x00];
        req2.extend_from_slice(&client_sig);
        let res2 = server.handle_pair_verify(&req2).unwrap();
        assert!(res2.is_empty());
        assert!(server.is_verified());
    }
}
