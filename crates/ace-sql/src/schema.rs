//! Dialect-aware table/column option schema, server catalogs, and form values.
//!
//! The UI renders create-table and add/alter-column forms from this schema so
//! MySQL/MariaDB, PostgreSQL, and SQLite do not share a hardcoded MySQL-shaped
//! form. Dropdown values come from a server catalog when available, with a
//! static fallback if the catalog query fails.

use ace_core::EngineKind;
use ace_driver::meta::ColumnMeta;
use ace_driver::result::QueryResult;

/// Sentinel value meaning "use the inherited / server default".
pub const DEFAULT_OPTION: &str = "";
/// Sentinel value for a free-form type not in the dialect's type list.
pub const CUSTOM_TYPE_OPTION: &str = "__custom__";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TableOptionId {
    Name,
    Engine,
    Charset,
    Collation,
    Comment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColumnOptionId {
    Name,
    DataType,
    CustomType,
    Length,
    Unsigned,
    Zerofill,
    Charset,
    Collation,
    Nullable,
    AutoIncrement,
    Default,
    OnUpdateCurrentTimestamp,
    Comment,
    PrimaryKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionWidgetKind {
    Text,
    Dropdown,
    Checkbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptionField<Id> {
    pub id: Id,
    pub widget: OptionWidgetKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacterSetInfo {
    pub name: String,
    pub description: Option<String>,
    pub default_collation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollationInfo {
    pub name: String,
    pub charset: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogSource {
    Server,
    Fallback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdlCatalog {
    pub engine: EngineKind,
    pub character_sets: Vec<CharacterSetInfo>,
    pub collations: Vec<CollationInfo>,
    pub table_engines: Vec<String>,
    pub default_charset: Option<String>,
    pub default_collation: Option<String>,
    pub default_engine: Option<String>,
    pub source: CatalogSource,
}

impl DdlCatalog {
    pub fn fallback(engine: EngineKind) -> Self {
        match engine {
            EngineKind::Mysql | EngineKind::MariaDb => mysql_fallback_catalog(engine),
            EngineKind::Postgres | EngineKind::Kingbase => postgres_fallback_catalog(),
            EngineKind::Sqlite => sqlite_fallback_catalog(),
            EngineKind::Oracle => Self {
                engine,
                character_sets: Vec::new(),
                collations: Vec::new(),
                table_engines: Vec::new(),
                default_charset: None,
                default_collation: None,
                default_engine: None,
                source: CatalogSource::Fallback,
            },
        }
    }

    pub fn is_mysql_family(&self) -> bool {
        is_mysql_family(self.engine)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogQueryKind {
    CharacterSets,
    Collations,
    Engines,
    Defaults,
}

/// SQL used to populate a [`DdlCatalog`] from a live server.
/// Empty for engines that have no server catalog (SQLite).
pub fn catalog_queries(engine: EngineKind) -> Vec<(CatalogQueryKind, String)> {
    match engine {
        EngineKind::Mysql | EngineKind::MariaDb => vec![
            (
                CatalogQueryKind::CharacterSets,
                "SHOW CHARACTER SET".to_string(),
            ),
            (CatalogQueryKind::Collations, "SHOW COLLATION".to_string()),
            (CatalogQueryKind::Engines, "SHOW ENGINES".to_string()),
            (
                CatalogQueryKind::Defaults,
                "SELECT @@character_set_database AS charset, \
                 @@collation_database AS collation, \
                 @@default_storage_engine AS engine"
                    .to_string(),
            ),
        ],
        EngineKind::Postgres | EngineKind::Kingbase => vec![(
            CatalogQueryKind::Collations,
            "SELECT collname AS collation, \
             CASE WHEN collencoding = -1 THEN '' ELSE pg_encoding_to_char(collencoding) END AS charset, \
             CASE WHEN collname IN ('default', 'C', 'POSIX') THEN 'Yes' ELSE 'No' END AS is_default \
             FROM pg_collation \
             WHERE collisvisible \
               AND (collencoding = -1 \
                    OR collencoding = (SELECT encoding FROM pg_database WHERE datname = current_database())) \
             ORDER BY collname"
                .to_string(),
        )],
        EngineKind::Sqlite | EngineKind::Oracle => Vec::new(),
    }
}

pub fn apply_catalog_result(
    catalog: &mut DdlCatalog,
    kind: CatalogQueryKind,
    result: &QueryResult,
) -> bool {
    match kind {
        CatalogQueryKind::CharacterSets => {
            let rows = parse_character_sets(result);
            if rows.is_empty() {
                return false;
            }
            catalog.character_sets = rows;
            catalog.source = CatalogSource::Server;
            true
        }
        CatalogQueryKind::Collations => {
            let rows = parse_collations(result);
            if rows.is_empty() {
                return false;
            }
            catalog.collations = rows;
            catalog.source = CatalogSource::Server;
            true
        }
        CatalogQueryKind::Engines => {
            let rows = parse_engines(result);
            if rows.is_empty() {
                return false;
            }
            catalog.table_engines = rows;
            if catalog.default_engine.is_none() {
                catalog.default_engine = parse_default_engine(result);
            }
            catalog.source = CatalogSource::Server;
            true
        }
        CatalogQueryKind::Defaults => {
            if let Some((charset, collation, engine)) = parse_defaults(result) {
                if charset.is_some() {
                    catalog.default_charset = charset;
                }
                if collation.is_some() {
                    catalog.default_collation = collation;
                }
                if engine.is_some() {
                    catalog.default_engine = engine;
                }
                catalog.source = CatalogSource::Server;
                true
            } else {
                false
            }
        }
    }
}

pub fn filter_collations<'a>(
    catalog: &'a DdlCatalog,
    charset: Option<&str>,
) -> Vec<&'a CollationInfo> {
    let Some(charset) = charset.map(str::trim).filter(|s| !s.is_empty()) else {
        return catalog.collations.iter().collect();
    };
    catalog
        .collations
        .iter()
        .filter(|c| c.charset.eq_ignore_ascii_case(charset))
        .collect()
}

pub fn default_collation_for(catalog: &DdlCatalog, charset: Option<&str>) -> Option<String> {
    let charset = charset.map(str::trim).filter(|s| !s.is_empty())?;
    if let Some(cs) = catalog
        .character_sets
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(charset))
    {
        if let Some(def) = cs.default_collation.as_ref().filter(|s| !s.is_empty()) {
            return Some(def.clone());
        }
    }
    filter_collations(catalog, Some(charset))
        .into_iter()
        .find(|c| c.is_default)
        .map(|c| c.name.clone())
        .or_else(|| {
            filter_collations(catalog, Some(charset))
                .first()
                .map(|c| c.name.clone())
        })
}

pub fn charset_for_collation(catalog: &DdlCatalog, collation: &str) -> Option<String> {
    catalog
        .collations
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(collation))
        .map(|c| c.charset.clone())
}

pub fn table_option_schema(engine: EngineKind) -> Vec<OptionField<TableOptionId>> {
    let mut fields = vec![OptionField {
        id: TableOptionId::Name,
        widget: OptionWidgetKind::Text,
    }];
    if is_mysql_family(engine) {
        fields.push(OptionField {
            id: TableOptionId::Engine,
            widget: OptionWidgetKind::Dropdown,
        });
        fields.push(OptionField {
            id: TableOptionId::Charset,
            widget: OptionWidgetKind::Dropdown,
        });
        fields.push(OptionField {
            id: TableOptionId::Collation,
            widget: OptionWidgetKind::Dropdown,
        });
        fields.push(OptionField {
            id: TableOptionId::Comment,
            widget: OptionWidgetKind::Text,
        });
    } else if engine.is_postgres_family() {
        fields.push(OptionField {
            id: TableOptionId::Comment,
            widget: OptionWidgetKind::Text,
        });
    }
    fields
}

pub fn table_option_visible(engine: EngineKind, id: TableOptionId) -> bool {
    table_option_schema(engine).iter().any(|f| f.id == id)
}

pub fn column_option_schema(engine: EngineKind) -> Vec<OptionField<ColumnOptionId>> {
    let mut fields = vec![
        OptionField {
            id: ColumnOptionId::Name,
            widget: OptionWidgetKind::Text,
        },
        OptionField {
            id: ColumnOptionId::DataType,
            widget: OptionWidgetKind::Dropdown,
        },
        OptionField {
            id: ColumnOptionId::CustomType,
            widget: OptionWidgetKind::Text,
        },
        OptionField {
            id: ColumnOptionId::Length,
            widget: OptionWidgetKind::Text,
        },
    ];
    if is_mysql_family(engine) {
        fields.push(OptionField {
            id: ColumnOptionId::Unsigned,
            widget: OptionWidgetKind::Checkbox,
        });
        fields.push(OptionField {
            id: ColumnOptionId::Zerofill,
            widget: OptionWidgetKind::Checkbox,
        });
        fields.push(OptionField {
            id: ColumnOptionId::Charset,
            widget: OptionWidgetKind::Dropdown,
        });
        fields.push(OptionField {
            id: ColumnOptionId::Collation,
            widget: OptionWidgetKind::Dropdown,
        });
    } else if engine.is_postgres_family() || engine == EngineKind::Sqlite {
        fields.push(OptionField {
            id: ColumnOptionId::Collation,
            widget: OptionWidgetKind::Dropdown,
        });
    }
    if engine != EngineKind::Oracle {
        fields.push(OptionField {
            id: ColumnOptionId::Default,
            widget: OptionWidgetKind::Text,
        });
    }
    if engine != EngineKind::Sqlite {
        fields.push(OptionField {
            id: ColumnOptionId::Comment,
            widget: OptionWidgetKind::Text,
        });
    }
    fields.push(OptionField {
        id: ColumnOptionId::Nullable,
        widget: OptionWidgetKind::Checkbox,
    });
    if engine != EngineKind::Oracle {
        fields.push(OptionField {
            id: ColumnOptionId::AutoIncrement,
            widget: OptionWidgetKind::Checkbox,
        });
    }
    if is_mysql_family(engine) {
        fields.push(OptionField {
            id: ColumnOptionId::OnUpdateCurrentTimestamp,
            widget: OptionWidgetKind::Checkbox,
        });
    }
    if engine != EngineKind::Oracle {
        fields.push(OptionField {
            id: ColumnOptionId::PrimaryKey,
            widget: OptionWidgetKind::Checkbox,
        });
    }
    fields
}

pub fn column_option_visible(engine: EngineKind, id: ColumnOptionId, data_type: &str) -> bool {
    if !column_option_schema(engine).iter().any(|f| f.id == id) {
        return false;
    }
    let typ = normalize_type_name(data_type).to_ascii_lowercase();
    if typ == CUSTOM_TYPE_OPTION {
        return matches!(
            id,
            ColumnOptionId::Name
                | ColumnOptionId::DataType
                | ColumnOptionId::CustomType
                | ColumnOptionId::Length
                | ColumnOptionId::Nullable
                | ColumnOptionId::Default
                | ColumnOptionId::Comment
                | ColumnOptionId::PrimaryKey
                | ColumnOptionId::Charset
                | ColumnOptionId::Collation
                | ColumnOptionId::Unsigned
                | ColumnOptionId::Zerofill
                | ColumnOptionId::AutoIncrement
                | ColumnOptionId::OnUpdateCurrentTimestamp
        ) && (id != ColumnOptionId::Charset || is_mysql_family(engine))
            && (id != ColumnOptionId::Unsigned || is_mysql_family(engine))
            && (id != ColumnOptionId::Zerofill || is_mysql_family(engine))
            && (id != ColumnOptionId::OnUpdateCurrentTimestamp || is_mysql_family(engine))
            && (id != ColumnOptionId::Comment || engine != EngineKind::Sqlite);
    }
    match id {
        ColumnOptionId::CustomType => typ == CUSTOM_TYPE_OPTION,
        ColumnOptionId::Length => type_accepts_length(engine, &typ),
        ColumnOptionId::Unsigned => {
            is_mysql_family(engine) && type_is_numeric(engine, &typ) && typ != "bit"
        }
        ColumnOptionId::Zerofill => {
            is_mysql_family(engine) && type_is_numeric(engine, &typ) && typ != "bit"
        }
        ColumnOptionId::Charset => is_mysql_family(engine) && type_is_string(engine, &typ),
        ColumnOptionId::Collation => type_accepts_collation(engine, &typ),
        ColumnOptionId::AutoIncrement => type_accepts_auto_increment(engine, &typ),
        ColumnOptionId::OnUpdateCurrentTimestamp => {
            is_mysql_family(engine) && matches!(typ.as_str(), "timestamp" | "datetime")
        }
        ColumnOptionId::Comment => engine != EngineKind::Sqlite,
        _ => true,
    }
}

pub fn data_types(engine: EngineKind) -> &'static [&'static str] {
    match engine {
        EngineKind::Mysql | EngineKind::MariaDb => MYSQL_TYPES,
        EngineKind::Postgres | EngineKind::Kingbase => POSTGRES_TYPES,
        EngineKind::Sqlite => SQLITE_TYPES,
        EngineKind::Oracle => ORACLE_TYPES,
    }
}

pub fn is_mysql_family(engine: EngineKind) -> bool {
    matches!(engine, EngineKind::Mysql | EngineKind::MariaDb)
}

/// Kind of parenthesized length or precision modifier a SQL type accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthSpec {
    /// Type does not accept a length or precision modifier (e.g. `INT`, `TEXT`, `UUID`).
    None,
    /// Character or byte length (e.g. `VARCHAR(255)`, `VARBINARY(64)`).
    CharLen,
    /// Bit length (e.g. `BIT(8)`, `VARBIT(16)`).
    BitLen,
    /// Numeric precision and optional scale (e.g. `DECIMAL(10,2)`).
    PrecisionScale,
    /// Fractional seconds precision with an upper bound (e.g. `TIMESTAMP(6)`).
    FractionalSeconds { max: u8 },
    /// Comma-separated enum/set member list (e.g. `ENUM('a','b')`).
    EnumValues,
    /// MySQL `YEAR` display width.
    Year,
    /// Free-form custom/extension type whose length semantics are unknown to the
    /// built-in schema (e.g. `VECTOR(1536)`).
    Custom,
}

impl LengthSpec {
    pub fn accepts_length(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Self::CharLen => "255",
            Self::BitLen => "8",
            Self::PrecisionScale => "10,2",
            Self::FractionalSeconds { .. } => "6",
            Self::EnumValues => "'value1','value2'",
            Self::Year => "4",
            Self::None | Self::Custom => "",
        }
    }

    /// Sanitize a length/precision string for DDL emission, dropping invalid
    /// leftover values (e.g. VARCHAR's `255` applied to `TIMESTAMP`).
    pub fn sanitize(self, length: &str) -> Option<String> {
        let trimmed = length.trim();
        if trimmed.is_empty() {
            return None;
        }
        match self {
            Self::None => None,
            Self::FractionalSeconds { max } => match trimmed.parse::<u8>() {
                Ok(n) if n <= max => Some(trimmed.to_string()),
                _ => None,
            },
            Self::CharLen
            | Self::BitLen
            | Self::PrecisionScale
            | Self::EnumValues
            | Self::Year
            | Self::Custom => Some(trimmed.to_string()),
        }
    }
}

pub fn type_length_spec(engine: EngineKind, data_type: &str) -> LengthSpec {
    let raw = data_type.trim();
    if raw.is_empty() {
        return LengthSpec::None;
    }
    if raw == CUSTOM_TYPE_OPTION {
        return LengthSpec::Custom;
    }
    let typ = normalize_type_name(raw).to_ascii_lowercase();
    let known_with_length = match engine {
        EngineKind::Oracle => match typ.as_str() {
            "char" | "varchar2" | "nchar" | "nvarchar2" | "raw" => Some(LengthSpec::CharLen),
            "number" | "float" => Some(LengthSpec::PrecisionScale),
            "timestamp"
            | "timestamptz"
            | "timestamp with time zone"
            | "timestamp with local time zone" => Some(LengthSpec::FractionalSeconds { max: 9 }),
            _ => None,
        },
        EngineKind::Mysql | EngineKind::MariaDb => match typ.as_str() {
            "char" | "varchar" | "nvarchar" | "binary" | "varbinary" => Some(LengthSpec::CharLen),
            "bit" => Some(LengthSpec::BitLen),
            "decimal" | "dec" | "numeric" | "fixed" | "float" | "double" | "double precision"
            | "real" => Some(LengthSpec::PrecisionScale),
            "enum" | "set" => Some(LengthSpec::EnumValues),
            "time" | "datetime" | "timestamp" => Some(LengthSpec::FractionalSeconds { max: 6 }),
            "year" => Some(LengthSpec::Year),
            _ => None,
        },
        EngineKind::Postgres | EngineKind::Kingbase => match typ.as_str() {
            "char" | "character" | "varchar" | "character varying" | "varcharbyte"
            | "bpcharbyte" | "varchar2" | "nvarchar" | "nvarchar2" => Some(LengthSpec::CharLen),
            "bit" | "bit varying" | "varbit" => Some(LengthSpec::BitLen),
            "numeric" | "decimal" => Some(LengthSpec::PrecisionScale),
            "time"
            | "timetz"
            | "time without time zone"
            | "time with time zone"
            | "timestamp"
            | "timestamptz"
            | "timestamp without time zone"
            | "timestamp with time zone"
            | "datetime"
            | "interval" => Some(LengthSpec::FractionalSeconds { max: 6 }),
            _ => None,
        },
        EngineKind::Sqlite => match typ.as_str() {
            "varchar" | "char" | "character" | "nvarchar" => Some(LengthSpec::CharLen),
            "decimal" | "numeric" => Some(LengthSpec::PrecisionScale),
            _ => None,
        },
    };
    if let Some(spec) = known_with_length {
        return spec;
    }
    if is_known_lengthless_type(engine, &typ) {
        LengthSpec::None
    } else {
        LengthSpec::Custom
    }
}

fn is_known_lengthless_type(engine: EngineKind, lower_type: &str) -> bool {
    if data_types(engine)
        .iter()
        .any(|t| t.eq_ignore_ascii_case(lower_type))
    {
        return true;
    }
    matches!(
        lower_type,
        "int"
            | "int1"
            | "int2"
            | "int4"
            | "int8"
            | "integer"
            | "tinyint"
            | "smallint"
            | "mediumint"
            | "bigint"
            | "serial"
            | "smallserial"
            | "bigserial"
            | "bool"
            | "boolean"
            | "float4"
            | "float8"
            | "real"
            | "double precision"
            | "money"
            | "date"
            | "text"
            | "tinytext"
            | "mediumtext"
            | "longtext"
            | "clob"
            | "blob"
            | "tinyblob"
            | "mediumblob"
            | "longblob"
            | "bytea"
            | "json"
            | "jsonb"
            | "uuid"
            | "xml"
            | "cidr"
            | "inet"
            | "macaddr"
            | "tsvector"
            | "tsquery"
            | "geometry"
            | "point"
            | "linestring"
            | "polygon"
            | "multipoint"
            | "multilinestring"
            | "multipolygon"
            | "geometrycollection"
    )
}

pub fn type_accepts_length(engine: EngineKind, data_type: &str) -> bool {
    type_length_spec(engine, data_type).accepts_length()
}

pub fn type_is_numeric(engine: EngineKind, data_type: &str) -> bool {
    let typ = normalize_type_name(data_type).to_ascii_lowercase();
    match engine {
        EngineKind::Oracle => matches!(
            typ.as_str(),
            "number" | "float" | "binary_float" | "binary_double"
        ),
        EngineKind::Mysql | EngineKind::MariaDb => matches!(
            typ.as_str(),
            "tinyint"
                | "smallint"
                | "mediumint"
                | "int"
                | "integer"
                | "bigint"
                | "float"
                | "double"
                | "double precision"
                | "real"
                | "decimal"
                | "dec"
                | "numeric"
                | "fixed"
                | "bit"
                | "serial"
        ),
        EngineKind::Postgres | EngineKind::Kingbase => matches!(
            typ.as_str(),
            "smallint"
                | "integer"
                | "int"
                | "int2"
                | "int4"
                | "int8"
                | "bigint"
                | "smallserial"
                | "serial"
                | "bigserial"
                | "decimal"
                | "numeric"
                | "real"
                | "double precision"
                | "float4"
                | "float8"
                | "money"
        ),
        EngineKind::Sqlite => matches!(
            typ.as_str(),
            "integer" | "int" | "real" | "numeric" | "decimal" | "float" | "double" | "boolean"
        ),
    }
}

pub fn type_is_string(engine: EngineKind, data_type: &str) -> bool {
    let typ = normalize_type_name(data_type).to_ascii_lowercase();
    match engine {
        EngineKind::Oracle => matches!(
            typ.as_str(),
            "char" | "nchar" | "varchar2" | "nvarchar2" | "clob" | "nclob"
        ),
        EngineKind::Mysql | EngineKind::MariaDb => matches!(
            typ.as_str(),
            "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
        ),
        EngineKind::Postgres | EngineKind::Kingbase => matches!(
            typ.as_str(),
            "char"
                | "character"
                | "varchar"
                | "character varying"
                | "text"
                | "name"
                | "citext"
                | "bpchar"
        ),
        EngineKind::Sqlite => matches!(
            typ.as_str(),
            "text" | "varchar" | "char" | "character" | "nvarchar" | "clob"
        ),
    }
}

pub fn type_accepts_collation(engine: EngineKind, data_type: &str) -> bool {
    match engine {
        EngineKind::Mysql | EngineKind::MariaDb => type_is_string(engine, data_type),
        EngineKind::Postgres | EngineKind::Kingbase => type_is_string(engine, data_type),
        EngineKind::Sqlite => true,
        EngineKind::Oracle => false,
    }
}

pub fn type_accepts_auto_increment(engine: EngineKind, data_type: &str) -> bool {
    let typ = normalize_type_name(data_type).to_ascii_lowercase();
    match engine {
        EngineKind::Oracle => false,
        EngineKind::Mysql | EngineKind::MariaDb => {
            matches!(
                typ.as_str(),
                "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint"
            ) && typ != "serial"
        }
        EngineKind::Postgres | EngineKind::Kingbase => matches!(
            typ.as_str(),
            "smallint" | "integer" | "int" | "int2" | "int4" | "int8" | "bigint"
        ),
        EngineKind::Sqlite => matches!(typ.as_str(), "integer" | "int"),
    }
}

pub fn normalize_type_name(data_type: &str) -> String {
    let parsed = parse_type_spec(data_type);
    parsed.name
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedType {
    pub name: String,
    pub length: Option<String>,
    pub unsigned: bool,
    pub zerofill: bool,
}

/// Split a type declaration such as `INT(11) UNSIGNED ZEROFILL` or
/// `character varying(100)` into a base name, typmod, and MySQL flags.
pub fn parse_type_spec(full_type: &str) -> ParsedType {
    let raw = full_type.trim();
    if raw.is_empty() {
        return ParsedType::default();
    }
    let lower = raw.to_ascii_lowercase();
    let unsigned = lower.contains("unsigned");
    let zerofill = lower.contains("zerofill");

    let (head, length) = match raw.find('(') {
        Some(open) => {
            let head = raw[..open].trim();
            if let Some(close) = matching_paren(raw, open) {
                let inner = raw[open + 1..close].trim();
                (head, Some(inner.to_string()).filter(|s| !s.is_empty()))
            } else {
                (head, None)
            }
        }
        None => (raw, None),
    };

    let mut name = String::new();
    for token in head.split_whitespace() {
        let t = token.trim();
        if t.eq_ignore_ascii_case("unsigned") || t.eq_ignore_ascii_case("zerofill") {
            continue;
        }
        if name.is_empty() {
            name = t.to_string();
        } else {
            name.push(' ');
            name.push_str(t);
        }
    }
    name = canonicalize_type_name(&name);

    ParsedType {
        name,
        length,
        unsigned,
        zerofill,
    }
}

fn canonicalize_type_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let alias = match lower.as_str() {
        "integer" => "INT",
        "dec" | "fixed" => "DECIMAL",
        "bool" => "BOOLEAN",
        "character varying" => "VARCHAR",
        "character" | "bpchar" => "CHAR",
        "bit varying" => "VARBIT",
        "int2" => "SMALLINT",
        "int4" | "int" if name.eq_ignore_ascii_case("int4") => "INTEGER",
        "int8" => "BIGINT",
        "float4" => "REAL",
        "float8" => "DOUBLE PRECISION",
        "timestamptz" | "timestamp with time zone" => "TIMESTAMPTZ",
        "timestamp without time zone" => "TIMESTAMP",
        "timetz" | "time with time zone" => "TIMETZ",
        "time without time zone" => "TIME",
        _ => name,
    };
    if alias != name {
        return alias.to_string();
    }
    // Preserve well-known multi-word types in uppercase; otherwise uppercase the name.
    if lower == "double precision" {
        "DOUBLE PRECISION".into()
    } else if lower == "character varying" {
        "VARCHAR".into()
    } else {
        name.to_ascii_uppercase()
    }
}

fn matching_paren(s: &str, open: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if open >= bytes.len() || bytes[open] != b'(' {
        return None;
    }
    let mut depth = 0i32;
    let mut in_quote = false;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        if b == b'\'' {
            in_quote = !in_quote;
            continue;
        }
        if in_quote {
            continue;
        }
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnSpec {
    pub name: String,
    pub data_type: String,
    pub length: Option<String>,
    pub unsigned: bool,
    pub zerofill: bool,
    pub charset: Option<String>,
    pub collation: Option<String>,
    pub nullable: bool,
    pub auto_increment: bool,
    pub default: Option<String>,
    pub on_update_current_timestamp: bool,
    pub comment: Option<String>,
    pub primary_key: bool,
}

impl ColumnSpec {
    pub fn from_meta(engine: EngineKind, col: &ColumnMeta) -> Self {
        let parsed = parse_type_spec(&col.full_type);
        let mut data_type =
            if engine == EngineKind::Oracle && col.full_type.starts_with("TIMESTAMP") {
                if col.full_type.ends_with(" WITH LOCAL TIME ZONE") {
                    "TIMESTAMP WITH LOCAL TIME ZONE".into()
                } else if col.full_type.ends_with(" WITH TIME ZONE") {
                    "TIMESTAMP WITH TIME ZONE".into()
                } else {
                    parsed.name
                }
            } else if parsed.name.is_empty() {
                canonicalize_type_name(&col.data_type)
            } else {
                parsed.name
            };
        // Keep typmod from metadata when full_type had none (common for PostgreSQL).
        let mut length = parsed.length;
        if length.is_none() {
            length = typmod_from_meta(col);
        }
        if !data_types(engine)
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&data_type))
            && !data_type.is_empty()
        {
            // Leave the unknown type name as-is; the UI inserts it into the list.
        }
        if data_type.is_empty() {
            data_type = canonicalize_type_name(&col.data_type);
        }

        let extra = col.extra.as_deref().unwrap_or("");
        let extra_l = extra.to_ascii_lowercase();
        let default = col.default.clone().filter(|s| !s.is_empty());
        let auto_increment = col.auto_increment
            || extra_l.contains("auto_increment")
            || extra_l.contains("identity")
            || default
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().starts_with("nextval("));

        let on_update = extra_l.contains("on update");

        ColumnSpec {
            name: col.name.clone(),
            data_type,
            length,
            unsigned: col.unsigned || parsed.unsigned,
            zerofill: col.zerofill || parsed.zerofill,
            charset: empty_to_none(col.charset.as_deref()),
            collation: empty_to_none(col.collation.as_deref()),
            nullable: col.nullable,
            auto_increment,
            default,
            on_update_current_timestamp: on_update,
            comment: empty_to_none(col.comment.as_deref()),
            primary_key: col.primary_key,
        }
    }
}

fn typmod_from_meta(col: &ColumnMeta) -> Option<String> {
    if let (Some(p), Some(s)) = (col.numeric_precision, col.numeric_scale) {
        if s > 0 {
            return Some(format!("{p},{s}"));
        }
        return Some(p.to_string());
    }
    col.character_maximum_length.map(|n| n.to_string())
}

fn empty_to_none(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableCreateSpec {
    pub engine_kind: EngineKind,
    pub database: String,
    pub name: String,
    pub table_engine: Option<String>,
    pub charset: Option<String>,
    pub collation: Option<String>,
    pub comment: Option<String>,
}

pub fn optional_value(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty() && *s != DEFAULT_OPTION && *s != CUSTOM_TYPE_OPTION)
        .map(|s| s.to_string())
}

// ─── Catalog parsing ────────────────────────────────────────────────────────

fn cell_text(row: &[ace_core::Value], idx: usize) -> Option<String> {
    row.get(idx).map(|v| v.to_string()).and_then(|s| {
        let t = s.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("NULL") {
            None
        } else {
            Some(t.to_string())
        }
    })
}

fn norm_col(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn col_index(result: &QueryResult, names: &[&str]) -> Option<usize> {
    let cols: Vec<String> = result.columns.iter().map(|c| norm_col(&c.name)).collect();
    for name in names {
        let n = norm_col(name);
        if let Some(i) = cols.iter().position(|c| c == &n) {
            return Some(i);
        }
    }
    None
}

pub fn parse_character_sets(result: &QueryResult) -> Vec<CharacterSetInfo> {
    let name_ix = col_index(result, &["Charset", "CHARACTER_SET_NAME"]).or(Some(0));
    let desc_ix = col_index(result, &["Description", "DESCRIPTION"]);
    let def_ix = col_index(
        result,
        &[
            "Default collation",
            "Defaultcollation",
            "DEFAULT_COLLATE_NAME",
            "Default",
        ],
    );
    let mut out = Vec::new();
    for row in &result.rows {
        let Some(name) = name_ix.and_then(|i| cell_text(row, i)) else {
            continue;
        };
        out.push(CharacterSetInfo {
            name,
            description: desc_ix.and_then(|i| cell_text(row, i)),
            default_collation: def_ix.and_then(|i| cell_text(row, i)),
        });
    }
    out
}

pub fn parse_collations(result: &QueryResult) -> Vec<CollationInfo> {
    let name_ix = col_index(result, &["Collation", "COLLATION_NAME"]).or(Some(0));
    let charset_ix = col_index(result, &["Charset", "CHARACTER_SET_NAME"]);
    let default_ix = col_index(result, &["Default", "IS_DEFAULT"]);
    let mut out = Vec::new();
    for row in &result.rows {
        let Some(name) = name_ix.and_then(|i| cell_text(row, i)) else {
            continue;
        };
        let charset = charset_ix
            .and_then(|i| cell_text(row, i))
            .unwrap_or_default();
        let is_default = default_ix.and_then(|i| cell_text(row, i)).is_some_and(|s| {
            s.eq_ignore_ascii_case("Yes")
                || s.eq_ignore_ascii_case("Y")
                || s == "1"
                || s.eq_ignore_ascii_case("true")
        });
        out.push(CollationInfo {
            name,
            charset,
            is_default,
        });
    }
    out
}

pub fn parse_engines(result: &QueryResult) -> Vec<String> {
    let name_ix = col_index(result, &["Engine"]).or(Some(0));
    let support_ix = col_index(result, &["Support"]);
    let mut out = Vec::new();
    for row in &result.rows {
        let Some(name) = name_ix.and_then(|i| cell_text(row, i)) else {
            continue;
        };
        let support = support_ix
            .and_then(|i| cell_text(row, i))
            .unwrap_or_else(|| "YES".into());
        if support.eq_ignore_ascii_case("NO") || support.eq_ignore_ascii_case("DISABLED") {
            continue;
        }
        out.push(name);
    }
    out
}

fn parse_default_engine(result: &QueryResult) -> Option<String> {
    let name_ix = col_index(result, &["Engine"]).or(Some(0));
    let support_ix = col_index(result, &["Support"])?;
    for row in &result.rows {
        let support = cell_text(row, support_ix).unwrap_or_default();
        if support.eq_ignore_ascii_case("DEFAULT") {
            return name_ix.and_then(|i| cell_text(row, i));
        }
    }
    None
}

fn parse_defaults(
    result: &QueryResult,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let row = result.rows.first()?;
    let charset = col_index(result, &["charset", "character_set_database"])
        .or(Some(0))
        .and_then(|i| cell_text(row, i));
    let collation = col_index(result, &["collation", "collation_database"])
        .or(Some(1))
        .and_then(|i| cell_text(row, i));
    let engine = col_index(result, &["engine", "default_storage_engine"])
        .or(Some(2))
        .and_then(|i| cell_text(row, i));
    if charset.is_none() && collation.is_none() && engine.is_none() {
        return None;
    }
    Some((charset, collation, engine))
}

// ─── Fallback catalogs ──────────────────────────────────────────────────────

fn mysql_fallback_catalog(engine: EngineKind) -> DdlCatalog {
    let character_sets = vec![
        cs("utf8mb4", "UTF-8 Unicode", "utf8mb4_general_ci"),
        cs("utf8mb3", "UTF-8 Unicode (utf8mb3)", "utf8mb3_general_ci"),
        cs("utf8", "UTF-8 Unicode (utf8)", "utf8_general_ci"),
        cs("latin1", "cp1252 West European", "latin1_swedish_ci"),
        cs("ascii", "US ASCII", "ascii_general_ci"),
        cs("binary", "Binary pseudo charset", "binary"),
        cs("gbk", "GBK Simplified Chinese", "gbk_chinese_ci"),
        cs(
            "gb18030",
            "China National Standard GB18030",
            "gb18030_chinese_ci",
        ),
        cs("big5", "Big5 Traditional Chinese", "big5_chinese_ci"),
        cs("utf16", "UTF-16 Unicode", "utf16_general_ci"),
        cs("utf32", "UTF-32 Unicode", "utf32_general_ci"),
        cs("ucs2", "UCS-2 Unicode", "ucs2_general_ci"),
    ];
    let collations = vec![
        cl("utf8mb4_general_ci", "utf8mb4", true),
        cl("utf8mb4_unicode_ci", "utf8mb4", false),
        cl("utf8mb4_unicode_520_ci", "utf8mb4", false),
        cl("utf8mb4_0900_ai_ci", "utf8mb4", false),
        cl("utf8mb4_bin", "utf8mb4", false),
        cl("utf8mb3_general_ci", "utf8mb3", true),
        cl("utf8mb3_bin", "utf8mb3", false),
        cl("utf8_general_ci", "utf8", true),
        cl("utf8_unicode_ci", "utf8", false),
        cl("utf8_bin", "utf8", false),
        cl("latin1_swedish_ci", "latin1", true),
        cl("latin1_general_ci", "latin1", false),
        cl("latin1_bin", "latin1", false),
        cl("ascii_general_ci", "ascii", true),
        cl("ascii_bin", "ascii", false),
        cl("binary", "binary", true),
        cl("gbk_chinese_ci", "gbk", true),
        cl("gbk_bin", "gbk", false),
        cl("gb18030_chinese_ci", "gb18030", true),
        cl("big5_chinese_ci", "big5", true),
        cl("utf16_general_ci", "utf16", true),
        cl("utf32_general_ci", "utf32", true),
        cl("ucs2_general_ci", "ucs2", true),
    ];
    DdlCatalog {
        engine,
        character_sets,
        collations,
        table_engines: vec![
            "InnoDB".into(),
            "MyISAM".into(),
            "MEMORY".into(),
            "CSV".into(),
            "ARCHIVE".into(),
            "FEDERATED".into(),
            "BLACKHOLE".into(),
            "MRG_MYISAM".into(),
        ],
        default_charset: Some("utf8mb4".into()),
        default_collation: Some("utf8mb4_general_ci".into()),
        default_engine: Some("InnoDB".into()),
        source: CatalogSource::Fallback,
    }
}

fn postgres_fallback_catalog() -> DdlCatalog {
    DdlCatalog {
        engine: EngineKind::Postgres,
        character_sets: Vec::new(),
        collations: vec![
            cl("default", "", true),
            cl("C", "", false),
            cl("POSIX", "", false),
            cl("ucs_basic", "", false),
        ],
        table_engines: Vec::new(),
        default_charset: None,
        default_collation: Some("default".into()),
        default_engine: None,
        source: CatalogSource::Fallback,
    }
}

fn sqlite_fallback_catalog() -> DdlCatalog {
    DdlCatalog {
        engine: EngineKind::Sqlite,
        character_sets: Vec::new(),
        collations: vec![
            cl("BINARY", "", true),
            cl("NOCASE", "", false),
            cl("RTRIM", "", false),
        ],
        table_engines: Vec::new(),
        default_charset: None,
        default_collation: Some("BINARY".into()),
        default_engine: None,
        source: CatalogSource::Fallback,
    }
}

fn cs(name: &str, description: &str, default_collation: &str) -> CharacterSetInfo {
    CharacterSetInfo {
        name: name.into(),
        description: Some(description.into()),
        default_collation: Some(default_collation.into()),
    }
}

fn cl(name: &str, charset: &str, is_default: bool) -> CollationInfo {
    CollationInfo {
        name: name.into(),
        charset: charset.into(),
        is_default,
    }
}

const MYSQL_TYPES: &[&str] = &[
    "TINYINT",
    "SMALLINT",
    "MEDIUMINT",
    "INT",
    "BIGINT",
    "FLOAT",
    "DOUBLE",
    "DOUBLE PRECISION",
    "REAL",
    "DECIMAL",
    "NUMERIC",
    "BIT",
    "SERIAL",
    "BOOLEAN",
    "DATE",
    "DATETIME",
    "TIMESTAMP",
    "TIME",
    "YEAR",
    "CHAR",
    "VARCHAR",
    "TINYTEXT",
    "TEXT",
    "MEDIUMTEXT",
    "LONGTEXT",
    "BINARY",
    "VARBINARY",
    "TINYBLOB",
    "BLOB",
    "MEDIUMBLOB",
    "LONGBLOB",
    "ENUM",
    "SET",
    "JSON",
    "GEOMETRY",
    "POINT",
    "LINESTRING",
    "POLYGON",
    "MULTIPOINT",
    "MULTILINESTRING",
    "MULTIPOLYGON",
    "GEOMETRYCOLLECTION",
];

const POSTGRES_TYPES: &[&str] = &[
    "SMALLINT",
    "INTEGER",
    "BIGINT",
    "SMALLSERIAL",
    "SERIAL",
    "BIGSERIAL",
    "DECIMAL",
    "NUMERIC",
    "REAL",
    "DOUBLE PRECISION",
    "MONEY",
    "CHAR",
    "VARCHAR",
    "TEXT",
    "BYTEA",
    "TIMESTAMP",
    "TIMESTAMPTZ",
    "DATE",
    "TIME",
    "TIMETZ",
    "INTERVAL",
    "BOOLEAN",
    "UUID",
    "XML",
    "JSON",
    "JSONB",
    "CIDR",
    "INET",
    "MACADDR",
    "BIT",
    "VARBIT",
    "TSVECTOR",
    "TSQUERY",
];

const SQLITE_TYPES: &[&str] = &[
    "INTEGER", "TEXT", "REAL", "BLOB", "NUMERIC", "VARCHAR", "CHAR", "BOOLEAN", "DATE", "DATETIME",
    "JSON",
];

pub fn length_placeholder_for(engine: EngineKind, data_type: &str) -> &'static str {
    type_length_spec(engine, data_type).placeholder()
}

const ORACLE_TYPES: &[&str] = &[
    "VARCHAR2",
    "CHAR",
    "NCHAR",
    "NVARCHAR2",
    "NUMBER",
    "FLOAT",
    "BINARY_FLOAT",
    "BINARY_DOUBLE",
    "DATE",
    "TIMESTAMP",
    "TIMESTAMP WITH TIME ZONE",
    "TIMESTAMP WITH LOCAL TIME ZONE",
    "RAW",
    "CLOB",
    "NCLOB",
    "BLOB",
];

pub fn length_placeholder(data_type: &str) -> &'static str {
    length_placeholder_for(EngineKind::Mysql, data_type)
}

pub fn default_length_for(data_type: &str) -> Option<&'static str> {
    let typ = normalize_type_name(data_type).to_ascii_lowercase();
    match typ.as_str() {
        "varchar" | "varcharbyte" | "varchar2" | "nvarchar" | "nvarchar2" => Some("255"),
        "char" | "bpcharbyte" => Some("1"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_driver::result::ResultColumn;

    fn col(name: &str) -> ResultColumn {
        ResultColumn {
            name: name.into(),
            table: None,
            database: None,
            data_type: "varchar".into(),
            nullable: true,
            primary_key: false,
            org_name: None,
        }
    }

    fn result(columns: &[&str], rows: Vec<Vec<&str>>) -> QueryResult {
        let mut q = QueryResult::empty();
        q.columns = columns.iter().copied().map(col).collect();
        q.rows = rows
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|s| ace_core::Value::String(s.into()))
                    .collect()
            })
            .collect();
        q
    }

    #[test]
    fn mysql_schema_includes_charset_engine_and_unsigned() {
        let table = table_option_schema(EngineKind::Mysql);
        assert!(table.iter().any(|f| f.id == TableOptionId::Engine));
        assert!(table.iter().any(|f| f.id == TableOptionId::Charset));
        assert!(table.iter().any(|f| f.id == TableOptionId::Collation));
        assert!(table_option_visible(
            EngineKind::MariaDb,
            TableOptionId::Charset
        ));

        let col = column_option_schema(EngineKind::Mysql);
        assert!(col.iter().any(|f| f.id == ColumnOptionId::Unsigned));
        assert!(col.iter().any(|f| f.id == ColumnOptionId::Zerofill));
        assert!(col.iter().any(|f| f.id == ColumnOptionId::Charset));
        assert!(col
            .iter()
            .any(|f| f.id == ColumnOptionId::OnUpdateCurrentTimestamp));
        assert!(column_option_visible(
            EngineKind::Mysql,
            ColumnOptionId::Charset,
            "VARCHAR"
        ));
        assert!(!column_option_visible(
            EngineKind::Mysql,
            ColumnOptionId::Charset,
            "INT"
        ));
        assert!(column_option_visible(
            EngineKind::Mysql,
            ColumnOptionId::Unsigned,
            "INT"
        ));
        assert!(!column_option_visible(
            EngineKind::Mysql,
            ColumnOptionId::Unsigned,
            "VARCHAR"
        ));
        assert!(column_option_visible(
            EngineKind::Mysql,
            ColumnOptionId::OnUpdateCurrentTimestamp,
            "TIMESTAMP"
        ));
        assert!(!column_option_visible(
            EngineKind::Mysql,
            ColumnOptionId::OnUpdateCurrentTimestamp,
            "DATE"
        ));
    }

    #[test]
    fn postgres_schema_has_no_mysql_charset_or_unsigned() {
        let table = table_option_schema(EngineKind::Postgres);
        assert!(!table.iter().any(|f| f.id == TableOptionId::Engine));
        assert!(!table.iter().any(|f| f.id == TableOptionId::Charset));
        assert!(table.iter().any(|f| f.id == TableOptionId::Comment));

        assert!(!column_option_visible(
            EngineKind::Postgres,
            ColumnOptionId::Charset,
            "VARCHAR"
        ));
        assert!(!column_option_visible(
            EngineKind::Postgres,
            ColumnOptionId::Unsigned,
            "INTEGER"
        ));
        assert!(column_option_visible(
            EngineKind::Postgres,
            ColumnOptionId::Collation,
            "TEXT"
        ));
        assert!(!column_option_visible(
            EngineKind::Postgres,
            ColumnOptionId::Collation,
            "INTEGER"
        ));
        assert!(column_option_visible(
            EngineKind::Postgres,
            ColumnOptionId::AutoIncrement,
            "BIGINT"
        ));
        assert!(!column_option_visible(
            EngineKind::Postgres,
            ColumnOptionId::AutoIncrement,
            "SERIAL"
        ));
    }

    #[test]
    fn sqlite_schema_is_minimal() {
        let table = table_option_schema(EngineKind::Sqlite);
        assert_eq!(table.len(), 1);
        assert_eq!(table[0].id, TableOptionId::Name);
        assert!(!column_option_visible(
            EngineKind::Sqlite,
            ColumnOptionId::Comment,
            "TEXT"
        ));
        assert!(!column_option_visible(
            EngineKind::Sqlite,
            ColumnOptionId::Charset,
            "TEXT"
        ));
        assert!(column_option_visible(
            EngineKind::Sqlite,
            ColumnOptionId::Collation,
            "TEXT"
        ));
        assert!(column_option_visible(
            EngineKind::Sqlite,
            ColumnOptionId::AutoIncrement,
            "INTEGER"
        ));
        assert!(!column_option_visible(
            EngineKind::Sqlite,
            ColumnOptionId::AutoIncrement,
            "TEXT"
        ));
    }

    #[test]
    fn collation_filter_follows_selected_charset() {
        let catalog = DdlCatalog::fallback(EngineKind::Mysql);
        let utf8 = filter_collations(&catalog, Some("utf8mb4"));
        assert!(utf8
            .iter()
            .all(|c| c.charset.eq_ignore_ascii_case("utf8mb4")));
        assert!(utf8.iter().any(|c| c.name == "utf8mb4_general_ci"));
        assert!(!utf8.iter().any(|c| c.name == "latin1_swedish_ci"));

        let latin = filter_collations(&catalog, Some("latin1"));
        assert!(latin.iter().all(|c| c.charset == "latin1"));
        assert!(latin.iter().any(|c| c.name == "latin1_swedish_ci"));

        assert_eq!(
            default_collation_for(&catalog, Some("utf8mb4")).as_deref(),
            Some("utf8mb4_general_ci")
        );
        assert_eq!(
            charset_for_collation(&catalog, "latin1_bin").as_deref(),
            Some("latin1")
        );
    }

    #[test]
    fn postgres_and_sqlite_fallbacks_have_no_mysql_charsets() {
        let pg = DdlCatalog::fallback(EngineKind::Postgres);
        assert!(pg.character_sets.is_empty());
        assert!(pg.table_engines.is_empty());
        assert!(pg.collations.iter().any(|c| c.name == "C"));

        let sqlite = DdlCatalog::fallback(EngineKind::Sqlite);
        assert!(sqlite.character_sets.is_empty());
        assert!(sqlite.collations.iter().any(|c| c.name == "NOCASE"));
        assert!(catalog_queries(EngineKind::Sqlite).is_empty());
        assert!(!catalog_queries(EngineKind::Mysql).is_empty());
        assert_eq!(catalog_queries(EngineKind::Postgres).len(), 1);
    }

    #[test]
    fn parse_show_character_set_and_collation() {
        let sets = result(
            &["Charset", "Description", "Default collation", "Maxlen"],
            vec![
                vec!["utf8mb4", "UTF-8 Unicode", "utf8mb4_0900_ai_ci", "4"],
                vec!["latin1", "cp1252 West European", "latin1_swedish_ci", "1"],
            ],
        );
        let parsed = parse_character_sets(&sets);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "utf8mb4");
        assert_eq!(
            parsed[0].default_collation.as_deref(),
            Some("utf8mb4_0900_ai_ci")
        );

        let cols = result(
            &[
                "Collation",
                "Charset",
                "Id",
                "Default",
                "Compiled",
                "Sortlen",
            ],
            vec![
                vec!["utf8mb4_0900_ai_ci", "utf8mb4", "255", "Yes", "Yes", "0"],
                vec!["utf8mb4_bin", "utf8mb4", "46", "", "Yes", "1"],
                vec!["latin1_swedish_ci", "latin1", "8", "Yes", "Yes", "1"],
            ],
        );
        let parsed = parse_collations(&cols);
        assert_eq!(parsed.len(), 3);
        assert!(parsed[0].is_default);
        assert!(!parsed[1].is_default);
        assert_eq!(parsed[1].charset, "utf8mb4");

        let mut catalog = DdlCatalog::fallback(EngineKind::Mysql);
        assert!(apply_catalog_result(
            &mut catalog,
            CatalogQueryKind::CharacterSets,
            &sets
        ));
        assert!(apply_catalog_result(
            &mut catalog,
            CatalogQueryKind::Collations,
            &cols
        ));
        assert_eq!(catalog.source, CatalogSource::Server);
        assert_eq!(
            default_collation_for(&catalog, Some("utf8mb4")).as_deref(),
            Some("utf8mb4_0900_ai_ci")
        );
    }

    #[test]
    fn parse_show_engines_skips_disabled() {
        let engines = result(
            &["Engine", "Support", "Comment"],
            vec![
                vec!["InnoDB", "DEFAULT", ""],
                vec!["MyISAM", "YES", ""],
                vec!["FEATS", "NO", ""],
                vec!["OLD", "DISABLED", ""],
            ],
        );
        let parsed = parse_engines(&engines);
        assert_eq!(parsed, vec!["InnoDB", "MyISAM"]);
        assert_eq!(parse_default_engine(&engines).as_deref(), Some("InnoDB"));
    }

    #[test]
    fn parse_type_spec_handles_flags_and_enum_values() {
        let t = parse_type_spec("INT(11) UNSIGNED ZEROFILL");
        assert_eq!(t.name, "INT");
        assert_eq!(t.length.as_deref(), Some("11"));
        assert!(t.unsigned && t.zerofill);

        let t = parse_type_spec("enum('a','b','c(d)')");
        assert_eq!(t.name, "ENUM");
        assert_eq!(t.length.as_deref(), Some("'a','b','c(d)'"));

        let t = parse_type_spec("character varying(100)");
        assert_eq!(t.name, "VARCHAR");
        assert_eq!(t.length.as_deref(), Some("100"));

        let t = parse_type_spec("DOUBLE PRECISION");
        assert_eq!(t.name, "DOUBLE PRECISION");
        assert!(t.length.is_none());
    }
}
