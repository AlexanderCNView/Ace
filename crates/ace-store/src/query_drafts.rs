use ace_core::{ConnectionInfo, ConnectionMethod, EngineKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

use crate::paths::{ensure_dirs, query_drafts_path};

static FILE_LOCK: Mutex<()> = Mutex::new(());

/// One query editor tab persisted for a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct QueryDraftTab {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub sql: String,
}

/// Query tabs last written for a single connection identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ConnectionQueryDraft {
    #[serde(default)]
    pub active_tab: usize,
    #[serde(default)]
    pub tabs: Vec<QueryDraftTab>,
}

/// On-disk stash of query drafts, keyed by [`query_draft_key`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct QueryDraftStore {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub connections: BTreeMap<String, ConnectionQueryDraft>,
}

impl QueryDraftStore {
    pub fn get(&self, key: &str) -> Option<&ConnectionQueryDraft> {
        self.connections.get(key)
    }

    pub fn set(&mut self, key: impl Into<String>, draft: ConnectionQueryDraft) {
        self.version = 1;
        self.connections.insert(key.into(), draft);
    }
}

/// Stable stash key for a connection.
///
/// Saved favorites use `favorite:{id}`. Ad-hoc connections use a fingerprint of
/// engine, method, host, port, user, socket, and SSH identity. Passwords are
/// never part of the key. The default database is omitted for server engines so
/// switching databases on the same connection keeps the same stash; SQLite uses
/// the database file path instead.
pub fn query_draft_key(favorite_id: Option<Uuid>, info: &ConnectionInfo) -> String {
    if let Some(id) = favorite_id {
        return format!("favorite:{id}");
    }

    let mut parts = vec![
        engine_token(info.engine).to_string(),
        method_token(info.method).to_string(),
        normalize(&info.host),
        info.port.to_string(),
        normalize(&info.user),
    ];

    if info.engine == EngineKind::Sqlite {
        let path = info
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                info.socket_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(info.host.trim());
        parts.push(format!("file:{}", normalize(path)));
    } else if info.engine == EngineKind::Oracle {
        let service = info.database.as_deref().unwrap_or_default();
        parts.push(format!("service:{service}"));
    } else if let Some(sock) = info
        .socket_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("socket:{}", normalize(sock)));
    }

    if let Some(ssh) = info.ssh.as_ref() {
        parts.push(format!(
            "ssh:{}:{}:{}",
            normalize(&ssh.host),
            ssh.port,
            normalize(&ssh.user)
        ));
    }

    format!("fingerprint:{}", parts.join("|"))
}

fn engine_token(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Mysql => "mysql",
        EngineKind::MariaDb => "mariadb",
        EngineKind::Postgres => "postgres",
        EngineKind::Kingbase => "kingbase",
        EngineKind::Oracle => "oracle",
        EngineKind::Sqlite => "sqlite",
    }
}

fn method_token(method: ConnectionMethod) -> &'static str {
    match method {
        ConnectionMethod::Tcp => "tcp",
        ConnectionMethod::Socket => "socket",
        ConnectionMethod::SshTunnel => "ssh",
        ConnectionMethod::AwsIam => "aws_iam",
        ConnectionMethod::Vault => "vault",
    }
}

fn normalize(value: &str) -> String {
    value.trim().to_string()
}

pub fn load_query_drafts() -> ace_core::AceResult<QueryDraftStore> {
    ensure_dirs().map_err(|e| ace_core::AceError::Io(e.to_string()))?;
    load_query_drafts_from(&query_drafts_path())
}

pub fn save_query_drafts(store: &QueryDraftStore) -> ace_core::AceResult<()> {
    ensure_dirs().map_err(|e| ace_core::AceError::Io(e.to_string()))?;
    save_query_drafts_to(&query_drafts_path(), store)
}

pub fn load_query_drafts_from(path: &Path) -> ace_core::AceResult<QueryDraftStore> {
    if !path.exists() {
        return Ok(QueryDraftStore::default());
    }
    let raw = std::fs::read_to_string(path).map_err(|e| ace_core::AceError::Io(e.to_string()))?;
    if raw.trim().is_empty() {
        return Ok(QueryDraftStore::default());
    }
    serde_json::from_str(&raw).map_err(|e| ace_core::AceError::Message(e.to_string()))
}

pub fn save_query_drafts_to(path: &Path, store: &QueryDraftStore) -> ace_core::AceResult<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| ace_core::AceError::Io(e.to_string()))?;
        }
    }
    let raw = serde_json::to_string_pretty(store)
        .map_err(|e| ace_core::AceError::Message(e.to_string()))?;
    std::fs::write(path, raw).map_err(|e| ace_core::AceError::Io(e.to_string()))
}

pub fn load_connection_draft(key: &str) -> ace_core::AceResult<Option<ConnectionQueryDraft>> {
    let _guard = FILE_LOCK.lock().expect("query draft lock");
    let store = load_query_drafts()?;
    Ok(store.get(key).cloned())
}

pub fn save_connection_draft(key: &str, draft: ConnectionQueryDraft) -> ace_core::AceResult<()> {
    let _guard = FILE_LOCK.lock().expect("query draft lock");
    let mut store = load_query_drafts()?;
    store.set(key, draft);
    save_query_drafts(&store)
}

pub fn load_connection_draft_from(
    path: &Path,
    key: &str,
) -> ace_core::AceResult<Option<ConnectionQueryDraft>> {
    Ok(load_query_drafts_from(path)?.get(key).cloned())
}

pub fn save_connection_draft_to(
    path: &Path,
    key: &str,
    draft: ConnectionQueryDraft,
) -> ace_core::AceResult<()> {
    let mut store = load_query_drafts_from(path)?;
    store.set(key, draft);
    save_query_drafts_to(path, &store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_core::SshOptions;

    fn mysql_info() -> ConnectionInfo {
        let mut info = ConnectionInfo::default();
        info.engine = EngineKind::Mysql;
        info.method = ConnectionMethod::Tcp;
        info.host = "127.0.0.1".into();
        info.port = 3306;
        info.user = "root".into();
        info.database = Some("school".into());
        info.password = Some("secret".into());
        info
    }

    fn temp_store_path(label: &str) -> std::path::PathBuf {
        std::env::temp_dir()
            .join(format!("ace-query-drafts-test-{label}-{}", Uuid::new_v4()))
            .join("query_drafts.json")
    }

    #[test]
    fn favorite_id_wins_over_fingerprint() {
        let id = Uuid::parse_str("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap();
        let key = query_draft_key(Some(id), &mysql_info());
        assert_eq!(key, "favorite:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    }

    #[test]
    fn ad_hoc_key_is_stable_and_ignores_password_and_database() {
        let mut info = mysql_info();
        let key = query_draft_key(None, &info);
        assert_eq!(key, "fingerprint:mysql|tcp|127.0.0.1|3306|root");

        info.password = Some("other-secret".into());
        info.database = Some("other".into());
        info.name = "Renamed".into();
        assert_eq!(query_draft_key(None, &info), key);
    }

    #[test]
    fn fingerprint_includes_socket_and_ssh_but_not_passwords() {
        let mut info = mysql_info();
        info.method = ConnectionMethod::SshTunnel;
        info.socket_path = Some("/tmp/mysql.sock".into());
        info.ssh = Some(SshOptions {
            host: "bastion.example".into(),
            port: 22,
            user: "ubuntu".into(),
            password: Some("ssh-secret".into()),
            private_key_path: None,
            passphrase: Some("phrase".into()),
            use_ssh_config: true,
            remote_socket_path: None,
        });
        let key = query_draft_key(None, &info);
        assert_eq!(
            key,
            "fingerprint:mysql|ssh|127.0.0.1|3306|root|socket:/tmp/mysql.sock|ssh:bastion.example:22:ubuntu"
        );
        assert!(!key.contains("ssh-secret"));
        assert!(!key.contains("phrase"));
        assert!(!key.contains("secret"));
    }

    #[test]
    fn sqlite_fingerprint_uses_the_file_path() {
        let mut info = ConnectionInfo::default();
        info.engine = EngineKind::Sqlite;
        info.method = ConnectionMethod::Tcp;
        info.host = String::new();
        info.port = 0;
        info.user = String::new();
        info.database = Some(r"E:\data\app.db".into());
        info.password = Some("ignored".into());
        assert_eq!(
            query_draft_key(None, &info),
            r"fingerprint:sqlite|tcp||0||file:E:\data\app.db"
        );
    }

    #[test]
    fn serialize_and_restore_roundtrip() {
        let path = temp_store_path("roundtrip");
        let key = "favorite:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let draft = ConnectionQueryDraft {
            active_tab: 1,
            tabs: vec![
                QueryDraftTab {
                    title: Some("Query 1".into()),
                    sql: "SELECT 1".into(),
                },
                QueryDraftTab {
                    title: None,
                    sql: "SELECT 2".into(),
                },
            ],
        };
        save_connection_draft_to(&path, key, draft.clone()).unwrap();
        let loaded = load_connection_draft_from(&path, key).unwrap().unwrap();
        assert_eq!(loaded, draft);
        assert!(load_connection_draft_from(&path, "fingerprint:missing")
            .unwrap()
            .is_none());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.to_lowercase().contains("password"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_or_empty_store_is_default() {
        let path = temp_store_path("missing");
        let loaded = load_query_drafts_from(&path).unwrap();
        assert_eq!(loaded, QueryDraftStore::default());
        assert!(!path.exists());

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "  ").unwrap();
        let loaded = load_query_drafts_from(&path).unwrap();
        assert_eq!(loaded, QueryDraftStore::default());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
