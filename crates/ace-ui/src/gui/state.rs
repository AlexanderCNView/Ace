//! Strongly-typed GUI state models for Ace (Sequel Ace multi-tab architecture).

use crate::gui::console::ConsoleLog;
use crate::gui::data_grid::{AceGridDelegate, GridCell};
use crate::gui::ddl_form::SelectOption;
use crate::gui::field_editors::{FieldEditorMode, ImageStorageKind};
use crate::gui::sql_complete::SchemaCatalog;
use crate::views::MainViewTab;
use ace_core::{ConnectionInfo, ConnectionMethod, EngineKind, TimeZoneMode};
use ace_driver::meta::{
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
use std::collections::HashMap;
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
    /// Object namespace for metadata and DDL. PostgreSQL schema (`public` by
    /// default), MySQL/MariaDB database, or SQLite `main`.
    pub current_schema: String,
    pub db_select: Entity<SelectState<SearchableVec<SharedString>>>,

    pub objects: Vec<DatabaseObject>,
    pub object_filter: Entity<InputState>,
    pub object_list_scroll: UniformListScrollHandle,
    pub selected_table: Option<String>,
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
            self.objects
                .iter()
                .find(|object| Some(&object.name) == self.selected_table.as_ref())
                .and_then(|object| object.rows_estimate)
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
    DropTable(String),
    TruncateTable(String),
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
        old_name: String,
        new_name: Entity<InputState>,
    },
    DuplicateTable {
        old_name: String,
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
    use super::{LoadingScope, LoadingTracker};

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
