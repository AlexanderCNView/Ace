//! Strongly-typed GUI state models for Ace (Sequel Ace multi-tab architecture).

use crate::gui::console::ConsoleLog;
use crate::gui::data_grid::{AceGridDelegate, GridCell};
use crate::gui::ddl_form::SelectOption;
use crate::gui::field_editors::{FieldEditorMode, ImageStorageKind};
use crate::gui::sql_complete::SchemaCatalog;
use crate::views::MainViewTab;
use ace_core::{ConnectionInfo, ConnectionMethod, EngineKind, TimeZoneMode};
use ace_driver::meta::{
    ObjectKind,
    DatabaseObject, ProcessInfo, ServerInfo, TableMeta, TriggerMeta, UserPrivilege,
};
use ace_driver::result::QueryResult;
use ace_driver::Connection;
use ace_io::ExportFormat;
use ace_sql::{CellWriteValue, ColumnSpec, DdlCatalog};
use gpui_kit::component::input::{EditorState, InputState, TextareaState};
use gpui_kit::component::select::{SearchableVec, SelectState};
use gpui_kit::component::table::TableState;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

/// Inputs for the Sequel Ace Connection screen.
pub struct ConnectionFormInputs {
    pub name: Entity<InputState>,
    pub host: Entity<InputState>,
    pub port: Entity<InputState>,
    pub user: Entity<InputState>,
    pub password: Entity<InputState>,
    pub database: Entity<InputState>,
    pub socket: Entity<InputState>,
    pub ssh_host: Entity<InputState>,
    pub ssh_user: Entity<InputState>,
    pub ssh_password: Entity<InputState>,
    pub ssh_port: Entity<InputState>,
    pub ssh_key: Entity<InputState>,
    pub ssh_remote_socket: Entity<InputState>,
    pub aws_profile: Entity<InputState>,
    pub aws_region: Entity<InputState>,
    pub vault_host: Entity<InputState>,
    pub vault_port: Entity<InputState>,
    pub vault_oidc: Entity<InputState>,
    pub vault_mount: Entity<InputState>,
    pub vault_role: Entity<InputState>,
    pub ssl_key: Entity<InputState>,
    pub ssl_cert: Entity<InputState>,
    pub ssl_ca: Entity<InputState>,
    pub timezone_fixed: Entity<InputState>,
    pub favorites_search: Entity<InputState>,
}

/// Per-tab connection form draft state (each window tab can independently be on
/// the Connection screen or connected to a live database Workspace).
pub struct ConnectionDraft {
    pub selected_favorite: Option<Uuid>,
    pub selected_group: Option<Uuid>,
    pub engine: EngineKind,
    pub method: ConnectionMethod,
    pub color_index: i32,
    pub timezone: TimeZoneMode,
    pub use_ssl: bool,
    pub verify_server_cert: bool,
    pub request_rsa_key: bool,
    pub allow_data_local_infile: bool,
    pub enable_cleartext_plugin: bool,
    pub use_compression: bool,
    pub form_error: Option<String>,
    pub test_status: Option<(bool, String)>,
    pub connecting: bool,
    pub testing: bool,
    pub inputs: ConnectionFormInputs,
    /// Password retained from favorite / keychain when not explicitly retyped.
    pub retained_password: Option<String>,
    pub(crate) subscriptions: Vec<Subscription>,
}

/// Canonical identity of a database object across multi-schema engines.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjectRef {
    pub database: String,
    pub schema: String,
    pub name: String,
    pub kind: ObjectKind,
}

/// Capabilities gated by `ObjectKind` so UI controls and execution paths share one rule set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectAction {
    BrowseData,
    EditData,
    Truncate,
    EditStructure,
    Rename,
    Duplicate,
    Sync,
    Export,
    Drop,
}

/// Central permission matrix for database objects. Unknown kinds are rejected everywhere.
pub fn object_allows(
    engine: EngineKind,
    kind: Option<ObjectKind>,
    action: ObjectAction,
) -> bool {
    match kind {
        Some(ObjectKind::Table) => true,
        Some(ObjectKind::View) => match action {
            ObjectAction::BrowseData | ObjectAction::Export | ObjectAction::Drop => true,
            ObjectAction::Rename => engine != EngineKind::Sqlite,
            _ => false,
        },
        Some(ObjectKind::MaterializedView) => match action {
            ObjectAction::BrowseData | ObjectAction::Export | ObjectAction::Drop => true,
            ObjectAction::Rename => engine.is_postgres_family(),
            _ => false,
        },
        Some(
            ObjectKind::Function
            | ObjectKind::Procedure
            | ObjectKind::Trigger
            | ObjectKind::Event,
        )
        | None => false,
    }
}

/// Pure helper for [`WorkspaceSession::is_sidebar_row_selected`] so ambiguous
/// selection rules can be unit-tested without constructing GPUI entities.
pub(crate) fn sidebar_row_matches_selection(
    selected_schema: &str,
    selected_table: Option<&str>,
    selected_kind: Option<ObjectKind>,
    inferred_kind: Option<ObjectKind>,
    row_schema: &str,
    row_name: &str,
    row_kind: ObjectKind,
) -> bool {
    if selected_table != Some(row_name) || selected_schema != row_schema {
        return false;
    }
    match selected_kind.or(inferred_kind) {
        Some(selected) => selected == row_kind,
        None => false,
    }
}

/// Execution-time origin recorded alongside each custom query result set.
#[derive(Debug, Clone, Default)]
pub struct QueryResultOrigin {
    pub source_sql: String,
    /// Schema (or MySQL database / SQLite `main`) that actually served this result at
    /// execution time. `None` means the source schema could not be reliably determined
    /// (for example an unqualified PostgreSQL table whose `search_path` target could not
    /// be resolved) — in that case result-grid UPDATE and DELETE must be disabled.
    pub resolved_schema: Option<String>,
    /// Whether the resolved relation is known to be a view / materialized view.
    pub resolved_is_view: Option<bool>,
}

/// A live connected database workspace inside a tab.
pub struct WorkspaceSession {
    pub info: ConnectionInfo,
    pub conn: Arc<dyn Connection>,
    pub raw_conn: Arc<dyn Connection>,
    pub schema_catalog: SchemaCatalog,
    pub ddl_catalog: DdlCatalog,
    pub server_info: Option<ServerInfo>,
    pub console: ConsoleLog,
    pub console_open: bool,
    pub console_filter: Entity<InputState>,

    pub databases: Vec<String>,
    pub current_db: String,
    /// Sidebar-selected object namespace for browsing, metadata, and DDL.
    /// PostgreSQL schema (`public` by default), MySQL/MariaDB database, or SQLite `main`.
    pub current_schema: String,
    /// Connection's actual default schema used by custom SQL queries (Postgres `search_path`
    /// head, MySQL active database, or SQLite `main`). Independent of sidebar selection so
    /// clicking a table in another schema never redirects unqualified SQL query edits.
    pub query_schema: String,
    /// Schemas in the current database (Postgres/Kingbase). Empty for MySQL/SQLite.
    pub schemas: Vec<String>,
    /// Objects keyed by schema for the Postgres/Kingbase sidebar.
    pub schema_objects: HashMap<String, Vec<DatabaseObject>>,
    /// Expanded schema nodes in the sidebar.
    pub expanded_schemas: HashSet<String>,
    /// Collapsed kind groups (tables / views / ...) in the Postgres/Kingbase
    /// schema tree, keyed by "schema\x1fprefix". Groups are expanded by default.
    pub collapsed_sidebar_groups: HashSet<String>,
    pub db_select: Entity<SelectState<SearchableVec<SharedString>>>,

    pub objects: Vec<DatabaseObject>,
    pub object_filter: Entity<InputState>,
    pub object_list_scroll: UniformListScrollHandle,
    /// Cross-schema matches discovered via debounced catalog search for collapsed schemas.
    pub search_matches: HashMap<String, Vec<DatabaseObject>>,
    pub search_query: String,
    pub search_seq: u64,
    pub selected_table: Option<String>,
    /// Kind of the selected sidebar object. A view and a function (or a table)
    /// may share a name inside one schema, so selection is identified by
    /// (schema, name, kind). None when the kind is unknown.
    pub selected_kind: Option<ObjectKind>,
    pub main_tab: MainViewTab,

    // Structure view
    pub table_meta: Option<TableMeta>,
    pub triggers: Vec<TriggerMeta>,
    pub structure_table: Entity<TableState<AceGridDelegate>>,
    pub index_table: Entity<TableState<AceGridDelegate>>,
    pub relation_table: Entity<TableState<AceGridDelegate>>,
    pub trigger_table: Entity<TableState<AceGridDelegate>>,
    pub selected_structure_row: Option<usize>,
    pub selected_index_row: Option<usize>,
    pub selected_relation_row: Option<usize>,
    pub selected_trigger_row: Option<usize>,

    // Content view
    pub content_table: Entity<TableState<AceGridDelegate>>,
    pub content_columns: Vec<String>,
    pub content_raw: Option<QueryResult>,
    pub row_count: Option<u64>,
    pub row_count_is_estimate: bool,
    pub page_offset: usize,
    pub page_size: usize,
    pub sort_column: Option<String>,
    pub sort_desc: bool,
    pub where_clause: Option<String>,
    pub filter_col_select: Entity<SelectState<SearchableVec<SharedString>>>,
    pub filter_op_select: Entity<SelectState<SearchableVec<SharedString>>>,
    pub content_filter_value: Entity<InputState>,
    pub selected_cell: Option<(usize, usize)>,
    pub cell_edit_input: Entity<InputState>,

    // Table info editable comment
    pub table_comment_input: Entity<InputState>,

    // Query view
    pub query_draft_key: String,
    pub query_editor: Entity<EditorState>,
    pub query_results: Vec<QueryResult>,
    pub query_source_sqls: Vec<String>,
    pub query_result_origins: Vec<QueryResultOrigin>,
    pub active_result_idx: usize,
    pub query_result_table: Entity<TableState<AceGridDelegate>>,
    pub query_message: String,
    pub query_error: Option<String>,
    pub query_cancel: Option<ace_driver::CancelToken>,
    pub query_drawer: QueryDrawerTab,
    pub query_drawer_open: bool,
    pub query_cell_edit_input: Entity<InputState>,
    pub query_edit: Option<QueryCellEdit>,
    pub query_edit_meta: Option<TableMeta>,
    pub query_edit_ignore_blur: bool,

    // General status & scoped loading tracker
    pub status: String,
    pub loading: LoadingTracker,
    pub table_load_seq: u64,
    /// Monotonic counter for database/full-object refreshes to discard stale responses.
    pub objects_load_seq: u64,
    /// Per-schema monotonic counters for schema expand/refresh requests.
    pub schema_load_seqs: HashMap<String, u64>,
    /// Cancel handle for the in-flight content/query request (if any).
    pub active_cancel: Option<ace_driver::query::CancelToken>,
    pub(crate) subscriptions: Vec<Subscription>,
}

impl WorkspaceSession {
    pub(super) fn clear_content_page(&mut self, cx: &mut App) {
        self.content_raw = None;
        self.page_offset = 0;
        self.content_table.update(cx, |state, cx| {
            state.clear_selection(cx);
            state.delegate_mut().clear();
            state.refresh(cx);
        });
    }

    pub(super) fn invalidate_row_count(&mut self) {
        self.row_count = None;
        self.row_count_is_estimate = false;
    }

    pub(crate) fn supports_gui_mutations(&self) -> bool {
        self.info.engine != ace_core::EngineKind::Oracle
    }

    pub(super) fn can_edit_content(&self) -> bool {
        self.supports_gui_mutations()
            && (self.table_meta.is_some() || !self.loading.structure())
            && !self.loading.content()
    }

    pub(crate) fn update_page_row_count(
        &mut self,
        exact: Option<u64>,
        loaded: usize,
        offset: usize,
    ) {
        let estimate = if self.where_clause.is_none() {
            self.selected_object().and_then(|object| object.rows_estimate)
        } else {
            None
        };
        self.row_count =
            exact.or_else(|| estimate.map(|count| count.max(offset.saturating_add(loaded) as u64)));
        self.row_count_is_estimate = exact.is_none() && self.row_count.is_some();
    }

    pub(crate) fn row_count_label(&self) -> String {
        match self.row_count {
            Some(count) if self.row_count_is_estimate => format!("~{count}"),
            Some(count) => count.to_string(),
            None => "—".into(),
        }
    }

    /// Schema (or MySQL database) used for `list_objects`, `table_meta`, and DDL.
    pub fn object_schema(&self) -> &str {
        ace_sql::object_schema(
            self.info.engine,
            &self.current_db,
            Some(&self.current_schema),
        )
    }

    /// True when the sidebar shows a schema layer (Postgres / Kingbase).
    pub fn uses_schema_browser(&self) -> bool {
        self.info.engine.is_postgres_family()
    }

    /// Unified read accessor for objects in the currently active schema.
    pub fn current_objects(&self) -> &[DatabaseObject] {
        if self.uses_schema_browser() {
            self.objects_in_schema(self.object_schema())
        } else {
            &self.objects
        }
    }

    /// Unified read accessor for objects in a specific schema.
    pub fn objects_in_schema(&self, schema: &str) -> &[DatabaseObject] {
        if self.uses_schema_browser() {
            self.schema_objects
                .get(schema)
                .map(|v| v.as_slice())
                .unwrap_or(&[])
        } else if schema == self.object_schema() {
            &self.objects
        } else {
            &[]
        }
    }

    /// True when `schema` has already had its object list cached in memory.
    pub fn has_schema_objects_loaded(&self, schema: &str) -> bool {
        if self.uses_schema_browser() {
            self.schema_objects.contains_key(schema)
        } else {
            schema == self.object_schema()
        }
    }

    /// Unified write accessor that keeps `schema_objects` and `objects` synchronized.
    pub fn replace_schema_objects(&mut self, schema: &str, objects: Vec<DatabaseObject>) {
        if self.uses_schema_browser() {
            let is_current = self.object_schema() == schema;
            self.schema_objects
                .insert(schema.to_string(), objects.clone());
            if is_current {
                self.objects = objects;
            }
        } else if self.object_schema() == schema || self.current_schema.is_empty() {
            self.objects = objects;
        }
    }

    /// Drop caches for schemas that no longer exist on the server and invalidate
    /// collapsed schemas that were not refreshed in this pass so expanding them
    /// fetches fresh metadata.
    pub fn prune_and_invalidate_schemas(
        &mut self,
        valid_schemas: &[String],
        refreshed: &HashSet<String>,
    ) {
        let valid: HashSet<&str> = valid_schemas.iter().map(|s| s.as_str()).collect();
        self.expanded_schemas
            .retain(|s| valid.contains(s.as_str()));
        self.collapsed_sidebar_groups.retain(|key| {
            key.split('\u{1f}')
                .next()
                .is_some_and(|sch| valid.contains(sch))
        });
        self.schema_objects
            .retain(|s, _| valid.contains(s.as_str()) && refreshed.contains(s));
        self.search_matches
            .retain(|s, _| valid.contains(s.as_str()));
        self.schema_load_seqs
            .retain(|s, _| valid.contains(s.as_str()));
    }

    /// Bump all tracked per-schema load counters so any in-flight single-schema
    /// expand/refresh request is discarded once a full refresh or DB switch starts.
    pub fn invalidate_all_schema_loads(&mut self) {
        for seq in self.schema_load_seqs.values_mut() {
            *seq = seq.wrapping_add(1);
        }
    }

    pub fn find_object(&self, schema: &str, name: &str) -> Option<&DatabaseObject> {
        self.objects_in_schema(schema)
            .iter()
            .find(|o| o.name == name)
            .or_else(|| {
                self.search_matches
                    .get(schema)
                    .and_then(|v| v.iter().find(|o| o.name == name))
            })
    }

    fn objects_for_lookup(&self, schema: &str) -> &[DatabaseObject] {
        self.objects_in_schema(schema)
    }

    /// Like find_object, but restricted to one object kind.
    pub fn find_object_of_kind(
        &self,
        schema: &str,
        name: &str,
        kind: ObjectKind,
    ) -> Option<&DatabaseObject> {
        self.objects_for_lookup(schema)
            .iter()
            .find(|o| o.name == name && o.kind == kind)
            .or_else(|| {
                self.search_matches
                    .get(schema)
                    .and_then(|v| v.iter().find(|o| o.name == name && o.kind == kind))
            })
    }

    /// Kind to record when name is selected in schema without an explicit
    /// kind (reload, create, rename, duplicate). Returns None when the name is
    /// shared by objects of different kinds.
    pub fn infer_object_kind(&self, schema: &str, name: &str) -> Option<ObjectKind> {
        let mut found: Option<ObjectKind> = None;
        let iter = self
            .objects_for_lookup(schema)
            .iter()
            .chain(self.search_matches.get(schema).into_iter().flat_map(|v| v.iter()));
        for o in iter.filter(|o| o.name == name) {
            match found {
                None => found = Some(o.kind),
                Some(k) if k == o.kind => {}
                Some(_) => return None,
            }
        }
        found
    }

    /// Resolve the unambiguous `ObjectKind` for `(schema, name)`.
    pub fn resolved_object_kind(&self, schema: &str, name: &str) -> Option<ObjectKind> {
        if self.object_schema() == schema && self.selected_table.as_deref() == Some(name) {
            if let Some(kind) = self.selected_kind {
                return Some(kind);
            }
        }
        self.infer_object_kind(schema, name)
    }

    /// Kind of name when it is the currently selected object, if known.
    pub fn selected_kind_for(&self, name: &str) -> Option<ObjectKind> {
        if self.selected_table.as_deref() == Some(name) {
            self.selected_kind
        } else {
            None
        }
    }

    /// Canonical `ObjectRef` for the currently selected sidebar object, when its kind is known.
    pub fn selected_object_ref(&self) -> Option<ObjectRef> {
        let name = self.selected_table.as_ref()?;
        let schema = self.object_schema();
        let kind = self.resolved_object_kind(schema, name)?;
        Some(ObjectRef {
            database: self.current_db.clone(),
            schema: schema.to_string(),
            name: name.clone(),
            kind,
        })
    }

    pub fn can_perform(
        &self,
        schema: &str,
        name: &str,
        explicit_kind: Option<ObjectKind>,
        action: ObjectAction,
    ) -> bool {
        let kind = explicit_kind.or_else(|| self.resolved_object_kind(schema, name));
        object_allows(self.info.engine, kind, action)
    }

    pub fn can_perform_on_selected(&self, action: ObjectAction) -> bool {
        let Some(name) = self.selected_table.as_deref() else {
            return false;
        };
        let schema = self.object_schema();
        self.can_perform(schema, name, self.selected_kind, action)
    }

    /// Whether the sidebar row (schema, name, kind) is the selected object.
    pub fn is_sidebar_row_selected(&self, schema: &str, name: &str, kind: ObjectKind) -> bool {
        let inferred = if self.selected_kind.is_none() {
            self.infer_object_kind(schema, name)
        } else {
            None
        };
        sidebar_row_matches_selection(
            self.object_schema(),
            self.selected_table.as_deref(),
            self.selected_kind,
            inferred,
            schema,
            name,
            kind,
        )
    }

    pub fn selected_object(&self) -> Option<&DatabaseObject> {
        let name = self.selected_table.as_deref()?;
        let schema = self.object_schema();
        if let Some(kind) = self.selected_kind {
            if let Some(obj) = self.find_object_of_kind(schema, name, kind) {
                return Some(obj);
            }
        }
        self.find_object(schema, name)
    }

    pub fn is_selected_routine(&self) -> bool {
        let kind = self
            .selected_kind
            .or_else(|| self.selected_object().map(|o| o.kind));
        matches!(
            kind,
            Some(ace_driver::meta::ObjectKind::Function | ace_driver::meta::ObjectKind::Procedure)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadingScope {
    Objects,
    Structure,
    Content,
    Query,
    General,
}

#[derive(Debug, Default, Clone)]
pub struct LoadingTracker {
    objects: usize,
    structure: usize,
    content: usize,
    query: usize,
    general: usize,
    label: Option<String>,
}

impl LoadingTracker {
    pub fn begin(&mut self, scope: LoadingScope, label: impl Into<String>) {
        *self.counter_mut(scope) += 1;
        self.label = Some(label.into());
    }

    pub fn end(&mut self, scope: LoadingScope) {
        let c = self.counter_mut(scope);
        *c = c.saturating_sub(1);
        if !self.is_any() {
            self.label = None;
        }
    }

    fn counter_mut(&mut self, scope: LoadingScope) -> &mut usize {
        match scope {
            LoadingScope::Objects => &mut self.objects,
            LoadingScope::Structure => &mut self.structure,
            LoadingScope::Content => &mut self.content,
            LoadingScope::Query => &mut self.query,
            LoadingScope::General => &mut self.general,
        }
    }

    pub fn objects(&self) -> bool {
        self.objects > 0
    }

    pub fn structure(&self) -> bool {
        self.structure > 0
    }

    pub fn content(&self) -> bool {
        self.content > 0
    }

    pub fn query(&self) -> bool {
        self.query > 0
    }

    pub fn is_any(&self) -> bool {
        self.objects > 0
            || self.structure > 0
            || self.content > 0
            || self.query > 0
            || self.general > 0
    }

    pub fn active_label(&self) -> &str {
        if let Some(lbl) = self.label.as_deref() {
            return lbl;
        }
        use crate::i18n::{t_str, Msg};
        if self.query() {
            t_str(Msg::RunningQuery)
        } else if self.content() {
            t_str(Msg::LoadingRows)
        } else if self.structure() {
            t_str(Msg::LoadingStructure)
        } else if self.objects() {
            t_str(Msg::LoadingObjects)
        } else {
            t_str(Msg::Loading)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueryDrawerTab {
    #[default]
    History,
    Favorites,
}

/// One window tab — showing the Connection view, a connected Workspace, or a Database Sync workspace.
pub struct WorkspaceTab {
    pub id: Uuid,
    pub draft: ConnectionDraft,
    pub session: Option<WorkspaceSession>,
    pub sync: Option<Box<super::sync::SyncState>>,
}

impl WorkspaceTab {
    #[cfg(windows)]
    pub(crate) fn can_move_between_windows(&self) -> bool {
        self.sync.is_none()
            && !self.draft.connecting
            && !self.draft.testing
            && self
                .session
                .as_ref()
                .is_none_or(|session| !session.loading.is_any() && session.query_edit.is_none())
    }

    pub fn title(&self, cx: &App) -> String {
        if let Some(sync) = &self.sync {
            sync.tab_title()
        } else if let Some(s) = &self.session {
            let name = if s.info.name.trim().is_empty() {
                s.info.display_host().to_string()
            } else {
                s.info.name.clone()
            };
            if s.current_db.is_empty() {
                name
            } else {
                format!("{name} — {}", s.current_db)
            }
        } else {
            let n = self.draft.inputs.name.read(cx).value().to_string();
            if n.trim().is_empty() {
                crate::i18n::t_str(crate::i18n::Msg::NewConnection).to_string()
            } else {
                n
            }
        }
    }

    pub fn color_index(&self) -> i32 {
        if self.sync.is_some() {
            -1
        } else if let Some(s) = &self.session {
            s.info.color_index
        } else {
            self.draft.color_index
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerToolsTab {
    Processes,
    Variables,
    Users,
    ServerInfo,
}

/// In-progress in-place edit of a Query-tab result cell.
#[derive(Debug, Clone)]
pub struct QueryCellEdit {
    pub row: usize,
    pub col: usize,
    pub original: GridCell,
}

/// Draft values waiting to be turned into a confirmation dialog.
#[derive(Clone)]
pub struct PendingQueryUpdate {
    pub edit: QueryCellEdit,
    pub new_val: String,
    pub set_null: bool,
}

/// Where a confirmed row DELETE should refresh after it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowDeleteTarget {
    QueryResult,
    Content,
}

/// Selected result rows waiting to be turned into a DELETE confirmation.
#[derive(Clone)]
pub struct PendingQueryDelete {
    pub row_indexes: Vec<usize>,
    pub target: RowDeleteTarget,
}

pub enum ConfirmAction {
    DeleteFavorite(Uuid),
    DropDatabase(String),
    DropTable {
        schema: String,
        table: String,
        kind: ObjectKind,
    },
    TruncateTable {
        schema: String,
        table: String,
        kind: ObjectKind,
    },
    DropColumn {
        table: String,
        column: String,
    },
    DropIndex {
        table: String,
        index: String,
        primary: bool,
        unique_constraint: bool,
    },
    DropForeignKey {
        table: String,
        constraint: String,
    },
    DropTrigger {
        table: String,
        trigger: String,
    },
    DeleteRow {
        table: String,
        row_ix: usize,
    },
    CloseWindow,
    QuitApp,
}

pub struct ExportJob {
    pub id: Uuid,
    pub cancel: ace_driver::CancelToken,
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ExportProgress {
    pub done: u64,
    pub total: Option<u64>,
}

/// How to fetch every row of a selected table for export.
#[derive(Clone)]
pub struct EntireTableExport {
    pub database: String,
    pub table: String,
    pub where_clause: Option<String>,
    pub order_by: Option<String>,
    pub total_count: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeTone {
    Info,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HexEditSubMode {
    HexEdit,
    HexDump,
    Base64,
    Utf8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonViewMode {
    Source,
    Tree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeometryEditFormat {
    Wkt,
    GeoJson,
}

pub struct FieldEditorState {
    pub row: usize,
    pub col: usize,
    pub column_name: String,
    pub column_type: Option<String>,
    pub mode: FieldEditorMode,
    pub is_null: bool,
    pub textarea: Entity<TextareaState>,
    pub json_view: JsonViewMode,
    pub raw_bytes: Vec<u8>,
    pub hex_view: HexEditSubMode,
    pub image_storage: ImageStorageKind,
    pub image_cache: Option<Arc<gpui_kit::Image>>,
    pub geom_format: GeometryEditFormat,
    pub geom_srid: Entity<InputState>,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub return_to_row: Option<Box<RowEditorModalState>>,
}

pub struct RowEditorField {
    pub col_index: usize,
    pub name: String,
    pub data_type: String,
    pub primary_key: bool,
    pub nullable: bool,
    pub auto_increment: bool,
    pub editor_mode: FieldEditorMode,
    pub original: Option<CellWriteValue>,
    pub input: Entity<InputState>,
    pub rich_value: Option<CellWriteValue>,
    pub is_null: bool,
    pub modified: bool,
    pub initial_input_text: String,
    pub initial_is_null: bool,
}

pub struct RowEditorModalState {
    pub table: String,
    pub row_indexes: Vec<usize>,
    pub page_offset: usize,
    pub filter_input: Entity<InputState>,
    pub fields: Vec<RowEditorField>,
    pub show_sql_preview: bool,
    pub error: Option<String>,
}

pub enum ModalState {
    ConfirmSyncApply(Box<super::sync::SyncConfirmState>),
    Confirm {
        title: String,
        message: String,
        confirm_label: String,
        sql: Option<String>,
        action: ConfirmAction,
    },
    ConfirmQueryUpdate {
        sql: String,
        row: usize,
        col: usize,
        new_cell: GridCell,
        original: GridCell,
    },
    ConfirmQueryDelete {
        sql: String,
        row_indexes: Vec<usize>,
        target: RowDeleteTarget,
    },
    Notice {
        title: String,
        message: String,
        tone: NoticeTone,
    },
    FieldEditor(Box<FieldEditorState>),
    EditRow(Box<RowEditorModalState>),
    InsertRow {
        table: String,
        columns: Vec<String>,
        inputs: Vec<Entity<InputState>>,
        null_flags: Vec<bool>,
    },
    AddDatabase {
        engine_kind: EngineKind,
        name: Entity<InputState>,
        charset: Entity<SelectState<SearchableVec<SelectOption>>>,
        collation: Entity<SelectState<SearchableVec<SelectOption>>>,
    },
    AddTable {
        engine_kind: EngineKind,
        name: Entity<InputState>,
        engine: Entity<SelectState<SearchableVec<SelectOption>>>,
        charset: Entity<SelectState<SearchableVec<SelectOption>>>,
        collation: Entity<SelectState<SearchableVec<SelectOption>>>,
        comment: Entity<InputState>,
    },
    RenameTable {
        schema: String,
        old_name: String,
        kind: ObjectKind,
        new_name: Entity<InputState>,
    },
    DuplicateTable {
        schema: String,
        old_name: String,
        kind: ObjectKind,
        new_name: Entity<InputState>,
        copy_content: bool,
    },
    CreateTableSyntax {
        table: String,
        sql: String,
    },
    EditColumn {
        table: String,
        editing_old_name: Option<String>,
        original: Option<ColumnSpec>,
        engine_kind: EngineKind,
        name: Entity<InputState>,
        data_type: Entity<SelectState<SearchableVec<SelectOption>>>,
        custom_type: Entity<InputState>,
        length: Entity<InputState>,
        charset: Entity<SelectState<SearchableVec<SelectOption>>>,
        collation: Entity<SelectState<SearchableVec<SelectOption>>>,
        default_val: Entity<InputState>,
        comment: Entity<InputState>,
        nullable: bool,
        auto_increment: bool,
        unsigned: bool,
        zerofill: bool,
        on_update: bool,
        primary_key: bool,
    },
    AddIndex {
        table: String,
        name: Entity<InputState>,
        columns: Entity<InputState>,
        unique: bool,
    },
    AddForeignKey {
        table: String,
        name: Entity<InputState>,
        column: Entity<InputState>,
        ref_table: Entity<InputState>,
        ref_column: Entity<InputState>,
        on_update: Entity<InputState>,
        on_delete: Entity<InputState>,
    },
    AddTrigger {
        table: String,
        name: Entity<InputState>,
        timing: String, // BEFORE / AFTER
        event: String,  // INSERT / UPDATE / DELETE
        body: Entity<TextareaState>,
    },
    SaveQueryFavorite {
        name: Entity<InputState>,
        sql: String,
    },
    Export {
        source_label: String,
        table_name: Option<String>,
        result: QueryResult,
        path: Entity<InputState>,
        format: ExportFormat,
        status: Option<String>,
        export_entire_table: bool,
        entire_table: Option<EntireTableExport>,
        job: Option<ExportJob>,
        progress: Option<ExportProgress>,
    },
    ImportCsv(Box<super::csv_import::CsvImportDialog>),
    ImportSql {
        path: Entity<InputState>,
        running: bool,
        status: Option<String>,
    },
    FavoritesPlist {
        path: Entity<InputState>,
        status: Option<String>,
    },
    ServerTools {
        tab: ServerToolsTab,
        loading: bool,
        processes: Vec<ProcessInfo>,
        variables: Vec<(String, String)>,
        var_filter: Entity<InputState>,
        users: Vec<UserPrivilege>,
        proc_table: Entity<TableState<AceGridDelegate>>,
        var_table: Entity<TableState<AceGridDelegate>>,
        user_table: Entity<TableState<AceGridDelegate>>,
        selected_proc_row: Option<usize>,
        error: Option<String>,
    },
    NewGroup {
        name: Entity<InputState>,
    },
    Settings {
        limit_results: bool,
        table_row_limit: Option<Entity<InputState>>,
        error: Option<String>,
        saved: bool,
    },
}

pub fn sorted_variables(map: HashMap<String, String>) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = map.into_iter().collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

#[cfg(test)]
mod tests {
    use super::{
        object_allows, sidebar_row_matches_selection, LoadingScope, LoadingTracker, ObjectAction,
    };
    use ace_core::EngineKind;
    use ace_driver::meta::ObjectKind;

    #[test]
    fn object_permission_matrix_enforces_kind_boundaries() {
        let all_engines = [
            EngineKind::Mysql,
            EngineKind::MariaDb,
            EngineKind::Postgres,
            EngineKind::Kingbase,
            EngineKind::Sqlite,
        ];
        let all_actions = [
            ObjectAction::BrowseData,
            ObjectAction::EditData,
            ObjectAction::Truncate,
            ObjectAction::EditStructure,
            ObjectAction::Rename,
            ObjectAction::Duplicate,
            ObjectAction::Sync,
            ObjectAction::Export,
            ObjectAction::Drop,
        ];

        // Table allows everything across all engines
        for engine in all_engines {
            for action in all_actions {
                assert!(
                    object_allows(engine, Some(ObjectKind::Table), action),
                    "{engine:?} {action:?}"
                );
            }
        }

        // Views allow browse, export, drop on all engines, and rename on non-SQLite engines
        for engine in all_engines {
            assert!(object_allows(engine, Some(ObjectKind::View), ObjectAction::BrowseData));
            assert!(object_allows(engine, Some(ObjectKind::View), ObjectAction::Export));
            assert!(object_allows(engine, Some(ObjectKind::View), ObjectAction::Drop));
            assert_eq!(
                object_allows(engine, Some(ObjectKind::View), ObjectAction::Rename),
                engine != EngineKind::Sqlite,
                "{engine:?}"
            );
            assert!(!object_allows(engine, Some(ObjectKind::View), ObjectAction::EditData));
            assert!(!object_allows(engine, Some(ObjectKind::View), ObjectAction::Truncate));
            assert!(!object_allows(engine, Some(ObjectKind::View), ObjectAction::EditStructure));
            assert!(!object_allows(engine, Some(ObjectKind::View), ObjectAction::Duplicate));
            assert!(!object_allows(engine, Some(ObjectKind::View), ObjectAction::Sync));
        }

        // Materialized views allow rename on Postgres/Kingbase only
        for engine in all_engines {
            assert!(object_allows(
                engine,
                Some(ObjectKind::MaterializedView),
                ObjectAction::BrowseData
            ));
            assert!(object_allows(
                engine,
                Some(ObjectKind::MaterializedView),
                ObjectAction::Export
            ));
            assert!(object_allows(
                engine,
                Some(ObjectKind::MaterializedView),
                ObjectAction::Drop
            ));
            assert_eq!(
                object_allows(
                    engine,
                    Some(ObjectKind::MaterializedView),
                    ObjectAction::Rename
                ),
                engine.is_postgres_family(),
                "{engine:?}"
            );
            assert!(!object_allows(
                engine,
                Some(ObjectKind::MaterializedView),
                ObjectAction::EditData
            ));
            assert!(!object_allows(
                engine,
                Some(ObjectKind::MaterializedView),
                ObjectAction::Truncate
            ));
            assert!(!object_allows(
                engine,
                Some(ObjectKind::MaterializedView),
                ObjectAction::EditStructure
            ));
            assert!(!object_allows(
                engine,
                Some(ObjectKind::MaterializedView),
                ObjectAction::Duplicate
            ));
            assert!(!object_allows(
                engine,
                Some(ObjectKind::MaterializedView),
                ObjectAction::Sync
            ));
        }

        // Routines and unknown kinds reject every action (no fallback to DROP TABLE)
        for engine in all_engines {
            for kind in [
                Some(ObjectKind::Function),
                Some(ObjectKind::Procedure),
                Some(ObjectKind::Trigger),
                Some(ObjectKind::Event),
                None,
            ] {
                for action in all_actions {
                    assert!(
                        !object_allows(engine, kind, action),
                        "expected {engine:?} {kind:?} to reject {action:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn sidebar_selection_does_not_highlight_ambiguous_unknown_kind() {
        // Explicit kind matches only that kind
        assert!(sidebar_row_matches_selection(
            "public",
            Some("sys_stat_statements"),
            Some(ObjectKind::Function),
            None,
            "public",
            "sys_stat_statements",
            ObjectKind::Function,
        ));
        assert!(!sidebar_row_matches_selection(
            "public",
            Some("sys_stat_statements"),
            Some(ObjectKind::Function),
            None,
            "public",
            "sys_stat_statements",
            ObjectKind::View,
        ));

        // Unknown kind with ambiguous inference (None) must NOT match any row
        assert!(!sidebar_row_matches_selection(
            "public",
            Some("sys_stat_statements"),
            None,
            None,
            "public",
            "sys_stat_statements",
            ObjectKind::View,
        ));
        assert!(!sidebar_row_matches_selection(
            "public",
            Some("sys_stat_statements"),
            None,
            None,
            "public",
            "sys_stat_statements",
            ObjectKind::Function,
        ));

        // Unknown kind with unambiguous inference highlights only the inferred kind
        assert!(sidebar_row_matches_selection(
            "public",
            Some("users"),
            None,
            Some(ObjectKind::Table),
            "public",
            "users",
            ObjectKind::Table,
        ));
        assert!(!sidebar_row_matches_selection(
            "public",
            Some("users"),
            None,
            Some(ObjectKind::Table),
            "public",
            "users",
            ObjectKind::View,
        ));
    }

    #[test]
    fn loading_tracker_handles_overlapping_scopes() {
        let mut tracker = LoadingTracker::default();
        assert!(!tracker.is_any());

        tracker.begin(LoadingScope::Structure, "Loading `users`…");
        tracker.begin(LoadingScope::Content, "Loading `users`…");
        assert!(tracker.structure());
        assert!(tracker.content());
        assert!(tracker.is_any());
        assert_eq!(tracker.active_label(), "Loading `users`…");

        tracker.end(LoadingScope::Structure);
        assert!(!tracker.structure());
        assert!(tracker.content());
        assert!(tracker.is_any());

        tracker.end(LoadingScope::Content);
        assert!(!tracker.content());
        assert!(!tracker.is_any());

        // Extra end calls saturate cleanly at 0
        tracker.end(LoadingScope::Content);
        assert!(!tracker.is_any());
    }

    #[test]
    fn loading_tracker_reference_counts_same_scope() {
        let mut tracker = LoadingTracker::default();
        tracker.begin(LoadingScope::Objects, "Req 1");
        tracker.begin(LoadingScope::Objects, "Req 2");
        tracker.end(LoadingScope::Objects);
        assert!(tracker.objects());
        tracker.end(LoadingScope::Objects);
        assert!(!tracker.objects());
    }
}
