use crate::core::{Entry, VaultError};
use aes_gcm::{Aes256Gcm, Key};
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use gcm::prelude::*;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::Path;
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

fn key_material(password: &str, keyfile: Option<&[u8]>) -> Zeroizing<Vec<u8>> {
    let kf = keyfile.unwrap_or_default();
    let mut material = Zeroizing::new(Vec::with_capacity(password.len() + kf.len()));
    material.extend_from_slice(password.as_bytes());
    material.extend_from_slice(kf);
    material
}

// File layout (v1):
//   magic "OXPV" | version u8 | m_cost u32 LE | t_cost u32 LE | p_cost u32 LE | salt [16]
//   | nonce [12] | ciphertext + tag [16]
// The 33-byte header is GCM associated data, so tampering with it fails decryption.
// Legacy (pre-header) files are just salt | nonce | ciphertext, with argon2 defaults.
const MAGIC: &[u8; 4] = b"OXPV";
const FORMAT_VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const HEADER_LEN: usize = 4 + 1 + 12 + SALT_LEN;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const MIN_LEN: usize = HEADER_LEN + NONCE_LEN + TAG_LEN;
const LEGACY_MIN_LEN: usize = SALT_LEN + NONCE_LEN + TAG_LEN;

/// Argon2id cost parameters, stored in each vault's header.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KdfParams {
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
}

impl KdfParams {
    // argon2 crate defaults; headerless (<= v1.2.0) vaults were derived with
    // these. Never change.
    const LEGACY: Self = Self {
        m_cost: 19 * 1024,
        t_cost: 2,
        p_cost: 1,
    };
    /// Used for new vaults, and for vaults upgraded at login. Safe to raise:
    /// each vault stores its own params.
    pub const CURRENT: Self = Self {
        m_cost: 128 * 1024,
        t_cost: 3,
        p_cost: 1,
    };
    // Header params are read before authentication, so cap them to keep a
    // crafted file from forcing a huge allocation or runtime.
    const MAX_M_COST: u32 = 1024 * 1024; // 1 GiB
    const MAX_T_COST: u32 = 64;
    const MAX_P_COST: u32 = 16;

    fn checked(self) -> Result<Self, VaultError> {
        let in_range = self.m_cost <= Self::MAX_M_COST
            && self.t_cost <= Self::MAX_T_COST
            && self.p_cost <= Self::MAX_P_COST;
        if !in_range {
            return Err(VaultError::InvalidFile);
        }
        Ok(self)
    }
}

impl std::fmt::Display for KdfParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} MiB, {} passes, {} lane(s)",
            self.m_cost / 1024,
            self.t_cost,
            self.p_cost
        )
    }
}

fn le_u32(bytes: &[u8]) -> Result<u32, VaultError> {
    let arr: [u8; 4] = bytes.try_into().map_err(|_| VaultError::InvalidFile)?;
    Ok(u32::from_le_bytes(arr))
}

struct Parsed<'a> {
    params: KdfParams,
    salt: [u8; SALT_LEN],
    aad: &'a [u8],
    blob: &'a [u8],
}

fn parse_v1(data: &[u8]) -> Result<Parsed<'_>, VaultError> {
    if data.len() < MIN_LEN {
        return Err(VaultError::InvalidFile);
    }
    if data[4] != FORMAT_VERSION {
        return Err(VaultError::UnsupportedVersion(data[4]));
    }
    let (aad, blob) = data.split_at(HEADER_LEN);
    let params = KdfParams {
        m_cost: le_u32(&aad[5..9])?,
        t_cost: le_u32(&aad[9..13])?,
        p_cost: le_u32(&aad[13..17])?,
    }
    .checked()?;
    let salt = aad[17..].try_into().map_err(|_| VaultError::InvalidFile)?;
    Ok(Parsed {
        params,
        salt,
        aad,
        blob,
    })
}

fn parse_legacy(data: &[u8]) -> Result<Parsed<'_>, VaultError> {
    if data.len() < LEGACY_MIN_LEN {
        return Err(VaultError::InvalidFile);
    }
    let (salt, blob) = data.split_at(SALT_LEN);
    Ok(Parsed {
        params: KdfParams::LEGACY,
        salt: salt.try_into().map_err(|_| VaultError::InvalidFile)?,
        aad: &[],
        blob,
    })
}

/// Argon2-derived vault key plus the salt and params it was derived with.
/// Derived once at login so the master password and keyfile can be wiped
/// right after; every save reuses it with a fresh nonce.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct MasterKey {
    key: [u8; 32],
    salt: [u8; SALT_LEN],
    #[zeroize(skip)]
    params: KdfParams,
}

impl MasterKey {
    /// Derives a key under a new random salt (for new vaults).
    pub fn new(password: &str, keyfile: Option<&[u8]>) -> Result<Self, VaultError> {
        let mut salt = [0u8; SALT_LEN];
        rand::rng().fill(&mut salt);
        Self::derive(password, keyfile, salt, KdfParams::CURRENT)
    }

    pub fn params(&self) -> KdfParams {
        self.params
    }

    /// True when the vault was derived with weaker params than `CURRENT`.
    /// Never true for stronger ones, so a vault is never downgraded.
    pub fn is_outdated(&self) -> bool {
        self.params.m_cost < KdfParams::CURRENT.m_cost
            || self.params.t_cost < KdfParams::CURRENT.t_cost
    }

    fn derive(
        password: &str,
        keyfile: Option<&[u8]>,
        salt: [u8; SALT_LEN],
        params: KdfParams,
    ) -> Result<Self, VaultError> {
        let material = key_material(password, keyfile);
        let key = derive_key_from_bytes_with_params(
            &material,
            &salt,
            params.m_cost,
            params.t_cost,
            params.p_cost,
        )?;
        Ok(Self { key, salt, params })
    }

    fn header(&self) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        h[..4].copy_from_slice(MAGIC);
        h[4] = FORMAT_VERSION;
        h[5..9].copy_from_slice(&self.params.m_cost.to_le_bytes());
        h[9..13].copy_from_slice(&self.params.t_cost.to_le_bytes());
        h[13..17].copy_from_slice(&self.params.p_cost.to_le_bytes());
        h[17..].copy_from_slice(&self.salt);
        h
    }

    fn cipher_key(&self) -> &Key<Aes256Gcm> {
        Key::<Aes256Gcm>::from_slice(&self.key)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Vault {
    entries: Vec<Entry>,
}

impl Default for Vault {
    fn default() -> Self {
        Self::new()
    }
}

impl Vault {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn push_entry(&mut self, entry: Entry) {
        self.entries.push(entry);
    }

    pub fn replace_entry(&mut self, id: Uuid, new_entry: Entry) {
        for entry in &mut self.entries {
            let entry_id = match entry {
                Entry::Login { id, .. } => *id,
                Entry::Payment { id, .. } => *id,
                Entry::Note { id, .. } => *id,
            };
            if entry_id == id {
                *entry = new_entry;
                return;
            }
        }
    }

    pub fn remove_entry(&mut self, id: Uuid) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| {
            let entry_id = match entry {
                Entry::Login { id, .. } => id,
                Entry::Payment { id, .. } => id,
                Entry::Note { id, .. } => id,
            };
            *entry_id != id
        });
        self.entries.len() < before
    }

    pub fn save(&self, path: &Path, key: &MasterKey) -> Result<(), VaultError> {
        let path = path.with_extension("opdb");
        let json = Zeroizing::new(serde_json::to_vec(self)?);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&json)?;
        let plaintext = Zeroizing::new(encoder.finish()?);
        let nonce = generate_nonce();
        // Always writes v1; a legacy vault is migrated on its first save.
        let header = key.header();
        let blob = encrypt_aad(&plaintext, &header, key.cipher_key(), nonce)?;

        let mut file_data = Vec::with_capacity(HEADER_LEN + blob.len());
        file_data.extend_from_slice(&header);
        file_data.extend_from_slice(&blob);

        // Backup
        let bak = path.with_extension("opdb.bak");
        if path.exists() {
            std::fs::copy(&path, bak)?;
        }

        std::fs::write(path, file_data)?;
        Ok(())
    }

    pub fn load(
        path: &Path,
        password: &str,
        keyfile: Option<&[u8]>,
    ) -> Result<(Self, MasterKey), VaultError> {
        let data = std::fs::read(path)?;
        let parsed = if data.starts_with(MAGIC) {
            parse_v1(&data)?
        } else {
            parse_legacy(&data)?
        };
        let key = MasterKey::derive(password, keyfile, parsed.salt, parsed.params)?;
        let compressed = Zeroizing::new(decrypt_aad(parsed.blob, parsed.aad, key.cipher_key())?);
        let mut decoder = DeflateDecoder::new(&compressed[..]);
        let mut plaintext = Zeroizing::new(Vec::new());
        decoder.read_to_end(&mut plaintext)?;

        Ok((serde_json::from_slice(&plaintext)?, key))
    }
}
