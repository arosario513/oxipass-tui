use aes_gcm::{Aes256Gcm, Key};
use flate2::Compression;
use flate2::write::DeflateEncoder;
use gcm::prelude::*;
use oxipass_tui::core::{Entry, KdfParams, MasterKey, Vault, VaultError};
use std::io::Write;
use std::path::Path;
use uuid::Uuid;

fn login(name: &str, password: &str) -> Entry {
    Entry::Login {
        id: Uuid::new_v4(),
        name: name.to_string(),
        username: Some("user".to_string()),
        email: None,
        password: password.to_string(),
        url: None,
        notes: None,
        totp: None,
    }
}

#[test]
fn save_load_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let password = "correct-horse-battery-staple";

    let mut vault = Vault::new();
    vault.push_entry(login("GitHub", "s3cr3t"));
    vault.push_entry(login("Email", "hunter2"));
    vault
        .save(&path, &MasterKey::new(password, None).unwrap())
        .unwrap();

    let (loaded, _) = Vault::load(&path.with_extension("opdb"), password, None).unwrap();
    assert_eq!(loaded.entries().len(), 2);
    assert!(matches!(&loaded.entries()[0], Entry::Login { name, .. } if name == "GitHub"));
}

#[test]
fn login_without_totp_field_still_deserializes() {
    let json = r#"{"Login":{"id":"00000000-0000-0000-0000-000000000000","name":"Old","username":null,"email":null,"password":"p","url":null,"notes":null}}"#;
    let entry: Entry = serde_json::from_str(json).unwrap();
    assert!(matches!(entry, Entry::Login { totp: None, .. }));
}

#[test]
fn wrong_password_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");

    let key = MasterKey::new("correct", None).unwrap();
    Vault::new().save(&path, &key).unwrap();
    assert!(Vault::load(&path.with_extension("opdb"), "wrong", None).is_err());
}

#[test]
fn resave_with_loaded_key_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let opdb = path.with_extension("opdb");
    let kf = [7u8; 32];

    let key = MasterKey::new("pw", Some(&kf)).unwrap();
    Vault::new().save(&path, &key).unwrap();

    let (mut vault, key) = Vault::load(&opdb, "pw", Some(&kf)).unwrap();
    vault.push_entry(login("GitHub", "s3cr3t"));
    vault.save(&path, &key).unwrap();

    let (reloaded, _) = Vault::load(&opdb, "pw", Some(&kf)).unwrap();
    assert_eq!(reloaded.entries().len(), 1);
    assert!(Vault::load(&opdb, "pw", None).is_err());
}

#[test]
fn remove_entry() {
    let mut vault = Vault::new();
    let entry = login("test", "pass");
    let id = match &entry {
        Entry::Login { id, .. } => *id,
        _ => unreachable!(),
    };
    vault.push_entry(entry);
    assert_eq!(vault.entries().len(), 1);
    assert!(vault.remove_entry(id));
    assert!(vault.entries().is_empty());
}

#[test]
fn replace_entry() {
    let mut vault = Vault::new();
    let entry = login("old", "oldpass");
    let id = match &entry {
        Entry::Login { id, .. } => *id,
        _ => unreachable!(),
    };
    vault.push_entry(entry);
    vault.replace_entry(id, login("new", "newpass"));
    assert!(matches!(&vault.entries()[0], Entry::Login { name, .. } if name == "new"));
}

/// Writes a vault the way <= v1.2.0 did: salt | nonce | ciphertext, no header.
fn write_legacy(path: &Path, password: &str, entries: &str) {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
    enc.write_all(format!(r#"{{"entries":{entries}}}"#).as_bytes())
        .unwrap();
    let plaintext = enc.finish().unwrap();
    let salt = [9u8; 16];
    let key_bytes = derive_key_from_bytes_with_salt(password.as_bytes(), &salt).unwrap();
    let key = Key::<Aes256Gcm>::from(key_bytes);
    let blob = encrypt(&plaintext, &key, generate_nonce()).unwrap();
    std::fs::write(path, [&salt[..], &blob].concat()).unwrap();
}

#[test]
fn new_vault_has_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    Vault::new()
        .save(&path, &MasterKey::new("pw", None).unwrap())
        .unwrap();
    let data = std::fs::read(path.with_extension("opdb")).unwrap();
    assert_eq!(&data[..5], b"OXPV\x01");
}

#[test]
fn legacy_vault_opens_and_migrates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let opdb = path.with_extension("opdb");
    write_legacy(&opdb, "pw", "[]");

    let (mut vault, key) = Vault::load(&opdb, "pw", None).unwrap();
    assert!(vault.entries().is_empty());
    vault.push_entry(login("GitHub", "s3cr3t"));
    vault.save(&path, &key).unwrap();

    let data = std::fs::read(&opdb).unwrap();
    assert!(data.starts_with(b"OXPV"));
    let (reloaded, _) = Vault::load(&opdb, "pw", None).unwrap();
    assert_eq!(reloaded.entries().len(), 1);
}

#[test]
fn tampered_header_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let opdb = path.with_extension("opdb");
    Vault::new()
        .save(&path, &MasterKey::new("pw", None).unwrap())
        .unwrap();

    // Flip a salt byte: still a well-formed header, but no longer authenticates.
    let mut data = std::fs::read(&opdb).unwrap();
    data[20] ^= 1;
    std::fs::write(&opdb, &data).unwrap();
    assert!(matches!(
        Vault::load(&opdb, "pw", None),
        Err(VaultError::Crypto(_))
    ));
}

#[test]
fn unknown_version_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let opdb = path.with_extension("opdb");
    Vault::new()
        .save(&path, &MasterKey::new("pw", None).unwrap())
        .unwrap();

    let mut data = std::fs::read(&opdb).unwrap();
    data[4] = 2;
    std::fs::write(&opdb, &data).unwrap();
    assert!(matches!(
        Vault::load(&opdb, "pw", None),
        Err(VaultError::UnsupportedVersion(2))
    ));
}

#[test]
fn oversized_kdf_params_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let opdb = path.with_extension("opdb");
    Vault::new()
        .save(&path, &MasterKey::new("pw", None).unwrap())
        .unwrap();

    let mut data = std::fs::read(&opdb).unwrap();
    data[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
    std::fs::write(&opdb, &data).unwrap();
    assert!(matches!(
        Vault::load(&opdb, "pw", None),
        Err(VaultError::InvalidFile)
    ));
}

#[test]
fn legacy_key_is_outdated_new_key_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let opdb = dir.path().join("vault.opdb");
    write_legacy(&opdb, "pw", "[]");

    let (_, legacy) = Vault::load(&opdb, "pw", None).unwrap();
    assert!(legacy.is_outdated());
    assert!(!MasterKey::new("pw", None).unwrap().is_outdated());
}

#[test]
fn upgraded_key_reopens_with_current_params() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let opdb = path.with_extension("opdb");
    write_legacy(&opdb, "pw", "[]");

    // What main.rs does after the user confirms the upgrade.
    let (vault, _) = Vault::load(&opdb, "pw", None).unwrap();
    vault
        .save(&path, &MasterKey::new("pw", None).unwrap())
        .unwrap();

    let (_, key) = Vault::load(&opdb, "pw", None).unwrap();
    assert_eq!(key.params(), KdfParams::CURRENT);
    assert!(!key.is_outdated());
}
