//! Pairing: turning a short code read off one screen and typed into the other into
//! trust in each other's long-term keys.
//!
//! The link is already encrypted by Noise XX, but to nobody in particular. Both sides
//! run SPAKE2 over the code inside that link, then prove they derived the same key
//! *for this exact handshake* by hashing in the Noise handshake hash. Someone in the
//! middle has a different handshake hash on each side and does not know the code, so
//! they get exactly one guess per code, and a wrong guess burns it.

use crate::store::Kind;
use crate::wire::{self, kind, LinkReader, LinkWriter};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use subtle::ConstantTimeEq;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairInfo {
    pub name: String,
    pub kind: Kind,
    pub port: u16,
    #[serde(default)]
    pub relays: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct PairFrame {
    step: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spake: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    info: Option<PairInfo>,
}

const ID_JOIN: &[u8] = b"dragline-pair-joiner";
const ID_HOST: &[u8] = b"dragline-pair-host";

fn confirm(role: &[u8], key: &[u8], hs_hash: &[u8]) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(b"dragline-pair-confirm-v1");
    h.update(role);
    h.update((key.len() as u32).to_be_bytes());
    h.update(key);
    h.update(hs_hash);
    h.finalize().to_vec()
}

/// Digits only, so `4831-9265`, `4831 9265` and `48319265` are the same code.
pub fn normalize_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase()
}

pub fn new_code() -> String {
    use rand::Rng;
    let n: u32 = rand::rngs::OsRng.gen_range(0..100_000_000);
    format!("{:04}-{:04}", n / 10_000, n % 10_000)
}

async fn read_pair(r: &mut LinkReader) -> Result<PairFrame> {
    let f = r.read().await?;
    match f.first() {
        Some(&kind::PAIR) => wire::parse_json(&f),
        Some(&kind::BYE) => bail!("the other device refused: {}", String::from_utf8_lossy(&f[1..])),
        _ => bail!("unexpected frame during pairing"),
    }
}

/// The side whose user typed the code.
pub async fn join(w: &mut LinkWriter, r: &mut LinkReader, hs_hash: &[u8], code: &str, me: PairInfo) -> Result<PairInfo> {
    let code = normalize_code(code);
    let (state, out) = Spake2::<Ed25519Group>::start_a(&Password::new(code.as_bytes()), &Identity::new(ID_JOIN), &Identity::new(ID_HOST));
    w.send(&wire::json_frame(kind::PAIR, &PairFrame { step: 1, spake: Some(hex::encode(out)), confirm: None, info: Some(me) })).await?;

    let f2 = read_pair(r).await?;
    let theirs = hex::decode(f2.spake.context("missing spake")?)?;
    let key = state.finish(&theirs).map_err(|e| anyhow::anyhow!("pairing math failed: {e:?}"))?;
    w.send(&wire::json_frame(kind::PAIR, &PairFrame { step: 3, spake: None, confirm: Some(hex::encode(confirm(ID_JOIN, &key, hs_hash))), info: None })).await?;

    let f4 = read_pair(r).await.context("wrong code, or the code expired")?;
    let got = hex::decode(f4.confirm.context("missing confirm")?)?;
    if !bool::from(got.ct_eq(&confirm(ID_HOST, &key, hs_hash))) {
        bail!("wrong code");
    }
    f4.info.context("missing device info")
}

/// The side showing the code. Returns the joiner's info once it has proven it knows
/// the code. An error after step 1 means a wrong guess: the caller must burn the code.
pub async fn host(w: &mut LinkWriter, r: &mut LinkReader, hs_hash: &[u8], code: &str, me: PairInfo) -> Result<PairInfo> {
    let code = normalize_code(code);
    let f1 = read_pair(r).await?;
    let theirs = hex::decode(f1.spake.context("missing spake")?)?;
    let info = f1.info.context("missing device info")?;
    let (state, out) = Spake2::<Ed25519Group>::start_b(&Password::new(code.as_bytes()), &Identity::new(ID_JOIN), &Identity::new(ID_HOST));
    w.send(&wire::json_frame(kind::PAIR, &PairFrame { step: 2, spake: Some(hex::encode(out)), confirm: None, info: None })).await?;
    let key = state.finish(&theirs).map_err(|e| anyhow::anyhow!("pairing math failed: {e:?}"))?;

    let f3 = read_pair(r).await?;
    let got = hex::decode(f3.confirm.context("missing confirm")?)?;
    if !bool::from(got.ct_eq(&confirm(ID_JOIN, &key, hs_hash))) {
        let _ = w.send(&bye("wrong code")).await;
        bail!("wrong code");
    }
    w.send(&wire::json_frame(kind::PAIR, &PairFrame { step: 4, spake: None, confirm: Some(hex::encode(confirm(ID_HOST, &key, hs_hash))), info: Some(me) })).await?;
    Ok(info)
}

pub fn bye(reason: &str) -> Vec<u8> {
    let mut f = vec![kind::BYE];
    f.extend_from_slice(reason.as_bytes());
    f
}
