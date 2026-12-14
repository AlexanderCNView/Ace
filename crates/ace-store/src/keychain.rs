//! System credential storage with per-account migration from the legacy file.

use crate::paths::{credentials_path, BUNDLE_IDENTIFIER};
use ace_core::{AceError, AceResult};
use keyring::{Entry, Error as KeyringError};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use tempfile::NamedTempFile;

fn lock_credentials(path: &Path) -> AceResult<File> {
    std::fs::create_dir_all(path.parent().expect("credential directory"))?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn load_map(path: &Path) -> AceResult<BTreeMap<String, String>> {
    match std::fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map_err(|_| AceError::msg("Legacy credential file could not be read")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn write_map(path: &Path, map: &BTreeMap<String, String>) -> AceResult<()> {
    let mut file = NamedTempFile::new_in(path.parent().expect("credential directory"))?;
    serde_json::to_writer(file.as_file_mut(), map)
        .map_err(|_| AceError::msg("Legacy credential file could not be updated"))?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn remove_legacy(
    path: &Path,
    account: &str,
    mut legacy: BTreeMap<String, String>,
) -> AceResult<()> {
    if legacy.remove(account).is_some() {
        write_map(path, &legacy)?;
    }
    Ok(())
}

fn system_error() -> AceError {
    AceError::Auth("System credential store unavailable".into())
}

fn verified_store(entry: &Entry, password: &str) -> AceResult<()> {
    entry.set_password(password).map_err(|_| system_error())?;
    if entry.get_password().map_err(|_| system_error())? != password {
        return Err(AceError::Auth(
            "System credential verification failed".into(),
        ));
    }
    Ok(())
}

fn read_password(
    path: &Path,
    account: &str,
    entry: keyring::Result<Entry>,
) -> AceResult<Option<String>> {
    let system = entry
        .as_ref()
        .map_err(|_| system_error())
        .and_then(|entry| match entry.get_password() {
            Ok(password) => Ok(Some(password)),
            Err(KeyringError::NoEntry) => Ok(None),
            Err(_) => Err(system_error()),
        });
    let legacy = load_map(path);
    if let Ok(Some(password)) = system {
        if let Ok(legacy) = legacy {
            if legacy.get(account) == Some(&password) {
                let _ = remove_legacy(path, account, legacy);
            }
        }
        return Ok(Some(password));
    }

    let legacy = legacy?;
    let Some(password) = legacy.get(account).cloned() else {
        return system;
    };
    if let (Ok(None), Ok(entry)) = (system, entry) {
        if verified_store(&entry, &password).is_ok() {
            let _ = remove_legacy(path, account, legacy);
        }
    }
    Ok(Some(password))
}

pub fn save_password(account: &str, password: &str) -> AceResult<()> {
    let path = credentials_path();
    let _lock = lock_credentials(&path)?;
    let entry = Entry::new(BUNDLE_IDENTIFIER, account).map_err(|_| system_error())?;
    verified_store(&entry, password)?;
    remove_legacy(&path, account, load_map(&path)?)
}

pub fn load_password(account: &str) -> AceResult<Option<String>> {
    let path = credentials_path();
    let _lock = lock_credentials(&path)?;
    read_password(&path, account, Entry::new(BUNDLE_IDENTIFIER, account))
}

pub fn delete_password(account: &str) -> AceResult<()> {
    let path = credentials_path();
    let _lock = lock_credentials(&path)?;
    remove_legacy(&path, account, load_map(&path)?)?;
    let entry = Entry::new(BUNDLE_IDENTIFIER, account).map_err(|_| system_error())?;
    match entry.delete_credential() {
        Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
        Err(_) => Err(system_error()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring::mock::MockCredential;

    fn fixture(path: &Path) -> BTreeMap<String, String> {
        let legacy = BTreeMap::from([
            ("primary".into(), "legacy value".into()),
            ("other".into(), "other value".into()),
        ]);
        write_map(path, &legacy).unwrap();
        legacy
    }

    #[test]
    fn migrates_only_the_requested_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.json");
        fixture(&path);
        let entry = Entry::new_with_credential(Box::new(MockCredential::default()));
        assert_eq!(
            read_password(&path, "primary", Ok(entry))
                .unwrap()
                .as_deref(),
            Some("legacy value")
        );
        assert_eq!(
            load_map(&path).unwrap(),
            BTreeMap::from([("other".into(), "other value".into())])
        );
    }

    #[test]
    fn unavailable_system_store_preserves_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.json");
        let legacy = fixture(&path);
        let credential = MockCredential::default();
        credential.set_error(KeyringError::NoStorageAccess(Box::new(
            std::io::Error::other("unavailable"),
        )));
        let entry = Entry::new_with_credential(Box::new(credential));
        assert_eq!(
            read_password(&path, "primary", Ok(entry))
                .unwrap()
                .as_deref(),
            Some("legacy value")
        );
        assert_eq!(load_map(&path).unwrap(), legacy);
    }

    #[test]
    fn system_value_can_be_read_when_legacy_file_is_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.json");
        std::fs::write(&path, b"invalid data").unwrap();
        let entry = Entry::new_with_credential(Box::new(MockCredential::default()));
        verified_store(&entry, "system value").unwrap();
        assert_eq!(
            read_password(&path, "primary", Ok(entry))
                .unwrap()
                .as_deref(),
            Some("system value")
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"invalid data");
    }
}
