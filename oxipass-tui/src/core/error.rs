use thiserror::Error;

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("Crypto error: {0}")]
    Crypto(#[from] gcm::prelude::Error),
    #[error("Invalid vault file")]
    InvalidFile,
    #[error("Unsupported vault format version {0}; this vault needs a newer oxipass-tui")]
    UnsupportedVersion(u8),
    #[error("Vault already exists at {0}")]
    VaultExists(std::path::PathBuf),
    #[error("Passwords do not match")]
    PasswordMismatch,
    #[error("Invalid or corrupted key file")]
    InvalidKeyFile,
    #[error("Invalid TOTP secret")]
    InvalidTotp,
}
