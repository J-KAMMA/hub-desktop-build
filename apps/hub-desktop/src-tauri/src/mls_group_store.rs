//! Persistence of one device's MLS state (lane L1). The whole openmls key-value store (group trees, epoch secrets,
//! key package private halves, our staged commit) plus the small auxiliary table is sealed with AES-256-GCM under a key
//! the caller keeps in the OS keyring, and written atomically under the DM directory. The device's signing key is not
//! stored: the caller passes the DM key seed again. The group id is bound as associated data of nothing here; the
//! device public key is, so a file cannot be loaded into another device. Nothing is logged.

use std::collections::HashMap;
use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use openmls_rust_crypto::MemoryStorage;

use super::{public_key, GroupAux, Ident, MlsDevice, MlsError, Provider};

const MAGIC: &[u8; 8] = b"HMLSST01";

fn ad(dev: &[u8; 32]) -> Vec<u8> {
    let mut a = b"hub.mls.store.v1\0".to_vec();
    a.extend_from_slice(dev);
    a
}

fn put(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

fn take<'a>(b: &mut &'a [u8]) -> Result<&'a [u8], MlsError> {
    if b.len() < 4 {
        return Err(MlsError::Store("short".into()));
    }
    let n = u32::from_be_bytes(b[..4].try_into().expect("4 bytes")) as usize;
    if b.len() < 4 + n {
        return Err(MlsError::Store("short".into()));
    }
    let (v, rest) = (&b[4..4 + n], &b[4 + n..]);
    *b = rest;
    Ok(v)
}

/// The sealed state of `dev`.
pub fn seal(dev: &MlsDevice, key: &[u8; 32]) -> Result<Vec<u8>, MlsError> {
    let mut plain = Vec::new();
    {
        let map = dev.provider.storage.values.read().unwrap_or_else(|p| p.into_inner());
        plain.extend_from_slice(&(map.len() as u32).to_be_bytes());
        for (k, v) in map.iter() {
            put(&mut plain, k);
            put(&mut plain, v);
        }
    }
    let aux = serde_json::to_vec(&dev.aux_snapshot()).map_err(|e| MlsError::Store(e.to_string()))?;
    put(&mut plain, &aux);
    let mut nonce = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    let ct = Aes256Gcm::new(key.into())
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: &plain, aad: &ad(&dev.ident().dev) })
        .map_err(|_| MlsError::Store("seal".into()))?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Rebuilds a device from sealed state. Fails closed on a wrong key, a file of another device, or any damage.
pub fn open(dev_seed: &[u8; 32], person_pub: [u8; 32], cert: [u8; 64], sealed: &[u8], key: &[u8; 32]) -> Result<MlsDevice, MlsError> {
    if sealed.len() < 8 + 12 + 16 || &sealed[..8] != MAGIC {
        return Err(MlsError::Store("format".into()));
    }
    let dev = public_key(dev_seed);
    let ident = Ident { dev, person: person_pub, cert };
    ident.verify()?;
    let plain = Aes256Gcm::new(key.into())
        .decrypt(Nonce::from_slice(&sealed[8..20]), Payload { msg: &sealed[20..], aad: &ad(&dev) })
        .map_err(|_| MlsError::Store("open".into()))?;
    let mut b: &[u8] = &plain;
    if b.len() < 4 {
        return Err(MlsError::Store("short".into()));
    }
    let n = u32::from_be_bytes(b[..4].try_into().expect("4 bytes")) as usize;
    b = &b[4..];
    let mut map: HashMap<Vec<u8>, Vec<u8>> = HashMap::with_capacity(n);
    for _ in 0..n {
        let k = take(&mut b)?.to_vec();
        let v = take(&mut b)?.to_vec();
        map.insert(k, v);
    }
    let aux: HashMap<String, GroupAux> =
        serde_json::from_slice(take(&mut b)?).map_err(|e| MlsError::Store(e.to_string()))?;
    let provider = Provider::default();
    *provider.storage.values.write().unwrap_or_else(|p| p.into_inner()) = map;
    let _: &MemoryStorage = &provider.storage;
    let d = MlsDevice::build(dev_seed, ident, provider);
    d.aux_restore(aux);
    Ok(d)
}

pub fn save(dev: &MlsDevice, path: &Path, key: &[u8; 32]) -> Result<(), MlsError> {
    let bytes = seal(dev, key)?;
    let tmp = path.with_extension("tmp");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| MlsError::Store(e.to_string()))?;
    }
    std::fs::write(&tmp, &bytes).map_err(|e| MlsError::Store(e.to_string()))?;
    std::fs::rename(&tmp, path).map_err(|e| MlsError::Store(e.to_string()))
}

pub fn load(dev_seed: &[u8; 32], person_pub: [u8; 32], cert: [u8; 64], path: &Path, key: &[u8; 32]) -> Result<MlsDevice, MlsError> {
    let bytes = std::fs::read(path).map_err(|e| MlsError::Store(e.to_string()))?;
    open(dev_seed, person_pub, cert, &bytes, key)
}
