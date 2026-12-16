use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Engine family — used for driver selection and capability flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    #[default]
    Mysql,
    MariaDb,
    Postgres,
    /// KingbaseES in PostgreSQL-compatible mode (wire protocol + pg_catalog).
    /// Oracle-compatible mode is not supported.
    Kingbase,
    Oracle,
    Sqlite,
}

impl EngineKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Mysql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::Postgres => "PostgreSQL",
            Self::Kingbase => "KingbaseES",
            Self::Oracle => "Oracle",
            Self::Sqlite => "SQLite",
        }
    }

    /// Scheme used in Ace / libpq-style connection URLs.
    pub fn url_scheme(self) -> &'static str {
        match self {
            Self::Mysql => "mysql",
            Self::MariaDb => "mariadb",
            Self::Postgres => "postgres",
            Self::Kingbase => "kingbase",
            Self::Oracle => "oracle",
            Self::Sqlite => "sqlite",
        }
    }

    /// KingbaseES PG-compatible mode uses the same wire protocol, catalogs,
    /// and identifier quoting as PostgreSQL.
    pub fn is_postgres_family(self) -> bool {
        matches!(self, Self::Postgres | Self::Kingbase)
    }

    pub fn default_user(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Kingbase => "system",
            Self::Oracle | Self::Sqlite => "",
            Self::Mysql | Self::MariaDb => "root",
        }
    }

    /// Default database name used when the user leaves the field empty.
    pub fn default_database(self) -> Option<&'static str> {
        match self {
            Self::Postgres => Some("postgres"),
            Self::Kingbase => Some("test"),
            _ => None,
        }
    }
}

/// Mirrors Sequel Ace `SAConnectionType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMethod {
    #[default]
    Tcp,
    Socket,
    SshTunnel,
    AwsIam,
    Vault,
}

impl ConnectionMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tcp => "TCP/IP",
            Self::Socket => "Socket",
            // Short labels match Sequel Ace type tabs (avoid truncation).
            Self::SshTunnel => "SSH",
            Self::AwsIam => "AWS IAM",
            Self::Vault => "Vault",
        }
    }

    pub fn all() -> &'static [ConnectionMethod] {
        &[
            Self::Tcp,
            Self::Socket,
            Self::SshTunnel,
            Self::AwsIam,
            Self::Vault,
        ]
    }

    pub fn for_engine(engine: EngineKind) -> &'static [Self] {
        match engine {
            EngineKind::Oracle => &[Self::Tcp, Self::SshTunnel],
            _ => Self::all(),
        }
    }
}

/// Mirrors Sequel Ace `SAConnectionTimeZoneMode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TimeZoneMode {
    #[default]
    Server,
    System,
    /// IANA / MySQL timezone identifier (e.g. `America/Los_Angeles`, `+00:00`).
    Fixed(String),
}

impl TimeZoneMode {
    pub fn label(&self) -> String {
        match self {
            Self::Server => "Use Server Time Zone".into(),
            Self::System => "Use System Time Zone".into(),
            Self::Fixed(id) if id.is_empty() => "Use Server Time Zone".into(),
            Self::Fixed(id) => id.clone(),
        }
    }

    pub fn mysql_set_value(&self) -> Option<String> {
        match self {
            Self::Server => None,
            Self::System => Some("SYSTEM".into()),
            Self::Fixed(id) if id.trim().is_empty() => None,
            Self::Fixed(id) => Some(id.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SslOptions {
    pub enabled: bool,
    pub ca_cert_path: Option<String>,
    pub client_cert_path: Option<String>,
    pub client_key_path: Option<String>,
    pub verify_server_cert: bool,
    /// Request server RSA public key for caching_sha2_password over non-SSL.
    pub request_rsa_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SshOptions {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    pub private_key_path: Option<String>,
    pub passphrase: Option<String>,
    pub use_ssh_config: bool,
    /// MySQL socket path on the remote side of the tunnel (Sequel Ace).
    pub remote_socket_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AwsAuthOptions {
    pub enabled: bool,
    pub region: Option<String>,
    pub profile: Option<String>,
    pub use_sso: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultOptions {
    pub enabled: bool,
    pub host: Option<String>,
    pub port: u16,
    pub oidc_mount: Option<String>,
    /// Database secrets mount (e.g. `databases_credentials`).
    pub mount_path: Option<String>,
    pub role: Option<String>,
    /// Legacy combined path `<mount>/creds/<role>`.
    pub credentials_path: Option<String>,
}

impl Default for VaultOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            host: None,
            port: 443,
            oidc_mount: Some("oidc".into()),
            mount_path: Some("databases_credentials".into()),
            role: None,
            credentials_path: None,
        }
    }
}

impl VaultOptions {
    pub fn credentials_path_resolved(&self) -> Option<String> {
        if let Some(p) = &self.credentials_path {
            if !p.trim().is_empty() {
                return Some(p.clone());
            }
        }
        match (&self.mount_path, &self.role) {
            (Some(m), Some(r)) if !m.is_empty() && !r.is_empty() => Some(format!(
                "{}/creds/{}",
                m.trim_matches('/'),
                r.trim_matches('/')
            )),
            _ => None,
        }
    }
}

/// Full connection parameters (password may be redacted when persisted).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionInfo {
    pub id: Uuid,
    pub name: String,
    pub engine: EngineKind,
    pub method: ConnectionMethod,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Service name kept for Oracle connections.
    pub database: Option<String>,
    /// PostgreSQL / Kingbase `search_path` (JDBC `currentSchema`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_path: Option<String>,
    pub socket_path: Option<String>,
    pub ssl: SslOptions,
    pub ssh: Option<SshOptions>,
    pub aws: AwsAuthOptions,
    pub vault: VaultOptions,
    pub timezone: TimeZoneMode,
    /// Legacy CSS color string (optional display).
    pub color: Option<String>,
    /// Sequel Ace favorite colour index (0…N, -1 = none).
    pub color_index: i32,
    pub keychain_id: Option<String>,
    /// Mirrors Sequel Ace `useCompression` (default true in favorites decode).
    pub use_compression: bool,
    pub allow_data_local_infile: bool,
    pub enable_cleartext_plugin: bool,
}

impl Default for ConnectionInfo {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            name: String::new(),
            engine: EngineKind::Mysql,
            method: ConnectionMethod::Tcp,
            host: String::new(),
            port: 3306,
            user: String::new(),
            password: None,
            database: None,
            search_path: None,
            socket_path: None,
            ssl: SslOptions::default(),
            ssh: None,
            aws: AwsAuthOptions {
                enabled: false,
                region: None,
                profile: Some("default".into()),
                use_sso: false,
            },
            vault: VaultOptions::default(),
            timezone: TimeZoneMode::Server,
            color: None,
            color_index: -1,
            keychain_id: None,
            use_compression: true,
            allow_data_local_infile: false,
            enable_cleartext_plugin: false,
        }
    }
}

impl ConnectionInfo {
    pub fn mysql_local() -> Self {
        let mut c = Self::default();
        c.name = "localhost".into();
        c.host = "127.0.0.1".into();
        c.user = "root".into();
        c
    }

    pub fn default_port_for_engine(engine: EngineKind) -> u16 {
        match engine {
            EngineKind::Mysql | EngineKind::MariaDb => 3306,
            EngineKind::Postgres => 5432,
            EngineKind::Kingbase => 54321,
            EngineKind::Oracle => 1521,
            EngineKind::Sqlite => 0,
        }
    }

    pub fn display_host(&self) -> &str {
        match self.method {
            ConnectionMethod::Socket => self.socket_path.as_deref().unwrap_or("(default socket)"),
            ConnectionMethod::Vault => self
                .vault
                .host
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(self.host.as_str()),
            _ => {
                if self.host.is_empty() {
                    "127.0.0.1"
                } else {
                    &self.host
                }
            }
        }
    }

    pub fn connection_string(&self) -> String {
        match self.engine {
            EngineKind::Sqlite => {
                format!(
                    "sqlite://{}",
                    self.database.as_deref().unwrap_or(":memory:")
                )
            }
            _ => {
                let db = self.database.as_deref().unwrap_or("");
                format!(
                    "{}://{}@{}:{}/{}",
                    self.engine.url_scheme(),
                    self.user,
                    self.display_host(),
                    self.port,
                    db
                )
            }
        }
    }

    pub fn without_secrets(&self) -> Self {
        let mut c = self.clone();
        c.password = None;
        if let Some(ssh) = c.ssh.as_mut() {
            ssh.password = None;
            ssh.passphrase = None;
        }
        c
    }

    /// Strip newlines and trim — mirrors Sequel Ace `stripInvalidCharacters`.
    pub fn sanitize_inputs(&mut self) {
        fn clean(s: &mut String) {
            *s = s
                .chars()
                .filter(|c| *c != '\n' && *c != '\r')
                .collect::<String>()
                .trim()
                .to_string();
        }
        clean(&mut self.name);
        clean(&mut self.host);
        clean(&mut self.user);
        if let Some(db) = self.database.as_mut() {
            clean(db);
        }
        if let Some(sock) = self.socket_path.as_mut() {
            clean(sock);
        }
    }

    /// Weak gate for enabling Connect (mirrors `canAttemptConnection`).
    pub fn can_attempt_connection(&self) -> bool {
        match self.method {
            ConnectionMethod::Socket => true,
            ConnectionMethod::SshTunnel => {
                let ssh_ok = self
                    .ssh
                    .as_ref()
                    .map(|s| !s.host.trim().is_empty())
                    .unwrap_or(false);
                let remote_sock = self
                    .ssh
                    .as_ref()
                    .and_then(|s| s.remote_socket_path.as_deref())
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                ssh_ok && (!self.host.trim().is_empty() || remote_sock)
            }
            ConnectionMethod::Vault => {
                !self.host.trim().is_empty()
                    && self
                        .vault
                        .host
                        .as_ref()
                        .map(|h| !h.trim().is_empty())
                        .unwrap_or(false)
                    && self.vault.credentials_path_resolved().is_some()
            }
            ConnectionMethod::Tcp | ConnectionMethod::AwsIam => !self.host.trim().is_empty(),
        }
    }
}

/// Sequel Ace default favorite colour palette (PreferenceDefaults.plist).
pub fn favorite_color_rgb(index: i32) -> Option<(u8, u8, u8)> {
    const COLORS: &[(f32, f32, f32)] = &[
        (0.8941, 0.4549, 0.4000), // coral
        (0.9294, 0.6824, 0.4196), // orange
        (0.8902, 0.8353, 0.4667), // yellow
        (0.6863, 0.8431, 0.4667), // green
        (0.4627, 0.7255, 0.9098), // blue
        (0.7922, 0.5961, 0.8784), // purple
        (0.7137, 0.7137, 0.7137), // gray
    ];
    if index < 0 {
        return None;
    }
    COLORS.get(index as usize).map(|(r, g, b)| {
        (
            (r * 255.0).round() as u8,
            (g * 255.0).round() as u8,
            (b * 255.0).round() as u8,
        )
    })
}

pub fn favorite_color_count() -> usize {
    7
}

/// Parse a simple `mysql://user:pass@host:port/db` style URL.
pub fn parse_connection_string(s: &str) -> Result<ConnectionInfo, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty connection string".into());
    }

    let s = s.strip_prefix("jdbc:").unwrap_or(s);
    let (scheme, rest) = s.split_once("://").unwrap_or(("mysql", s));
    let engine = match scheme.to_lowercase().as_str() {
        "mysql" => EngineKind::Mysql,
        "mariadb" => EngineKind::MariaDb,
        "postgres" | "postgresql" => EngineKind::Postgres,
        "kingbase" | "kingbase8" => EngineKind::Kingbase,
        "oracle" => return parse_oracle_url(s),
        "sqlite" => EngineKind::Sqlite,
        other => return Err(format!("unknown scheme: {other}")),
    };

    if engine == EngineKind::Sqlite {
        let path = rest.split_once('?').map(|(path, _)| path).unwrap_or(rest);
        let mut info = ConnectionInfo {
            engine,
            name: "SQLite".into(),
            database: Some(path.to_string()),
            host: String::new(),
            port: 0,
            user: String::new(),
            ..Default::default()
        };
        info.id = Uuid::new_v4();
        return Ok(info);
    }

    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let search_path = parse_search_path_query(query);

    let (auth_host, database) = match rest.split_once('/') {
        Some((left, db)) => {
            let db = db.trim_start_matches('/').to_string();
            (left, if db.is_empty() { None } else { Some(db) })
        }
        None => (rest, None),
    };

    let (user, password, hostport) = if let Some((cred, hp)) = auth_host.split_once('@') {
        if let Some((u, p)) = cred.split_once(':') {
            (u.to_string(), Some(p.to_string()), hp)
        } else {
            (cred.to_string(), None, hp)
        }
    } else {
        (engine.default_user().to_string(), None, auth_host)
    };

    let (host, port) = if let Some((h, p)) = hostport.rsplit_once(':') {
        let port: u16 = p
            .parse()
            .unwrap_or(ConnectionInfo::default_port_for_engine(engine));
        (h.to_string(), port)
    } else {
        (
            hostport.to_string(),
            ConnectionInfo::default_port_for_engine(engine),
        )
    };

    Ok(ConnectionInfo {
        id: Uuid::new_v4(),
        name: format!("{user}@{host}"),
        engine,
        method: ConnectionMethod::Tcp,
        host,
        port,
        user,
        password,
        database,
        search_path,
        ..Default::default()
    })
}

fn parse_oracle_url(input: &str) -> Result<ConnectionInfo, String> {
    let url = url::Url::parse(input).map_err(|error| format!("Invalid Oracle URL: {error}"))?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Oracle URL must use oracle://user:password@host:port/service_name.".into());
    }
    fn decode(value: &str) -> Result<String, String> {
        percent_encoding::percent_decode_str(value)
            .decode_utf8()
            .map(|decoded| decoded.into_owned())
            .map_err(|_| "Oracle URL contains an invalid UTF-8 value.".into())
    }

    let host = url.host_str().unwrap_or_default().to_owned();
    let user = decode(url.username())?;
    let info = ConnectionInfo {
        name: format!("{user}@{host}"),
        engine: EngineKind::Oracle,
        host,
        port: url
            .port()
            .unwrap_or_else(|| ConnectionInfo::default_port_for_engine(EngineKind::Oracle)),
        user,
        password: url.password().map(decode).transpose()?,
        database: Some(decode(url.path().strip_prefix('/').unwrap_or_default())?),
        ..Default::default()
    };
    validate_connection(&info)?;
    Ok(info)
}

fn parse_search_path_query(query: &str) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    for part in query.split('&') {
        let (key, value) = match part.split_once('=') {
            Some((k, v)) => (k, v),
            None => continue,
        };
        match key.to_ascii_lowercase().as_str() {
            "currentschema" | "current_schema" | "search_path" | "searchpath" => {
                let value = value
                    .replace("%2C", ",")
                    .replace("%2c", ",")
                    .replace('+', " ");
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// Validate connection details before attempting connect (Sequel Ace style).
pub fn validate_connection(info: &ConnectionInfo) -> Result<(), String> {
    let mut info = info.clone();
    info.sanitize_inputs();

    if info.engine == EngineKind::Sqlite {
        match &info.database {
            Some(p) if !p.is_empty() => return Ok(()),
            _ => return Err("SQLite database file path is required.".into()),
        }
    }

    if info.engine == EngineKind::Oracle {
        if !ConnectionMethod::for_engine(info.engine).contains(&info.method)
            || info.ssl.enabled
            || info.aws.enabled
            || info.vault.enabled
        {
            return Err("Oracle supports TCP/IP and SSH connections.".into());
        }
        if info.user.is_empty() {
            return Err("Please enter an Oracle user name.".into());
        }
        let service = info.database.as_deref().unwrap_or_default();
        if service.is_empty() {
            return Err("Please enter an Oracle service name.".into());
        }
        if !service
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-$".contains(&byte))
        {
            return Err("Invalid Oracle service name.".into());
        }
        let host = info.host.as_str();
        let ip = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        if (host.is_empty()
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte)))
            && ip.parse::<std::net::IpAddr>().is_err()
        {
            return Err("Please enter a valid Oracle host name.".into());
        }
        if info.port == 0 {
            return Err("Please enter a valid Oracle port.".into());
        }
        if info.ssh.as_ref().is_some_and(|ssh| {
            ssh.remote_socket_path
                .as_deref()
                .is_some_and(|path| !path.trim().is_empty())
        }) {
            return Err("Oracle SSH connections require a database host and port.".into());
        }
    }

    match info.method {
        ConnectionMethod::Tcp | ConnectionMethod::AwsIam => {
            if info.host.is_empty() {
                return Err("Please enter a host name.".into());
            }
        }
        ConnectionMethod::Socket => {}
        ConnectionMethod::SshTunnel => {
            let ssh = info
                .ssh
                .as_ref()
                .ok_or_else(|| "SSH details are required.".to_string())?;
            if ssh.host.trim().is_empty() {
                return Err("Please enter an SSH host name.".into());
            }
            let remote_sock = ssh
                .remote_socket_path
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if info.host.is_empty() && !remote_sock {
                return Err("Please enter a MySQL host name or remote socket.".into());
            }
            if let Some(key) = &ssh.private_key_path {
                let key = key.trim();
                if !key.is_empty() {
                    if key.ends_with(".pub") {
                        return Err("SSH key must be a private key, not a .pub file.".into());
                    }
                    let expanded = expand_tilde(key);
                    if !std::path::Path::new(&expanded).exists() {
                        return Err(format!("SSH key file not found: {expanded}"));
                    }
                }
            }
        }
        ConnectionMethod::Vault => {
            if info
                .vault
                .host
                .as_ref()
                .map(|h| h.trim().is_empty())
                .unwrap_or(true)
            {
                return Err("Please enter a Vault host.".into());
            }
            if info.vault.credentials_path_resolved().is_none() {
                return Err("Please enter Vault mount and role.".into());
            }
            if info.host.is_empty() {
                return Err("Please enter a MySQL host name.".into());
            }
        }
    }

    if info.ssl.enabled {
        for (label, path) in [
            ("SSL key", info.ssl.client_key_path.as_deref()),
            ("SSL certificate", info.ssl.client_cert_path.as_deref()),
            ("SSL CA certificate", info.ssl.ca_cert_path.as_deref()),
        ] {
            if let Some(p) = path {
                let p = p.trim();
                if !p.is_empty() {
                    let expanded = expand_tilde(p);
                    if !std::path::Path::new(&expanded).exists() {
                        return Err(format!("{label} file not found: {expanded}"));
                    }
                }
            }
        }
    }

    Ok(())
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::Path::new(&home).join(rest).display().to_string();
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mysql_url() {
        let c = parse_connection_string("mysql://alice:secret@db.example:3307/app").unwrap();
        assert_eq!(c.user, "alice");
        assert_eq!(c.password.as_deref(), Some("secret"));
        assert_eq!(c.host, "db.example");
        assert_eq!(c.port, 3307);
        assert_eq!(c.database.as_deref(), Some("app"));
    }

    #[test]
    fn parse_sqlite() {
        let c = parse_connection_string("sqlite:///tmp/test.db").unwrap();
        assert_eq!(c.engine, EngineKind::Sqlite);
        assert_eq!(c.database.as_deref(), Some("/tmp/test.db"));
    }

    #[test]
    fn validate_tcp_requires_host() {
        let mut c = ConnectionInfo::default();
        c.method = ConnectionMethod::Tcp;
        assert!(validate_connection(&c).is_err());
        c.host = "127.0.0.1".into();
        assert!(validate_connection(&c).is_ok());
    }

    #[test]
    fn favorite_colors() {
        assert!(favorite_color_rgb(-1).is_none());
        assert_eq!(favorite_color_rgb(0), Some((228, 116, 102)));
        assert_eq!(favorite_color_count(), 7);
    }

    #[test]
    fn parse_postgres_and_mariadb_urls() {
        let pg = parse_connection_string("postgres://alice@db.example/app").unwrap();
        assert_eq!(pg.engine, EngineKind::Postgres);
        assert_eq!(pg.user, "alice");
        assert_eq!(pg.password, None);
        assert_eq!(pg.host, "db.example");
        assert_eq!(pg.port, 5432);
        assert_eq!(pg.database.as_deref(), Some("app"));

        let pg2 = parse_connection_string("postgresql://alice@db.example:55432/app").unwrap();
        assert_eq!(pg2.engine, EngineKind::Postgres);
        assert_eq!(pg2.port, 55432);

        let maria = parse_connection_string("mariadb://bob@127.0.0.1/test").unwrap();
        assert_eq!(maria.engine, EngineKind::MariaDb);
        assert_eq!(maria.port, 3306);
        assert_eq!(maria.user, "bob");
    }

    #[test]
    fn parse_rejects_empty_and_unknown_scheme() {
        assert!(parse_connection_string("").is_err());
        assert!(parse_connection_string("   ").is_err());
        assert!(parse_connection_string("unknown://user@host/db").is_err());
    }

    #[test]
    fn parses_oracle_service_url() {
        let info = parse_connection_string("oracle://scott:p%40ss%2Fword@[::1]/XEPDB1").unwrap();
        assert_eq!(info.engine, EngineKind::Oracle);
        assert_eq!(info.user, "scott");
        assert_eq!(info.password.as_deref(), Some("p@ss/word"));
        assert_eq!(info.host, "[::1]");
        assert_eq!(info.port, 1521);
        assert_eq!(info.database.as_deref(), Some("XEPDB1"));

        for url in [
            "oracle://scott@localhost",
            "oracle://scott@localhost:Array/XEPDB1",
            "oracle://scott@localhost/XEPDB1/other",
            "oracle://localhost/XEPDB1",
        ] {
            assert!(parse_connection_string(url).is_err(), "{url}");
        }
    }

    #[test]
    fn parse_kingbase_jdbc_url_and_search_path() {
        let c = parse_connection_string(
            "jdbc:kingbase8://kingbase.example:54321/app-db?currentSchema=public,sys_catalog",
        )
        .unwrap();
        assert_eq!(c.engine, EngineKind::Kingbase);
        assert_eq!(c.host, "kingbase.example");
        assert_eq!(c.port, 54321);
        assert_eq!(c.database.as_deref(), Some("app-db"));
        assert_eq!(c.search_path.as_deref(), Some("public,sys_catalog"));
        // Engine default username when the URL has no user, not a live account.
        assert_eq!(c.user, EngineKind::Kingbase.default_user());
        assert_eq!(
            ConnectionInfo::default_port_for_engine(EngineKind::Kingbase),
            54321
        );
        assert!(EngineKind::Kingbase.is_postgres_family());
        assert!(!EngineKind::Mysql.is_postgres_family());
        assert_eq!(
            c.connection_string(),
            format!(
                "kingbase://{}@kingbase.example:54321/app-db",
                EngineKind::Kingbase.default_user()
            )
        );

        let c2 = parse_connection_string("kingbase://kbuser@127.0.0.1/test").unwrap();
        assert_eq!(c2.engine, EngineKind::Kingbase);
        assert_eq!(c2.user, "kbuser");
        assert_eq!(c2.port, 54321);
        assert_eq!(c2.search_path, None);
    }

    #[test]
    fn without_secrets_strips_passwords() {
        let mut info = parse_connection_string("mysql://alice:test-pass@db.example/app").unwrap();
        info.ssh = Some(SshOptions {
            host: "bastion.example".into(),
            port: 22,
            user: "jump".into(),
            password: Some("ssh-test-pass".into()),
            private_key_path: Some("C:/keys/id_example".into()),
            passphrase: Some("key-test-pass".into()),
            use_ssh_config: false,
            remote_socket_path: None,
        });
        let redacted = info.without_secrets();
        assert_eq!(info.password.as_deref(), Some("test-pass"));
        assert!(redacted.password.is_none());
        assert!(redacted.ssh.as_ref().unwrap().password.is_none());
        assert!(redacted.ssh.as_ref().unwrap().passphrase.is_none());
        assert_eq!(
            redacted.ssh.as_ref().unwrap().private_key_path.as_deref(),
            Some("C:/keys/id_example")
        );
    }

    #[test]
    fn validate_sqlite_and_ssh_requirements() {
        let mut sqlite = ConnectionInfo::default();
        sqlite.engine = EngineKind::Sqlite;
        assert!(validate_connection(&sqlite).is_err());
        sqlite.database = Some("demo/demo.db".into());
        assert!(validate_connection(&sqlite).is_ok());

        let mut ssh = ConnectionInfo::default();
        ssh.method = ConnectionMethod::SshTunnel;
        ssh.host = "127.0.0.1".into();
        assert!(validate_connection(&ssh).is_err());
        ssh.ssh = Some(SshOptions {
            host: "bastion.example".into(),
            port: 22,
            user: "jump".into(),
            ..SshOptions::default()
        });
        assert!(validate_connection(&ssh).is_ok());
    }

    #[test]
    fn sanitize_inputs_strips_newlines() {
        let mut info = ConnectionInfo::default();
        info.name = "  local\ndb  ".into();
        info.host = "127.0.0.1\r".into();
        info.user = " root ".into();
        info.sanitize_inputs();
        assert_eq!(info.name, "localdb");
        assert_eq!(info.host, "127.0.0.1");
        assert_eq!(info.user, "root");
    }
}
