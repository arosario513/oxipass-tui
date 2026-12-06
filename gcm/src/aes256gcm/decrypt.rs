use crate::prelude::*;
use aes_gcm::{
    Aes256Gcm, Key, KeyInit,
    aead::{Aead, Nonce, Payload},
};

const NONCE_SIZE: usize = 12;

// If the AAD is empty, it gives the same output as the old `decrypt` function, so existing ciphertexts remain compatible.
pub fn decrypt(encrypted: &[u8], key: &Key<Aes256Gcm>) -> Result<Vec<u8>, Error> {
    decrypt_aad(encrypted, &[], key)
}

pub fn decrypt_aad(encrypted: &[u8], aad: &[u8], key: &Key<Aes256Gcm>) -> Result<Vec<u8>, Error> {
    if encrypted.len() < NONCE_SIZE {
        return Err(EncDataTooshort);
    }

    let (nonce_bytes, enc_data) = encrypted.split_at(NONCE_SIZE);
    let nonce = Nonce::<Aes256Gcm>::from_slice(nonce_bytes);
    let cipher = Aes256Gcm::new(key);

    cipher
        .decrypt(nonce, Payload { msg: enc_data, aad })
        .map_err(|_| GcmDecryptFailed)
}
