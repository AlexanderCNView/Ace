//! Credential storage: native system keychain when available (macOS/Windows),
//! with atomic owner-only (0600) local file fallback for headless/Linux environments.

use crate::paths::credentials_path;
use ace_core::{AceError, AceResult};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use tempfile::NamedTempFile;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::paths::BUNDLE_IDENTIFIER;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use keyring::{Entry, Error as KeyringError};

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
            .map_err(|_| AceError::msg("Credential file could not be read")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn write_map(path: &Path, map: &BTreeMap<String, String>) -> AceResult<()> {
    let parent = path.parent().expect("credential directory");
    std::fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    serde_json::to_writer(file.as_file_mut(), map)
        .map_err(|_| AceError::msg("Credential file could not be updated"))?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn save_local(path: &Path, account: &str, password: &str) -> AceResult<()> {
    let mut map = load_map(path)?;
    map.insert(account.to_owned(), password.to_owned());
    write_map(path, &map)
}

fn remove_local(path: &Path, account: &str, mut map: BTreeMap<String, String>) -> AceResult<()> {
    if map.remove(account).is_some() {
        write_map(path, &map)?;
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn system_error() -> AceError {
    AceError::Auth("System credential store unavailable".into())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn verified_store(entry: &Entry, password: &str) -> AceResult<()> {
    entry.set_password(password).map_err(|_| system_error())?;
    if entry.get_password().map_err(|_| system_error())? != password {
        return Err(AceError::Auth(
            "System credential verification failed".into(),
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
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
                let _ = remove_local(path, account, legacy);
            }
        }
        return Ok(Some(password));
    }

    let legacy = legacy?;
    let Some(password) = legacy.get(account).cloned() else {
        return match system {
            Ok(None) | Err(_) => Ok(None),
            Ok(some) => Ok(some),
        };
    };
    if let (Ok(None), Ok(entry)) = (system, entry) {
        if verified_store(&entry, &password).is_ok() {
            let _ = remove_local(path, account, legacy);
        }
    }
    Ok(Some(password))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn write_password(
    path: &Path,
    account: &str,
    password: &str,
    entry: keyring::Result<Entry>,
) -> AceResult<()> {
    if let Ok(entry) = entry {
        if verified_store(&entry, password).is_ok() {
            if let Ok(legacy) = load_map(path) {
                let _ = remove_local(path, account, legacy);
            }
            return Ok(());
        }
    }
    save_local(path, account, password)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn erase_password(path: &Path, account: &str, entry: keyring::Result<Entry>) -> AceResult<()> {
    remove_local(path, account, load_map(path)?)?;
    if let Ok(entry) = entry {
        let _ = entry.delete_credential();
    }
    Ok(())
}

pub fn save_password(account: &str, password: &str) -> AceResult<()> {
    let path = credentials_path();
    let _lock = lock_credentials(&path)?;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        write_password(&path, account, password, Entry::new(BUNDLE_IDENTIFIER, account))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        save_local(&path, account, password)
    }
}

pub fn load_password(account: &str) -> AceResult<Option<String>> {
    let path = credentials_path();
    let _lock = lock_credentials(&path)?;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        read_password(&path, account, Entry::new(BUNDLE_IDENTIFIER, account))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Ok(load_map(&path)?.remove(account))
    }
}

pub fn delete_password(account: &str) -> AceResult<()> {
    let path = credentials_path();
    let _lock = lock_credentials(&path)?;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        erase_password(&path, account, Entry::new(BUNDLE_IDENTIFIER, account))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        remove_local(&path, account, load_map(&path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_remove_local_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        save_local(&path, "fav-1", "s3cr3t!").unwrap();
        save_local(&path, "fav-2", "another").unwrap();
        assert_eq!(
            load_map(&path).unwrap().get("fav-1").map(String::as_str),
            Some("s3cr3t!")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let map = load_map(&path).unwrap();
        remove_local(&path, "fav-1", map).unwrap();
        assert_eq!(
            load_map(&path).unwrap(),
            BTreeMap::from([("fav-2".into(), "another".into())])
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    mod native_keyring_tests {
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
        fn unavailable_system_store_falls_back_to_local_file() {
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

            let credential = MockCredential::default();
            credential.set_error(KeyringError::NoStorageAccess(Box::new(
                std::io::Error::other("unavailable"),
            )));
            let entry = Entry::new_with_credential(Box::new(credential));
            write_password(&path, "new-acc", "secret", Ok(entry)).unwrap();
            assert_eq!(
                load_map(&path).unwrap().get("new-acc").map(String::as_str),
                Some("secret")
            );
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
}
