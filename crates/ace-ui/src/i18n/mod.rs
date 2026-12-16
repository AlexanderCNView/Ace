//! English + Simplified Chinese UI translations for the Ace desktop app.
//!
//! The active locale is process-wide so every window stays in sync. Look up
//! strings with [`t`] / [`tf`] at render time so a language switch takes
//! effect immediately.

mod catalog;
mod locale;

pub use catalog::{translate, Msg};
pub use locale::{system_locale_tag, Locale};

use gpui_kit::SharedString;
use std::sync::atomic::{AtomicU8, Ordering};

const LOCALE_EN: u8 = 0;
const LOCALE_ZH: u8 = 1;

static CURRENT: AtomicU8 = AtomicU8::new(LOCALE_EN);

fn locale_to_code(locale: Locale) -> u8 {
    match locale {
        Locale::English => LOCALE_EN,
        Locale::ChineseSimplified => LOCALE_ZH,
    }
}

fn code_to_locale(code: u8) -> Locale {
    match code {
        LOCALE_ZH => Locale::ChineseSimplified,
        _ => Locale::English,
    }
}

/// Currently active UI locale.
pub fn current_locale() -> Locale {
    code_to_locale(CURRENT.load(Ordering::Relaxed))
}

/// Set the process-wide UI locale (does not persist by itself).
pub fn set_current_locale(locale: Locale) {
    CURRENT.store(locale_to_code(locale), Ordering::Relaxed);
}

/// Resolve `settings.general.language` against the OS locale and activate it.
pub fn init_from_setting(saved: &str) {
    set_current_locale(Locale::resolve(saved, &system_locale_tag()));
}

/// Persist an explicit language choice to `settings.toml`.
pub fn persist_locale(locale: Locale) {
    persist_language_setting(locale.id());
}

/// Persist `general.language` (`system`, `en`, or `zh-Hans`) and activate it.
pub fn persist_language_setting(setting: &str) {
    set_current_locale(Locale::resolve(setting, &system_locale_tag()));
    match ace_store::load_settings() {
        Ok(mut settings) => {
            settings.general.language = setting.to_string();
            if let Err(err) = ace_store::save_settings(&settings) {
                tracing::warn!("failed to save language setting: {err}");
            }
        }
        Err(err) => tracing::warn!("failed to load settings while saving language: {err}"),
    }
}

/// Translate `msg` in the current locale as a GPUI [`SharedString`].
pub fn t(msg: Msg) -> SharedString {
    SharedString::from(translate(current_locale(), msg))
}

/// Translate `msg` in the current locale as a `&str`.
pub fn t_str(msg: Msg) -> &'static str {
    translate(current_locale(), msg)
}

/// Translate `msg` and replace `{name}` placeholders.
///
/// Placeholders that are not listed in `args` are left unchanged.
pub fn tf(msg: Msg, args: &[(&str, &str)]) -> String {
    interpolate(t_str(msg), args)
}

/// [`tf`] wrapped as a [`SharedString`].
pub fn t_fmt(msg: Msg, args: &[(&str, &str)]) -> SharedString {
    SharedString::from(tf(msg, args))
}

/// Single-pass substitution: substituted values are never treated as placeholders again; argument order does not matter.
fn interpolate(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let value = rest.find('}').and_then(|end| {
            let key = &rest[1..end];
            args.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (end, *value))
        });
        match value {
            Some((end, value)) => {
                out.push_str(value);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Localized label for a connection method tab.
pub fn connection_method_label(method: ace_core::ConnectionMethod) -> SharedString {
    t(match method {
        ace_core::ConnectionMethod::Tcp => Msg::MethodTcp,
        ace_core::ConnectionMethod::Socket => Msg::MethodSocket,
        ace_core::ConnectionMethod::SshTunnel => Msg::MethodSsh,
        ace_core::ConnectionMethod::AwsIam => Msg::MethodAwsIam,
        ace_core::ConnectionMethod::Vault => Msg::MethodVault,
    })
}

/// Localized timezone mode label. Fixed identifiers are shown as-is.
pub fn timezone_label(mode: &ace_core::TimeZoneMode) -> String {
    match mode {
        ace_core::TimeZoneMode::Server => t_str(Msg::UseServerTimeZone).to_string(),
        ace_core::TimeZoneMode::System => t_str(Msg::UseSystemTimeZone).to_string(),
        ace_core::TimeZoneMode::Fixed(id) if id.is_empty() => {
            t_str(Msg::UseServerTimeZone).to_string()
        }
        ace_core::TimeZoneMode::Fixed(id) => id.clone(),
    }
}

/// Map an English `validate_connection` error (and similar form errors) into
/// the current locale. Unknown messages are returned unchanged.
pub fn localize_form_error(message: &str) -> String {
    localize_form_error_in(current_locale(), message)
}

fn localize_form_error_in(locale: Locale, message: &str) -> String {
    const EXACT: &[(&str, Msg)] = &[
        (
            "SQLite database file path is required.",
            Msg::SqlitePathRequired,
        ),
        ("Please enter a host name.", Msg::PleaseEnterHostName),
        (
            "Oracle supports TCP/IP and SSH connections.",
            Msg::OracleConnectionMethodError,
        ),
        (
            "Please enter an Oracle user name.",
            Msg::OracleUsernameRequired,
        ),
        (
            "Please enter an Oracle service name.",
            Msg::OracleServiceRequired,
        ),
        ("Invalid Oracle service name.", Msg::OracleServiceInvalid),
        (
            "Please enter a valid Oracle host name.",
            Msg::OracleHostInvalid,
        ),
        ("Please enter a valid Oracle port.", Msg::OraclePortInvalid),
        (
            "Oracle SSH connections require a database host and port.",
            Msg::OracleSshDestinationRequired,
        ),
        ("SSH details are required.", Msg::SshDetailsRequired),
        (
            "Please enter an SSH host name.",
            Msg::PleaseEnterSshHostName,
        ),
        (
            "Please enter a MySQL host name or remote socket.",
            Msg::PleaseEnterMysqlHostOrRemoteSocket,
        ),
        (
            "SSH key must be a private key, not a .pub file.",
            Msg::SshKeyMustBePrivate,
        ),
        ("Please enter a Vault host.", Msg::PleaseEnterVaultHost),
        (
            "Please enter Vault mount and role.",
            Msg::PleaseEnterVaultMountAndRole,
        ),
        (
            "Please enter a MySQL host name.",
            Msg::PleaseEnterMysqlHostName,
        ),
        ("Name is required", Msg::NameIsRequired),
        ("SQLite path is required", Msg::SqlitePathIsRequired),
        ("Host is required", Msg::HostIsRequired),
        ("User is required", Msg::UserIsRequired),
    ];
    for (en, msg) in EXACT {
        if message == *en {
            return translate(locale, *msg).to_string();
        }
    }

    const PREFIXES: &[(&str, Msg)] = &[
        ("SSH key file not found: ", Msg::SshKeyFileNotFound),
        ("SSL key file not found: ", Msg::SslKeyFileNotFound),
        ("SSL certificate file not found: ", Msg::SslCertFileNotFound),
        (
            "SSL CA certificate file not found: ",
            Msg::SslCaFileNotFound,
        ),
    ];
    for (prefix, msg) in PREFIXES {
        if let Some(path) = message.strip_prefix(prefix) {
            return interpolate(translate(locale, *msg), &[("path", path)]);
        }
    }
    message.to_string()
}

/// Display label for a content-filter operator in the current locale.
pub fn filter_op_label(op: ace_sql::FilterOp) -> String {
    filter_op_label_in(current_locale(), op).to_string()
}

fn filter_op_label_in(locale: Locale, op: ace_sql::FilterOp) -> &'static str {
    use ace_sql::FilterOp::*;
    match op {
        Eq => "=",
        Neq => "!=",
        Gt => ">",
        Gte => ">=",
        Lt => "<",
        Lte => "<=",
        Contains => translate(locale, Msg::FilterContains),
        BeginsWith => translate(locale, Msg::FilterBeginsWith),
        EndsWith => translate(locale, Msg::FilterEndsWith),
        Like => "LIKE",
        NotLike => "NOT LIKE",
        In => "IN",
        IsNull => "IS NULL",
        IsNotNull => "IS NOT NULL",
        NotIn => "NOT IN",
        Between => "BETWEEN",
        Regexp => "REGEXP",
    }
}

const FILTER_OP_ORDER: &[ace_sql::FilterOp] = &[
    ace_sql::FilterOp::Eq,
    ace_sql::FilterOp::Neq,
    ace_sql::FilterOp::Gt,
    ace_sql::FilterOp::Gte,
    ace_sql::FilterOp::Lt,
    ace_sql::FilterOp::Lte,
    ace_sql::FilterOp::Contains,
    ace_sql::FilterOp::BeginsWith,
    ace_sql::FilterOp::EndsWith,
    ace_sql::FilterOp::Like,
    ace_sql::FilterOp::NotLike,
    ace_sql::FilterOp::In,
    ace_sql::FilterOp::IsNull,
    ace_sql::FilterOp::IsNotNull,
    ace_sql::FilterOp::NotIn,
    ace_sql::FilterOp::Between,
    ace_sql::FilterOp::Regexp,
];

/// All content-filter operators in display order, with localized labels.
pub fn filter_ops_localized() -> Vec<(String, ace_sql::FilterOp)> {
    FILTER_OP_ORDER
        .iter()
        .copied()
        .map(|op| (filter_op_label(op), op))
        .collect()
}

/// Recover a filter operator from a (possibly translated) dropdown label.
pub fn filter_op_by_label(label: &str) -> ace_sql::FilterOp {
    for locale in Locale::ALL {
        for op in FILTER_OP_ORDER {
            if filter_op_label_in(locale, *op) == label {
                return *op;
            }
        }
    }
    ace_sql::FilterOp::Eq
}

/// True if `label` is the Custom WHERE sentinel in any shipped language.
pub fn is_custom_where(label: &str) -> bool {
    Locale::ALL
        .iter()
        .any(|locale| translate(*locale, Msg::CustomWhere) == label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(s: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'{' {
                if let Some(end) = s[i + 1..].find('}') {
                    let name = &s[i + 1..i + 1 + end];
                    if !name.is_empty()
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    {
                        out.push(name);
                    }
                    i += 1 + end + 1;
                    continue;
                }
            }
            i += 1;
        }
        out.sort_unstable();
        out
    }

    #[test]
    fn both_language_maps_have_the_same_keys() {
        // The catalog macro emits one arm per Msg in both languages, so the
        // key sets are identical by construction. Assert the public list is
        // complete and unique as a regression guard.
        let mut keys: Vec<_> = Msg::ALL.iter().map(|m| m.key()).collect();
        let original_len = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), original_len);
        assert!(!keys.is_empty());
        assert_eq!(
            translate(Locale::English, Msg::ConfirmUpdate),
            "Confirm Update"
        );
        assert_eq!(
            translate(Locale::ChineseSimplified, Msg::ConfirmUpdate),
            "确认更新"
        );
    }

    #[test]
    fn english_and_chinese_placeholder_names_match() {
        for msg in Msg::ALL {
            let en = placeholders(translate(Locale::English, *msg));
            let zh = placeholders(translate(Locale::ChineseSimplified, *msg));
            assert_eq!(en, zh, "placeholder mismatch for {}", msg.key());
            assert!(
                !translate(Locale::English, *msg).is_empty(),
                "{} English empty",
                msg.key()
            );
            assert!(
                !translate(Locale::ChineseSimplified, *msg).is_empty(),
                "{} Chinese empty",
                msg.key()
            );
        }
    }

    #[test]
    fn interpolate_does_not_expand_substituted_values() {
        assert_eq!(
            interpolate("{a} {b} {c", &[("a", "{b}"), ("b", "x")]),
            "{b} x {c"
        );
    }

    #[test]
    fn interpolate_replaces_named_placeholders() {
        let previous = current_locale();
        set_current_locale(Locale::English);
        assert_eq!(
            tf(
                Msg::RowsOfTotal,
                &[("start", "1"), ("end", "10"), ("total", "50")]
            ),
            "1–10 of 50 rows"
        );
        set_current_locale(Locale::ChineseSimplified);
        assert_eq!(
            tf(
                Msg::RowsOfTotal,
                &[("start", "1"), ("end", "10"), ("total", "50")]
            ),
            "1–10 / 共 50 行"
        );
        set_current_locale(previous);
    }

    #[test]
    fn locale_switch_changes_t_lookup() {
        let previous = current_locale();
        set_current_locale(Locale::English);
        assert_eq!(t_str(Msg::Connect), "Connect");
        set_current_locale(Locale::ChineseSimplified);
        assert_eq!(t_str(Msg::Connect), "连接");
        set_current_locale(previous);
    }

    #[test]
    fn form_error_localization_and_fallback() {
        let en = localize_form_error_in(Locale::English, "Please enter a host name.");
        let zh = localize_form_error_in(Locale::ChineseSimplified, "Please enter a host name.");
        assert_eq!(en, "Please enter a host name.");
        assert_eq!(zh, "请输入主机名。");

        let zh_path = localize_form_error_in(
            Locale::ChineseSimplified,
            "SSH key file not found: /tmp/id_ed25519",
        );
        assert_eq!(zh_path, "找不到 SSH 密钥文件：/tmp/id_ed25519");

        let unknown = localize_form_error_in(Locale::ChineseSimplified, "weird driver error");
        assert_eq!(unknown, "weird driver error");
    }

    #[test]
    fn filter_op_labels_roundtrip_in_both_languages() {
        let previous = current_locale();
        for locale in Locale::ALL {
            set_current_locale(locale);
            for op in FILTER_OP_ORDER {
                let label = filter_op_label(*op);
                assert_eq!(filter_op_by_label(&label), *op, "{locale:?} {op:?}");
            }
        }
        // Cross-locale: a Chinese label is still recognized after switching away.
        set_current_locale(Locale::ChineseSimplified);
        let contains_zh = filter_op_label(ace_sql::FilterOp::Contains);
        set_current_locale(Locale::English);
        assert_eq!(
            filter_op_by_label(&contains_zh),
            ace_sql::FilterOp::Contains
        );
        assert_eq!(filter_op_by_label("contains"), ace_sql::FilterOp::Contains);
        set_current_locale(previous);
    }

    #[test]
    fn custom_where_recognized_in_both_languages() {
        assert!(is_custom_where("Custom WHERE"));
        assert!(is_custom_where("自定义 WHERE"));
        assert!(!is_custom_where("id"));
    }
}
