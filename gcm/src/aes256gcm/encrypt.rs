use crate::prelude::*;

use aes_gcm::aead::{Aead, Nonce, Payload};
use aes_gcm::{Aes256Gcm, Key, KeyInit};

// This gives the same output as `encrypt_aad` with an empty AAD, so it can be used for compatibility checks.
pub fn encrypt(
    plaintext: &[u8],
    key: &Key<Aes256Gcm>,
    nonce: Nonce<Aes256Gcm>,
) -> Result<Vec<u8>, Error> {
    encrypt_aad(plaintext, &[], key, nonce)
}

pub fn encrypt_aad(
    plaintext: &[u8],
    aad: &[u8],
    key: &Key<Aes256Gcm>,
    nonce: Nonce<Aes256Gcm>,
) -> Result<Vec<u8>, Error> {
    let cipher = Aes256Gcm::new(key);
    let enc: Vec<u8> = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| GcmEncryptFailed)?;

    let mut blob = Vec::with_capacity(nonce.len() + enc.len());
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&enc);

    Ok(blob)
}
