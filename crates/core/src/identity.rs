//! A device's long-term identity: one X25519 key pair, made on first run.

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Clone)]
pub struct Identity {
    pub private: [u8; 32],
    pub public: [u8; 32],
}

impl Identity {
    pub fn generate() -> Result<Identity> {
        let kp = snow::Builder::new(crate::wire::NOISE.parse()?).generate_keypair()?;
        let mut private = [0u8; 32];
        let mut public = [0u8; 32];
        private.copy_from_slice(&kp.private);
        public.copy_from_slice(&kp.public);
        Ok(Identity { private, public })
    }

    /// Loads `dir/identity.key`, creating it (mode 0600) if missing.
    pub fn load_or_create(dir: &Path) -> Result<Identity> {
        let path = dir.join("identity.key");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let raw = hex::decode(text.trim()).context("identity.key is not hex")?;
            anyhow::ensure!(raw.len() == 64, "identity.key has the wrong length");
            let mut private = [0u8; 32];
            let mut public = [0u8; 32];
            private.copy_from_slice(&raw[..32]);
            public.copy_from_slice(&raw[32..]);
            return Ok(Identity { private, public });
        }
        let id = Identity::generate()?;
        let mut raw = id.private.to_vec();
        raw.extend_from_slice(&id.public);
        crate::store::write_private(&path, hex::encode(raw).as_bytes())?;
        Ok(id)
    }

    pub fn id(&self) -> String {
        device_id(&self.public)
    }
}

/// The short name of a public key: the first 10 bytes of its SHA-256, in hex.
pub fn device_id(public: &[u8]) -> String {
    let h = Sha256::digest(public);
    hex::encode(&h[..10])
}

/// A key's fingerprint for people to compare: `ab12 cd34 ef56 7890`.
pub fn fingerprint(public: &[u8]) -> String {
    let h = hex::encode(&Sha256::digest(public)[..8]);
    h.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(" ")
}
