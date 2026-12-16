//! Method group extracted from `root.rs` so `AceApp` stays the GPUI entity.

use crate::gui::console::ConsoleLog;
use crate::gui::data_grid::{AceGridDelegate, QueryGridAction};
use crate::gui::favorites::save_favorite_passwords;
use crate::gui::root::{
    new_input, query_editor_placeholder, read_input_val, refresh_draft_placeholders, set_input_val,
    AceApp,
};
use crate::gui::runtime::{
    connect_session, expand_home, fetch_database_columns, fetch_structure, fetch_table_page,
    index_rows, relation_rows, relation_table_names, structure_column_rows, test_connection,
    tokio_rt, trigger_rows,
};
use crate::gui::sql_complete::{ColumnHint, SchemaCatalog, SqlCompletionProvider};
use crate::gui::sql_highlight::sql_highlighter_factory;
use crate::gui::state::{
    LoadingScope, LoadingTracker, ModalState, NoticeTone, ObjectAction, QueryDrawerTab,
    WorkspaceSession,
};
use crate::gui::window_tabs::{snapshot_for_duplicate, DuplicateTabSnapshot};
use crate::i18n::{filter_ops_localized, t, t_str, tf, Msg};
use crate::views::MainViewTab;
use ace_core::{
    validate_connection, AceResult, ConnectionInfo, ConnectionMethod, EngineKind, SshOptions,
    SslOptions, TimeZoneMode, VaultOptions,
};
use ace_driver::meta::{ObjectKind, TableMeta, TriggerMeta};
use ace_driver::query::CancelToken;
use ace_sql::database_switch_reconnects;
use ace_store::HistoryStore;
use gpui_kit::component::input::{EditorState, InputEvent};
use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::component::IndexPath;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use uuid::Uuid;

impl AceApp {
    pub(crate) fn set_engine(
        &mut self,
        engine: EngineKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let port_input = self.active_tab().draft.inputs.port.clone();
        let host_input = self.active_tab().draft.inputs.host.clone();
        let user_input = self.active_tab().draft.inputs.user.clone();
        {
            let d = &mut self.active_tab_mut().draft;
            d.engine = engine;
            d.form_error = None;
            d.test_status = None;
            if engine == EngineKind::Sqlite
                || !ConnectionMethod::for_engine(engine).contains(&d.method)
            {
                d.method = ConnectionMethod::Tcp;
            }
        }
        let default_port = ConnectionInfo::default_port_for_engine(engine);
        if default_port > 0 {
            set_input_val(&port_input, default_port.to_string(), window, cx);
            if read_input_val(&host_input, cx).trim().is_empty() {
                set_input_val(&host_input, "127.0.0.1", window, cx);
            }
            let current_user = read_input_val(&user_input, cx);
            let is_default_user = ["", "root", "postgres", "system"]
                .iter()
                .any(|u| current_user == *u);
            if is_default_user {
                let next_user = engine.default_user();
                if current_user != next_user {
                    set_input_val(&user_input, next_user.to_string(), window, cx);
                }
            }
        }
        refresh_draft_placeholders(&self.active_tab().draft, window, cx);
        cx.notify();
    }

    pub(crate) fn build_form_info(&self, cx: &App) -> ConnectionInfo {
        let d = &self.active_tab().draft;
        let mut info = ConnectionInfo::default();
        if let Some(fav_id) = d.selected_favorite {
            info.id = fav_id;
        }
        info.name = read_input_val(&d.inputs.name, cx);
        info.engine = d.engine;
        info.method = d.method;
        info.host = read_input_val(&d.inputs.host, cx);
        let port = read_input_val(&d.inputs.port, cx);
        let default_port = if d.engine == EngineKind::Oracle && !port.trim().is_empty() {
            0
        } else {
            ConnectionInfo::default_port_for_engine(d.engine)
        };
        info.port = port.trim().parse().unwrap_or(default_port);
        info.user = read_input_val(&d.inputs.user, cx);

        let typed_pwd = read_input_val(&d.inputs.password, cx);
        info.password = if !typed_pwd.is_empty() {
            Some(typed_pwd)
        } else {
            d.retained_password.clone()
        };

        let db = read_input_val(&d.inputs.database, cx);
        info.database = if db.trim().is_empty() { None } else { Some(db) };

        let sock = read_input_val(&d.inputs.socket, cx);
        info.socket_path = if sock.trim().is_empty() {
            None
        } else {
            Some(sock)
        };

        info.color_index = d.color_index;
        if d.engine != EngineKind::Oracle {
            info.timezone = match &d.timezone {
                TimeZoneMode::Fixed(_) => {
                    TimeZoneMode::Fixed(read_input_val(&d.inputs.timezone_fixed, cx))
                }
                other => other.clone(),
            };
            info.use_compression = d.use_compression;
            info.allow_data_local_infile = d.allow_data_local_infile;
            info.enable_cleartext_plugin = d.enable_cleartext_plugin;

            let mut ssl = SslOptions {
                enabled: d.use_ssl || d.method == ConnectionMethod::AwsIam,
                request_rsa_key: d.request_rsa_key,
                verify_server_cert: d.verify_server_cert,
                ..Default::default()
            };
            let ssl_key = read_input_val(&d.inputs.ssl_key, cx);
            let ssl_cert = read_input_val(&d.inputs.ssl_cert, cx);
            let ssl_ca = read_input_val(&d.inputs.ssl_ca, cx);
            if !ssl_key.trim().is_empty() {
                ssl.client_key_path = Some(ssl_key);
            }
            if !ssl_cert.trim().is_empty() {
                ssl.client_cert_path = Some(ssl_cert);
            }
            if !ssl_ca.trim().is_empty() {
                ssl.ca_cert_path = Some(ssl_ca);
            }
            info.ssl = ssl;
        }

        if d.method == ConnectionMethod::SshTunnel {
            let key = read_input_val(&d.inputs.ssh_key, cx);
            let remote = if d.engine == EngineKind::Oracle {
                String::new()
            } else {
                read_input_val(&d.inputs.ssh_remote_socket, cx)
            };
            let ssh_pwd = read_input_val(&d.inputs.ssh_password, cx);
            info.ssh = Some(SshOptions {
                host: read_input_val(&d.inputs.ssh_host, cx),
                port: read_input_val(&d.inputs.ssh_port, cx).parse().unwrap_or(22),
                user: read_input_val(&d.inputs.ssh_user, cx),
                password: if ssh_pwd.is_empty() {
                    None
                } else {
                    Some(ssh_pwd)
                },
                private_key_path: if key.trim().is_empty() {
                    None
                } else {
                    Some(expand_home(key.trim()))
                },
                passphrase: None,
                use_ssh_config: true,
                remote_socket_path: if remote.trim().is_empty() {
                    None
                } else {
                    Some(remote)
                },
            });
        }

        if d.method == ConnectionMethod::AwsIam {
            info.aws.enabled = true;
            let profile = read_input_val(&d.inputs.aws_profile, cx);
            let region = read_input_val(&d.inputs.aws_region, cx);
            info.aws.profile = if profile.trim().is_empty() {
                Some("default".into())
            } else {
                Some(profile)
            };
            info.aws.region = if region.trim().is_empty() {
                None
            } else {
                Some(region)
            };
        }

        if d.method == ConnectionMethod::Vault {
            let vhost = read_input_val(&d.inputs.vault_host, cx);
            let vport = read_input_val(&d.inputs.vault_port, cx)
                .parse()
                .unwrap_or(443);
            let oidc = read_input_val(&d.inputs.vault_oidc, cx);
            let mount = read_input_val(&d.inputs.vault_mount, cx);
            let role = read_input_val(&d.inputs.vault_role, cx);
            info.vault = VaultOptions {
                enabled: true,
                host: if vhost.trim().is_empty() {
                    None
                } else {
                    Some(vhost)
                },
                port: vport,
                oidc_mount: if oidc.trim().is_empty() {
                    None
                } else {
                    Some(oidc)
                },
                mount_path: if mount.trim().is_empty() {
                    None
                } else {
                    Some(mount)
                },
                role: if role.trim().is_empty() {
                    None
                } else {
                    Some(role)
                },
                credentials_path: None,
            };
        }

        if d.engine == EngineKind::Sqlite {
            info.host.clear();
            info.port = 0;
            info.method = ConnectionMethod::Tcp;
        }

        info.sanitize_inputs();
        info
    }
    pub(crate) fn test_active_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab().draft.testing {
            return;
        }
        let info = self.build_form_info(cx);
        if let Err(e) = validate_connection(&info) {
            self.active_tab_mut().draft.form_error = Some(e);
            cx.notify();
            return;
        }
        let tab_id = self.active_tab().id;
        {
            let d = &mut self.active_tab_mut().draft;
            d.testing = true;
            d.form_error = None;
            d.test_status = None;
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { test_connection(&info).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Connection(e.to_string())));

            this.update_in(cx, |this, _window, cx| {
                if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.draft.testing = false;
                    match res {
                        Ok(msg) => {
                            tab.draft.test_status =
                                Some((true, tf(Msg::ConnectedWithMsg, &[("msg", &msg)])))
                        }
                        Err(e) => tab.draft.test_status = Some((false, e.to_string())),
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn connect_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab().draft.connecting {
            return;
        }
        let info = self.build_form_info(cx);
        let tab_id = self.active_tab().id;
        self.connect_tab(tab_id, info, None, window, cx);
    }

    pub(crate) fn connect_tab(
        &mut self,
        tab_id: Uuid,
        info: ConnectionInfo,
        restore: Option<DuplicateTabSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.draft.connecting {
            return;
        }
        if let Err(e) = validate_connection(&info) {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.draft.form_error = Some(e);
            }
            cx.notify();
            return;
        }
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.draft.connecting = true;
            tab.draft.form_error = None;
            tab.draft.test_status = None;
        }
        cx.notify();

        let console = ConsoleLog::new();
        let console_for_bg = console.clone();
        let info_for_bg = info.clone();
        let oracle_schema = restore
            .as_ref()
            .and_then(|snapshot| snapshot.oracle_schema.clone());

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    connect_session(&info_for_bg, console_for_bg, oracle_schema.as_deref()).await
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Connection(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(bundle) => {
                        // Persist updated password if connecting via an existing saved favorite
                        let saved = this
                            .tabs
                            .iter()
                            .find(|t| t.id == tab_id)
                            .and_then(|tab| tab.draft.selected_favorite)
                            .is_none_or(|id| save_favorite_passwords(id, &info));
                        let mut session = this.build_workspace_session(
                            tab_id,
                            info.clone(),
                            bundle,
                            console,
                            window,
                            cx,
                        );
                        if !saved {
                            session.status = t_str(Msg::FavoritePasswordSaveFailed).to_owned();
                        }
                        if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id) {
                            tab.draft.connecting = false;
                            tab.session = Some(session);
                        } else {
                            let conn = session.conn;
                            tokio_rt().spawn(async move {
                                let _ = conn.close().await;
                            });
                            cx.notify();
                            return;
                        }
                        if let Some(restore) = restore {
                            this.apply_duplicate_restore(tab_id, restore, window, cx);
                        } else if let Some(session) = this.session_by_tab_mut(tab_id) {
                            let key = session.query_draft_key.clone();
                            let editor = session.query_editor.clone();
                            this.restore_query_draft(&editor, &key, window, cx);
                        }
                    }
                    Err(e) => {
                        if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id) {
                            tab.draft.connecting = false;
                            tab.draft.form_error = Some(e.to_string());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn apply_duplicate_restore(
        &mut self,
        tab_id: Uuid,
        restore: DuplicateTabSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut schema_to_expand: Option<String> = None;
        if let Some(session) = self.session_by_tab_mut(tab_id) {
            session.main_tab = restore.main_tab;
            let editor = session.query_editor.clone();
            if !restore.query_sql.is_empty() {
                editor.update(cx, |e, cx| {
                    e.set_value(restore.query_sql.clone(), window, cx)
                });
            }
            if session.uses_schema_browser() {
                if let Some(schema) = restore.selected_schema.as_deref().filter(|s| !s.is_empty()) {
                    session.current_schema = schema.to_string();
                    if let Some(objs) = session.schema_objects.get(schema).cloned() {
                        session.objects = objs;
                        session.expanded_schemas.insert(schema.to_string());
                    } else if session.schemas.iter().any(|s| s == schema) {
                        schema_to_expand = Some(schema.to_string());
                    }
                }
            }
        }
        if let Some(schema) = schema_to_expand {
            self.expand_schema_in(tab_id, schema, window, cx);
        }
        if let Some(table) = restore.selected_table.filter(|t| !t.is_empty()) {
            let kind = restore.selected_kind.or_else(|| {
                self.session_by_tab_mut(tab_id)
                    .and_then(|s| s.infer_object_kind(s.object_schema(), &table))
            });
            self.select_table_kind_in(tab_id, table, kind, window, cx);
        }
    }

    pub(crate) fn build_workspace_session(
        &mut self,
        tab_id: Uuid,
        info: ConnectionInfo,
        bundle: crate::gui::runtime::ConnectedBundle,
        console: ConsoleLog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> WorkspaceSession {
        let db_items: Vec<SharedString> =
            bundle.databases.iter().cloned().map(Into::into).collect();
        let selected_db_ix = bundle
            .databases
            .iter()
            .position(|d| d == &bundle.current_db)
            .map(IndexPath::new);
        let db_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(db_items), selected_db_ix, window, cx)
                .searchable(true)
        });

        let filter_cols: Vec<SharedString> = vec![t(Msg::CustomWhere)];
        let filter_col_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(filter_cols),
                Some(IndexPath::new(0)),
                window,
                cx,
            )
            .searchable(true)
        });
        let filter_ops: Vec<SharedString> = filter_ops_localized()
            .into_iter()
            .map(|(l, _)| l.into())
            .collect();
        let filter_op_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(filter_ops),
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });

        let content_filter_value = new_input(window, cx, "", t(Msg::FilterValuePlaceholder), false);

        let cell_edit_input = new_input(window, cx, "", t(Msg::EditSelectedCell), false);

        let query_cell_edit_input = new_input(window, cx, "", t(Msg::EditCell), false);

        let content_table = cx.new(|cx| {
            TableState::new(
                AceGridDelegate::new(t(Msg::NoRows), true).with_row_multi_select(),
                window,
                cx,
            )
            .row_selectable(true)
            .col_resizable(true)
            .sortable(true)
            .row_header(false)
        });

        let structure_table = cx.new(|cx| {
            TableState::new(AceGridDelegate::new(t(Msg::NoColumns), false), window, cx)
                .row_selectable(true)
                .col_resizable(true)
        });

        let index_table = cx.new(|cx| {
            TableState::new(AceGridDelegate::new(t(Msg::NoIndexes), false), window, cx)
                .row_selectable(true)
                .col_resizable(true)
        });

        let relation_table = cx.new(|cx| {
            TableState::new(
                AceGridDelegate::new(t(Msg::NoForeignKeys), false),
                window,
                cx,
            )
            .row_selectable(true)
            .col_resizable(true)
        });

        let trigger_table = cx.new(|cx| {
            TableState::new(AceGridDelegate::new(t(Msg::NoTriggers), false), window, cx)
                .row_selectable(true)
                .col_resizable(true)
        });

        let query_result_table = cx.new(|cx| {
            TableState::new(
                AceGridDelegate::new(t(Msg::RunQueryToSeeResults), false).with_row_multi_select(),
                window,
                cx,
            )
            .row_selectable(true)
            .col_resizable(true)
            .row_header(false)
        });

        let object_filter = new_input(window, cx, "", t(Msg::FilterTables), false);
        let console_filter = new_input(window, cx, "", t(Msg::FilterConsole), false);
        let schema_catalog = SchemaCatalog::new();
        schema_catalog.set_databases(bundle.databases.clone());
        schema_catalog.set_schemas(bundle.schemas.clone());
        if bundle.query_schema == bundle.current_schema {
            schema_catalog.set_objects(
                bundle.current_db.clone(),
                bundle.query_schema.clone(),
                &bundle.objects,
            );
        } else {
            schema_catalog.set_objects(
                bundle.current_db.clone(),
                bundle.query_schema.clone(),
                &[],
            );
            schema_catalog.set_schema_tables(&bundle.current_schema, &bundle.objects);
        }

        // Silently load all column definitions for SQL autocomplete in the background
        {
            let raw_conn = bundle.raw_conn.clone();
            let engine = info.engine;
            let db_for_cols = bundle.current_schema.clone();
            let tbl_names = relation_table_names(&bundle.objects);
            let catalog_bg = schema_catalog.clone();
            tokio_rt().spawn(async move {
                let cols =
                    fetch_database_columns(&raw_conn, engine, &db_for_cols, &tbl_names).await;
                catalog_bg.set_schema_columns(&db_for_cols, cols);
            });
        }

        let provider_catalog = schema_catalog.clone();
        let query_editor = cx.new(|cx| {
            let mut ed = EditorState::new(window, cx)
                .language("sql")
                .placeholder(query_editor_placeholder());
            ed.set_highlighter_factory(sql_highlighter_factory(), cx);
            ed.lsp_mut().completion_provider =
                Some(Rc::new(SqlCompletionProvider::new(provider_catalog)));
            ed
        });

        let query_draft_key = self.query_draft_key_for(tab_id, &info);
        let mut session = WorkspaceSession {
            info,
            conn: bundle.conn,
            raw_conn: bundle.raw_conn,
            schema_catalog,
            ddl_catalog: bundle.ddl_catalog,
            server_info: bundle.server_info,
            console,
            console_open: false,
            console_filter,
            databases: bundle.databases,
            current_db: bundle.current_db,
            current_schema: bundle.current_schema,
            query_schema: bundle.query_schema,
            schemas: bundle.schemas,
            schema_objects: bundle.schema_objects,
            expanded_schemas: bundle.expanded_schemas,
            collapsed_sidebar_groups: HashSet::new(),
            db_select,
            objects: bundle.objects,
            object_filter,
            object_list_scroll: UniformListScrollHandle::new(),
            search_matches: HashMap::new(),
            search_query: String::new(),
            search_seq: 0,
            selected_table: None,
            selected_kind: None,
            main_tab: MainViewTab::Content,
            table_meta: None,
            triggers: Vec::new(),
            structure_table,
            index_table,
            relation_table,
            trigger_table,
            selected_structure_row: None,
            selected_index_row: None,
            selected_relation_row: None,
            selected_trigger_row: None,
            content_table,
            content_columns: Vec::new(),
            content_raw: None,
            row_count: None,
            row_count_is_estimate: false,
            page_offset: 0,
            page_size: ace_store::load_settings()
                .unwrap_or_default()
                .table
                .page_size(),
            sort_column: None,
            sort_desc: false,
            where_clause: None,
            filter_col_select,
            filter_op_select,
            content_filter_value,
            selected_cell: None,
            cell_edit_input,
            table_comment_input: new_input(window, cx, "", t(Msg::TableComment), false),
            query_draft_key,
            query_editor,
            query_results: Vec::new(),
            query_source_sqls: Vec::new(),
            query_result_origins: Vec::new(),
            active_result_idx: 0,
            query_result_table,
            query_message: String::new(),
            query_error: None,
            query_cancel: None,
            query_drawer: QueryDrawerTab::History,
            query_drawer_open: false,
            query_cell_edit_input,
            query_edit: None,
            query_edit_meta: None,
            query_edit_ignore_blur: false,
            status: bundle.status,
            loading: LoadingTracker::default(),
            table_load_seq: 0,
            objects_load_seq: 0,
            schema_load_seqs: HashMap::new(),
            active_cancel: None,
            subscriptions: Vec::new(),
        };
        Self::bind_workspace_session(tab_id, &mut session, window, cx);
        session
    }

    fn bind_workspace_session(
        tab_id: Uuid,
        session: &mut WorkspaceSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut subscriptions = Vec::new();
        let weak_self = cx.entity().downgrade();
        let on_sort: crate::gui::data_grid::SortHandler = Rc::new(move |col, sort, window, cx| {
            let _ = weak_self.update(cx, |this, cx| {
                this.apply_content_sort(col, sort, window, cx);
            });
        });

        let supports_mutations = session.supports_gui_mutations();
        let content_cell_click = {
            let weak_self = cx.entity().downgrade();
            Rc::new(move |row, col, window: &mut Window, cx: &mut App| {
                let _ = weak_self.update(cx, |this, cx| {
                    this.on_select_content_cell(row, col, window, cx);
                });
            })
        };
        let content_cell_double = {
            let weak_self = cx.entity().downgrade();
            Rc::new(move |row, col, window: &mut Window, cx: &mut App| {
                let _ = weak_self.update(cx, |this, cx| {
                    this.on_select_content_cell(row, col, window, cx);
                    this.open_selected_cell_editor(window, cx);
                });
            })
        };
        let content_grid_action = {
            let weak_self = cx.entity().downgrade();
            Rc::new(move |action, window: &mut Window, cx: &mut App| {
                let _ = weak_self.update(cx, |this, cx| match action {
                    QueryGridAction::SelectAll => this.select_all_content_rows(window, cx),
                    QueryGridAction::DeleteSelected => this.request_delete_content_rows(window, cx),
                    QueryGridAction::EditSelectedRows => this.open_edit_row_modal(window, cx),
                });
            })
        };
        session.content_table.update(cx, |table, _| {
            let delegate = table.delegate_mut();
            delegate.set_allow_row_edit(true);
            delegate.set_on_sort(on_sort);
            delegate.set_on_cell_click(content_cell_click);
            delegate.set_on_cell_double_click(content_cell_double);
            delegate.set_on_grid_action(content_grid_action, supports_mutations);
        });

        let query_edit_handler = {
            let weak_self = cx.entity().downgrade();
            Rc::new(move |row, col, window: &mut Window, cx: &mut App| {
                let _ = weak_self.update(cx, |this, cx| {
                    this.begin_query_cell_edit(row, col, window, cx);
                });
            })
        };
        let query_grid_action = {
            let weak_self = cx.entity().downgrade();
            Rc::new(move |action, window: &mut Window, cx: &mut App| {
                let _ = weak_self.update(cx, |this, cx| match action {
                    QueryGridAction::SelectAll => this.select_all_query_result_rows(window, cx),
                    QueryGridAction::DeleteSelected => {
                        this.request_delete_query_result_rows(window, cx)
                    }
                    QueryGridAction::EditSelectedRows => {}
                });
            })
        };
        session.query_result_table.update(cx, |table, _| {
            let delegate = table.delegate_mut();
            delegate.set_on_cell_double_click(query_edit_handler);
            delegate.set_on_grid_action(query_grid_action, supports_mutations);
        });

        let db_sub = cx.subscribe_in(
            &session.db_select,
            window,
            move |this, _, ev: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                if let SelectEvent::Confirm(Some(db_name)) = ev {
                    this.switch_database(db_name.to_string(), window, cx);
                }
            },
        );
        subscriptions.push(db_sub);

        let filter_enter_sub = cx.subscribe_in(
            &session.content_filter_value,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_content_filter(window, cx);
                }
            },
        );
        subscriptions.push(filter_enter_sub);

        let cell_enter_sub = cx.subscribe_in(
            &session.cell_edit_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.save_inline_cell_edit(false, window, cx);
                }
            },
        );
        subscriptions.push(cell_enter_sub);

        let query_cell_edit_sub = cx.subscribe_in(
            &session.query_cell_edit_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => {
                    this.commit_query_cell_edit(false, window, cx);
                }
                InputEvent::Blur => {
                    this.commit_query_cell_edit(false, window, cx);
                }
                _ => {}
            },
        );
        subscriptions.push(query_cell_edit_sub);

        let content_sub = cx.subscribe_in(
            &session.content_table,
            window,
            move |this, _, ev: &TableEvent, window, cx| match ev {
                TableEvent::SelectRow(r) => this.on_content_row_click(*r, window, cx),
                TableEvent::RightClickedRow(Some(r)) => this.on_content_right_click(*r, window, cx),
                _ => {}
            },
        );
        subscriptions.push(content_sub);

        let struct_sub = cx.subscribe_in(
            &session.structure_table,
            window,
            move |this, _, ev: &TableEvent, window, cx| match ev {
                TableEvent::SelectRow(r) => {
                    if let Some(s) = this.session_by_tab_mut(tab_id) {
                        s.selected_structure_row = Some(*r);
                    }
                    cx.notify();
                }
                TableEvent::DoubleClickedRow(r) => {
                    if let Some(s) = this.session_by_tab_mut(tab_id) {
                        s.selected_structure_row = Some(*r);
                    }
                    this.open_edit_selected_column_modal(window, cx);
                }
                _ => {}
            },
        );
        subscriptions.push(struct_sub);

        let idx_sub = cx.subscribe_in(
            &session.index_table,
            window,
            move |this, _, ev: &TableEvent, _window, cx| {
                if let TableEvent::SelectRow(r) = ev {
                    if let Some(s) = this.session_by_tab_mut(tab_id) {
                        s.selected_index_row = Some(*r);
                    }
                    cx.notify();
                }
            },
        );
        subscriptions.push(idx_sub);

        let rel_sub = cx.subscribe_in(
            &session.relation_table,
            window,
            move |this, _, ev: &TableEvent, _window, cx| {
                if let TableEvent::SelectRow(r) = ev {
                    if let Some(s) = this.session_by_tab_mut(tab_id) {
                        s.selected_relation_row = Some(*r);
                    }
                    cx.notify();
                }
            },
        );
        subscriptions.push(rel_sub);

        let trg_sub = cx.subscribe_in(
            &session.trigger_table,
            window,
            move |this, _, ev: &TableEvent, _window, cx| {
                if let TableEvent::SelectRow(r) = ev {
                    if let Some(s) = this.session_by_tab_mut(tab_id) {
                        s.selected_trigger_row = Some(*r);
                    }
                    cx.notify();
                }
            },
        );
        subscriptions.push(trg_sub);

        let qres_sub = cx.subscribe_in(
            &session.query_result_table,
            window,
            move |this, _, ev: &TableEvent, window, cx| match ev {
                TableEvent::SelectRow(r) => this.on_query_result_row_click(*r, window, cx),
                TableEvent::RightClickedRow(Some(r)) => {
                    this.on_query_result_right_click(*r, window, cx)
                }
                _ => {}
            },
        );
        subscriptions.push(qres_sub);

        subscriptions.push(cx.subscribe_in(
            &session.object_filter,
            window,
            move |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.schedule_schema_search(tab_id, window, cx);
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &session.console_filter,
            window,
            |_this, _, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));

        let qed_sub = cx.subscribe_in(
            &session.query_editor,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.schedule_save_query_drafts(window, cx);
                }
                if matches!(
                    ev,
                    InputEvent::PressEnter {
                        secondary: true,
                        ..
                    }
                ) {
                    this.run_custom_query(true, window, cx);
                }
            },
        );
        subscriptions.push(qed_sub);
        session.subscriptions = subscriptions;
    }

    #[cfg(windows)]
    pub(crate) fn move_workspace_session(
        tab_id: Uuid,
        session: &mut WorkspaceSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // GPUI Kit's Select search input subscribes to the window that created it.
        // Recreate these controls with the same committed selections in the new window.
        let databases: Vec<SharedString> =
            session.databases.iter().cloned().map(Into::into).collect();
        let mut filter_columns = vec![t(Msg::CustomWhere)];
        filter_columns.extend(
            session
                .content_columns
                .iter()
                .cloned()
                .map(SharedString::from),
        );
        let filter_ops = filter_ops_localized()
            .into_iter()
            .map(|(label, _)| label.into())
            .collect();
        for (select, items, searchable) in [
            (&mut session.db_select, databases, true),
            (&mut session.filter_col_select, filter_columns, true),
            (&mut session.filter_op_select, filter_ops, false),
        ] {
            let selected = select.read(cx).selected_value().cloned();
            let index = selected
                .and_then(|value| items.iter().position(|item| *item == value))
                .map(IndexPath::new);
            *select = cx.new(|cx| {
                SelectState::new(SearchableVec::new(items), index, window, cx)
                    .searchable(searchable)
            });
        }
        Self::bind_workspace_session(tab_id, session, window, cx);
    }

    pub(crate) fn session_by_tab_mut(&mut self, tab_id: Uuid) -> Option<&mut WorkspaceSession> {
        self.tabs
            .iter_mut()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.session.as_mut())
    }

    pub(crate) fn disconnect_active_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.active_tab_mut().session.take() {
            if let Some(cancel) = &session.query_cancel {
                cancel.cancel();
            }
            self.save_session_query_draft(&session, cx);
            let conn = session.conn;
            tokio_rt().spawn(async move {
                let _ = conn.close().await;
            });
        }
        self.modal = None;
        cx.notify();
    }

    pub(crate) fn set_main_tab(&mut self, tab: MainViewTab, cx: &mut Context<Self>) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.main_tab = tab;
        }
        cx.notify();
    }

    pub(crate) fn toggle_console(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.console_open = !s.console_open;
        }
        cx.notify();
    }

    pub(crate) fn set_session_status(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.status = msg.into();
        }
        cx.notify();
    }

    /// Show a blocking notice modal on the active tab.
    pub(crate) fn show_notice(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        tone: NoticeTone,
        cx: &mut Context<Self>,
    ) {
        self.modal = Some(ModalState::Notice {
            title: title.into(),
            message: message.into(),
            tone,
        });
        cx.notify();
    }

    /// Show a blocking error notice for the active tab.
    pub(crate) fn show_error_notice(
        &mut self,
        title: impl Into<String>,
        detail: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        self.show_error_notice_for_tab(tab_id, title, detail, cx);
    }

    /// Record an action failure on `tab_id` and show a blocking error modal only
    /// if `tab_id` is still active so background tasks never hijack another tab.
    pub(crate) fn show_error_notice_for_tab(
        &mut self,
        tab_id: Uuid,
        title: impl Into<String>,
        detail: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let title = title.into();
        let detail = detail.into();
        if let Some(s) = self.session_by_tab_mut(tab_id) {
            s.status = format!("{title}: {detail}");
        }
        if self.active_tab().id == tab_id {
            self.modal = Some(ModalState::Notice {
                title,
                message: detail,
                tone: NoticeTone::Error,
            });
        }
        cx.notify();
    }

    // ─── Database & Table Navigation ────────────────────────────────────────

    pub(crate) fn switch_database(
        &mut self,
        database: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let already_connecting = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .is_some_and(|t| t.draft.connecting);
        let Some(session) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        if session.current_db == database {
            return;
        }
        // Postgres and Kingbase cannot change database on a live connection, so
        // Ace opens a new one. Keep the workspace session on screen until that
        // connection succeeds — clearing it first would flash the connection
        // (home) screen, and a failed reconnect would leave the user there.
        if database_switch_reconnects(session.info.engine) {
            if session.loading.objects() || already_connecting {
                return;
            }
            let mut info = session.info.clone();
            info.database = Some(database.clone());
            let console = session.console.clone();
            let old_conn = session.conn.clone();
            if let Some(session) = self.active_tab().session.as_ref() {
                self.save_session_query_draft(session, cx);
            }
            let Some(session) = self.active_tab_mut().session.as_mut() else {
                return;
            };
            session.loading.begin(
                LoadingScope::Objects,
                tf(Msg::LoadingDatabase, &[("name", &database)]),
            );
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.draft.connecting = true;
                tab.draft.form_error = None;
            }
            cx.notify();

            let info_for_bg = info.clone();
            let console_for_bg = console.clone();
            cx.spawn_in(window, async move |this, cx| {
                let res = tokio_rt()
                    .spawn(async move { connect_session(&info_for_bg, console_for_bg, None).await })
                    .await
                    .unwrap_or_else(|e| Err(ace_core::AceError::Connection(e.to_string())));

                this.update_in(cx, |this, window, cx| {
                    match res {
                        Ok(bundle) => {
                            tokio_rt().spawn(async move {
                                let _ = old_conn.close().await;
                            });
                            let saved = this
                                .tabs
                                .iter()
                                .find(|t| t.id == tab_id)
                                .and_then(|tab| tab.draft.selected_favorite)
                                .is_none_or(|id| save_favorite_passwords(id, &info));
                            let mut session = this.build_workspace_session(
                                tab_id,
                                info.clone(),
                                bundle,
                                console,
                                window,
                                cx,
                            );
                            if !saved {
                                session.status = t_str(Msg::FavoritePasswordSaveFailed).to_owned();
                            }
                            if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id) {
                                tab.draft.connecting = false;
                                tab.session = Some(session);
                            } else {
                                let conn = session.conn;
                                tokio_rt().spawn(async move {
                                    let _ = conn.close().await;
                                });
                                cx.notify();
                                return;
                            }
                            if let Some(session) = this.session_by_tab_mut(tab_id) {
                                let key = session.query_draft_key.clone();
                                let editor = session.query_editor.clone();
                                this.restore_query_draft(&editor, &key, window, cx);
                            }
                        }
                        Err(e) => {
                            if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id) {
                                tab.draft.connecting = false;
                            }
                            if let Some(s) = this.session_by_tab_mut(tab_id) {
                                s.loading.end(LoadingScope::Objects);
                                s.status = e.to_string();
                            }
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }
        let conn = session.conn.clone();
        let is_oracle = session.info.engine == EngineKind::Oracle;
        let expected_conn_id = conn.id();
        session.objects_load_seq = session.objects_load_seq.wrapping_add(1);
        session.invalidate_all_schema_loads();
        session.search_seq = session.search_seq.wrapping_add(1);
        let req_seq = session.objects_load_seq;
        session.loading.begin(
            LoadingScope::Objects,
            tf(Msg::LoadingDatabase, &[("name", &database)]),
        );
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    let objects = if is_oracle {
                        let objects = conn.list_objects(&database).await?;
                        conn.use_database(&database).await?;
                        objects
                    } else {
                        conn.use_database(&database).await?;
                        conn.list_objects(&database).await?
                    };
                    AceResult::Ok((database, objects))
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Objects);
                    if s.conn.id() != expected_conn_id || s.objects_load_seq != req_seq {
                        cx.notify();
                        return;
                    }
                    match res {
                        Ok((db, objects)) => {
                            let raw_conn = s.raw_conn.clone();
                            let engine = s.info.engine;
                            let catalog = s.schema_catalog.clone();
                            let tbl_names = relation_table_names(&objects);
                            catalog.set_objects(db.clone(), db.clone(), &objects);
                            let db_bg = db.clone();
                            tokio_rt().spawn(async move {
                                let cols =
                                    fetch_database_columns(&raw_conn, engine, &db_bg, &tbl_names)
                                        .await;
                                catalog.set_schema_columns(&db_bg, cols);
                            });

                            s.current_db = db.clone();
                            s.current_schema = db.clone();
                            s.query_schema = db.clone();
                            s.schemas.clear();
                            s.schema_objects.clear();
                            s.expanded_schemas.clear();
                            s.search_matches.clear();
                            s.search_query.clear();
                            s.search_seq = s.search_seq.wrapping_add(1);
                            s.schema_load_seqs.clear();
                            s.objects = objects;
                            s.table_load_seq = s.table_load_seq.wrapping_add(1);
                            if let Some(prev) = s.active_cancel.take() {
                                prev.cancel();
                            }
                            s.selected_table = None;
                            s.selected_kind = None;
                            s.invalidate_row_count();
                            s.table_meta = None;
                            s.triggers.clear();
                            s.selected_cell = None;
                            s.content_columns.clear();
                            s.query_result_origins.clear();
                            s.clear_content_page(cx);
                            s.structure_table.update(cx, |t, cx| {
                                t.delegate_mut().clear();
                                t.refresh(cx);
                            });
                            s.index_table.update(cx, |t, cx| {
                                t.delegate_mut().clear();
                                t.refresh(cx);
                            });
                            s.relation_table.update(cx, |t, cx| {
                                t.delegate_mut().clear();
                                t.refresh(cx);
                            });
                            s.trigger_table.update(cx, |t, cx| {
                                t.delegate_mut().clear();
                                t.refresh(cx);
                            });
                            s.status = if engine == EngineKind::Oracle {
                                tf(Msg::SchemaLabel, &[("schema", &db)])
                            } else {
                                tf(Msg::DatabaseLabel, &[("db", &db)])
                            };
                        }
                        Err(e) => {
                            let msg = if is_oracle {
                                let previous =
                                    s.databases.iter().position(|name| name == &s.current_db);
                                s.db_select.update(cx, |state, cx| {
                                    state.set_selected_index(
                                        previous.map(IndexPath::new),
                                        window,
                                        cx,
                                    );
                                });
                                Msg::SwitchSchemaError
                            } else {
                                Msg::SwitchDbError
                            };
                            s.status = tf(msg, &[("error", &e.to_string())]);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn refresh_databases_and_tables(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(session) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        let conn = session.conn.clone();
        let expected_conn_id = conn.id();
        let uses_schema = session.uses_schema_browser();
        let active_schema = session.object_schema().to_string();
        let query_schema = session.query_schema.clone();
        let mut target_schemas: Vec<String> = if uses_schema {
            let mut list: Vec<String> = session.expanded_schemas.iter().cloned().collect();
            if !active_schema.is_empty() && !list.iter().any(|s| s == &active_schema) {
                list.push(active_schema.clone());
            }
            if !query_schema.is_empty() && !list.iter().any(|s| s == &query_schema) {
                list.push(query_schema.clone());
            }
            list
        } else if active_schema.is_empty() {
            Vec::new()
        } else {
            vec![active_schema.clone()]
        };
        target_schemas.sort();
        target_schemas.dedup();

        session.objects_load_seq = session.objects_load_seq.wrapping_add(1);
        session.invalidate_all_schema_loads();
        session.search_seq = session.search_seq.wrapping_add(1);
        let req_seq = session.objects_load_seq;
        session
            .loading
            .begin(LoadingScope::Objects, t_str(Msg::RefreshingDatabases));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    let dbs = conn.list_databases().await?;
                    let schemas = if uses_schema {
                        conn.list_schemas().await.unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let mut fetched: Vec<(String, Vec<ace_driver::meta::DatabaseObject>)> =
                        Vec::new();
                    for sch in target_schemas {
                        if uses_schema && !schemas.is_empty() && !schemas.iter().any(|s| s == &sch)
                        {
                            continue;
                        }
                        if let Ok(objs) = conn.list_objects(&sch).await {
                            fetched.push((sch, objs));
                        }
                    }
                    AceResult::Ok((dbs, schemas, fetched))
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                let mut rerun_search = false;
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Objects);
                    if s.conn.id() != expected_conn_id || s.objects_load_seq != req_seq {
                        cx.notify();
                        return;
                    }
                    match res {
                        Ok((dbs, schemas, fetched)) => {
                            let cur = s.current_db.clone();
                            s.schema_catalog.set_databases(dbs.clone());
                            if s.uses_schema_browser() {
                                let refreshed_set: HashSet<String> =
                                    fetched.iter().map(|(sch, _)| sch.clone()).collect();
                                s.schemas = schemas.clone();
                                s.prune_and_invalidate_schemas(&schemas, &refreshed_set);
                                s.schema_catalog.retain_schemas(&schemas, &refreshed_set);
                                s.search_matches.clear();
                                s.search_seq = s.search_seq.wrapping_add(1);
                                rerun_search = !s.object_filter.read(cx).value().trim().is_empty();

                                for (sch, objs) in &fetched {
                                    s.replace_schema_objects(sch, objs.clone());
                                    if sch == &active_schema {
                                        s.expanded_schemas.insert(sch.clone());
                                    }
                                    s.schema_catalog.set_schema_tables(sch, objs);

                                    let raw_conn = s.raw_conn.clone();
                                    let engine = s.info.engine;
                                    let catalog = s.schema_catalog.clone();
                                    let tbl_names = relation_table_names(objs);
                                    let sch_bg = sch.clone();
                                    tokio_rt().spawn(async move {
                                        let cols = fetch_database_columns(
                                            &raw_conn,
                                            engine,
                                            &sch_bg,
                                            &tbl_names,
                                        )
                                        .await;
                                        catalog.set_schema_columns(&sch_bg, cols);
                                    });
                                }
                                let query_sch = s.query_schema.clone();
                                s.schema_catalog.set_active_schema(&query_sch);
                            } else {
                                s.schemas.clear();
                                s.schema_objects.clear();
                                s.expanded_schemas.clear();
                                s.schema_catalog.set_schemas(Vec::new());
                                let objs = fetched
                                    .into_iter()
                                    .next()
                                    .map(|(_, o)| o)
                                    .unwrap_or_default();
                                s.schema_catalog
                                    .set_objects(cur.clone(), active_schema.clone(), &objs);
                                let raw_conn = s.raw_conn.clone();
                                let engine = s.info.engine;
                                let catalog = s.schema_catalog.clone();
                                let tbl_names = relation_table_names(&objs);
                                let db_bg = active_schema.clone();
                                tokio_rt().spawn(async move {
                                    let cols = fetch_database_columns(
                                        &raw_conn,
                                        engine,
                                        &db_bg,
                                        &tbl_names,
                                    )
                                    .await;
                                    catalog.set_schema_columns(&db_bg, cols);
                                });
                                s.replace_schema_objects(&active_schema, objs);
                            }

                            s.databases = dbs.clone();
                            let items: Vec<SharedString> =
                                dbs.into_iter().map(Into::into).collect();
                            let sel = s
                                .databases
                                .iter()
                                .position(|d| d == &cur)
                                .map(IndexPath::new);
                            s.db_select.update(cx, |sel_state, cx| {
                                sel_state.set_items(SearchableVec::new(items), window, cx);
                                sel_state.set_selected_index(sel, window, cx);
                            });
                            let total_count = if s.uses_schema_browser() {
                                s.schema_objects.values().map(|v| v.len()).sum()
                            } else {
                                s.objects.len()
                            };
                            s.status = tf(
                                Msg::RefreshedObjects,
                                &[("count", &total_count.to_string())],
                            );
                        }
                        Err(e) => s.status = tf(Msg::RefreshFailed, &[("error", &e.to_string())]),
                    }
                }
                if rerun_search {
                    this.schedule_schema_search(tab_id, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn refresh_current_database_objects(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        self.refresh_database_objects_in(tab_id, window, cx);
    }

    pub(super) fn refresh_database_objects_in(
        &mut self,
        tab_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_by_tab_mut(tab_id) else {
            return;
        };
        let active_schema = session.object_schema().to_string();
        if active_schema.is_empty() && !session.uses_schema_browser() {
            return;
        }
        let conn = session.conn.clone();
        let expected_conn_id = conn.id();
        let uses_schema = session.uses_schema_browser();
        let query_schema = session.query_schema.clone();
        let mut target_schemas: Vec<String> = if uses_schema {
            let mut list: Vec<String> = session.expanded_schemas.iter().cloned().collect();
            if !active_schema.is_empty() && !list.iter().any(|s| s == &active_schema) {
                list.push(active_schema.clone());
            }
            if !query_schema.is_empty() && !list.iter().any(|s| s == &query_schema) {
                list.push(query_schema.clone());
            }
            list
        } else {
            vec![active_schema.clone()]
        };
        target_schemas.sort();
        target_schemas.dedup();

        session.objects_load_seq = session.objects_load_seq.wrapping_add(1);
        session.invalidate_all_schema_loads();
        session.search_seq = session.search_seq.wrapping_add(1);
        let req_seq = session.objects_load_seq;
        session
            .loading
            .begin(LoadingScope::Objects, t_str(Msg::RefreshingTables));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    if uses_schema {
                        let schemas = conn.list_schemas().await?;
                        let mut fetched = Vec::new();
                        for sch in target_schemas {
                            if !schemas.iter().any(|s| s == &sch) {
                                continue;
                            }
                            if let Ok(objs) = conn.list_objects(&sch).await {
                                fetched.push((sch, objs));
                            }
                        }
                        AceResult::Ok((Some(schemas), fetched))
                    } else {
                        let objs = conn.list_objects(&active_schema).await?;
                        AceResult::Ok((None, vec![(active_schema, objs)]))
                    }
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, window, cx| {
                let mut rerun_search = false;
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Objects);
                    if s.conn.id() != expected_conn_id || s.objects_load_seq != req_seq {
                        cx.notify();
                        return;
                    }
                    match res {
                        Ok((schemas_opt, fetched)) => {
                            let cur = s.current_db.clone();
                            if s.uses_schema_browser() {
                                let refreshed_set: HashSet<String> =
                                    fetched.iter().map(|(sch, _)| sch.clone()).collect();
                                if let Some(schemas) = schemas_opt {
                                    s.schemas = schemas.clone();
                                    s.prune_and_invalidate_schemas(&schemas, &refreshed_set);
                                    s.schema_catalog.retain_schemas(&schemas, &refreshed_set);
                                }
                                s.search_matches.clear();
                                s.search_seq = s.search_seq.wrapping_add(1);
                                rerun_search = !s.object_filter.read(cx).value().trim().is_empty();
                                for (sch, objs) in &fetched {
                                    s.replace_schema_objects(sch, objs.clone());
                                    s.schema_catalog.set_schema_tables(sch, objs);

                                    let raw_conn = s.raw_conn.clone();
                                    let engine = s.info.engine;
                                    let catalog = s.schema_catalog.clone();
                                    let tbl_names = relation_table_names(objs);
                                    let sch_bg = sch.clone();
                                    tokio_rt().spawn(async move {
                                        let cols = fetch_database_columns(
                                            &raw_conn,
                                            engine,
                                            &sch_bg,
                                            &tbl_names,
                                        )
                                        .await;
                                        catalog.set_schema_columns(&sch_bg, cols);
                                    });
                                }
                                let query_sch = s.query_schema.clone();
                                s.schema_catalog.set_active_schema(&query_sch);
                                let total_count: usize =
                                    s.schema_objects.values().map(|v| v.len()).sum();
                                s.status = tf(
                                    Msg::ObjectsCount,
                                    &[("count", &total_count.to_string())],
                                );
                            } else if let Some((sch, objs)) = fetched.into_iter().next() {
                                s.schema_catalog
                                    .set_objects(cur.clone(), sch.clone(), &objs);
                                let raw_conn = s.raw_conn.clone();
                                let engine = s.info.engine;
                                let catalog = s.schema_catalog.clone();
                                let tbl_names = relation_table_names(&objs);
                                let sch_bg = sch.clone();
                                tokio_rt().spawn(async move {
                                    let cols = fetch_database_columns(
                                        &raw_conn,
                                        engine,
                                        &sch_bg,
                                        &tbl_names,
                                    )
                                    .await;
                                    catalog.set_schema_columns(&sch_bg, cols);
                                });
                                let count = objs.len();
                                s.replace_schema_objects(&sch, objs);
                                s.status = tf(Msg::ObjectsCount, &[("count", &count.to_string())]);
                            }
                        }
                        Err(e) => s.status = tf(Msg::ErrorWithMsg, &[("error", &e.to_string())]),
                    }
                }
                if rerun_search {
                    this.schedule_schema_search(tab_id, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Refresh a single schema's objects & autocomplete columns without touching other schemas.
    pub(crate) fn refresh_schema_objects(
        &mut self,
        schema: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(session) = self.session_by_tab_mut(tab_id) else {
            return;
        };
        if schema.is_empty() {
            return;
        }
        let conn = session.conn.clone();
        let expected_conn_id = conn.id();
        let seq_entry = session.schema_load_seqs.entry(schema.clone()).or_insert(0);
        *seq_entry = seq_entry.wrapping_add(1);
        let req_seq = *seq_entry;
        session.loading.begin(
            LoadingScope::Objects,
            tf(Msg::LoadingSchema, &[("name", &schema)]),
        );
        cx.notify();

        let schema_bg = schema.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { conn.list_objects(&schema_bg).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, _window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Objects);
                    if s.conn.id() != expected_conn_id
                        || s.schema_load_seqs.get(&schema).copied() != Some(req_seq)
                    {
                        cx.notify();
                        return;
                    }
                    match res {
                        Ok(objs) => {
                            let count = objs.len();
                            s.schema_catalog.set_schema_tables(&schema, &objs);
                            let raw_conn = s.raw_conn.clone();
                            let engine = s.info.engine;
                            let catalog = s.schema_catalog.clone();
                            let tbl_names = relation_table_names(&objs);
                            let schema_for_cols = schema.clone();
                            tokio_rt().spawn(async move {
                                let cols = fetch_database_columns(
                                    &raw_conn,
                                    engine,
                                    &schema_for_cols,
                                    &tbl_names,
                                )
                                .await;
                                catalog.set_schema_columns(&schema_for_cols, cols);
                            });
                            s.replace_schema_objects(&schema, objs);
                            s.search_matches.remove(&schema);
                            s.status = tf(Msg::ObjectsCount, &[("count", &count.to_string())]);
                        }
                        Err(e) => s.status = tf(Msg::ErrorWithMsg, &[("error", &e.to_string())]),
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Debounced cross-schema metadata search so collapsed schemas are searchable.
    pub(crate) fn schedule_schema_search(
        &mut self,
        tab_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_by_tab_mut(tab_id) else {
            return;
        };
        if !session.uses_schema_browser() {
            return;
        }
        let query = session.object_filter.read(cx).value().trim().to_string();
        session.search_seq = session.search_seq.wrapping_add(1);
        let seq = session.search_seq;
        session.search_query = query.clone();
        if query.is_empty() {
            session.search_matches.clear();
            return;
        }
        let raw_conn = session.raw_conn.clone();
        let expected_conn_id = session.conn.id();
        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    raw_conn.search_objects(&query).await
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, _window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    if s.conn.id() != expected_conn_id || s.search_seq != seq {
                        return;
                    }
                    if let Ok(rows) = res {
                        let mut grouped: HashMap<String, Vec<ace_driver::meta::DatabaseObject>> =
                            HashMap::new();
                        for (schema, obj) in rows {
                            grouped.entry(schema).or_default().push(obj);
                        }
                        s.search_matches = grouped;
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Select a sidebar object identified by schema, name and kind.
    pub(crate) fn select_sidebar_object(
        &mut self,
        schema: String,
        table: String,
        kind: ObjectKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        if let Some(session) = self.session_by_tab_mut(tab_id) {
            if session.uses_schema_browser() {
                session.current_schema = schema.clone();
                if let Some(objs) = session.schema_objects.get(&schema).cloned() {
                    session.objects = objs;
                }
            }
        }
        self.select_table_kind_in(tab_id, table, Some(kind), window, cx);
    }

    pub(crate) fn toggle_sidebar_group(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(session) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        if !session.collapsed_sidebar_groups.remove(&key) {
            session.collapsed_sidebar_groups.insert(key);
        }
        cx.notify();
    }

    pub(crate) fn toggle_schema_expanded(
        &mut self,
        schema: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(session) = self.session_by_tab_mut(tab_id) else {
            return;
        };
        if session.expanded_schemas.contains(&schema) {
            session.expanded_schemas.remove(&schema);
            cx.notify();
            return;
        }
        self.expand_schema_in(tab_id, schema, window, cx);
    }

    pub(crate) fn expand_schema_in(
        &mut self,
        tab_id: Uuid,
        schema: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_by_tab_mut(tab_id) else {
            return;
        };
        session.expanded_schemas.insert(schema.clone());
        if session.schema_objects.contains_key(&schema) {
            cx.notify();
            return;
        }
        let conn = session.conn.clone();
        let expected_conn_id = conn.id();
        let seq_entry = session.schema_load_seqs.entry(schema.clone()).or_insert(0);
        *seq_entry = seq_entry.wrapping_add(1);
        let req_seq = *seq_entry;
        session.loading.begin(
            LoadingScope::Objects,
            tf(Msg::LoadingSchema, &[("name", &schema)]),
        );
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let schema_bg = schema.clone();
            let res = tokio_rt()
                .spawn(async move { conn.list_objects(&schema_bg).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, _window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Objects);
                    if s.conn.id() != expected_conn_id
                        || s.schema_load_seqs.get(&schema).copied() != Some(req_seq)
                    {
                        cx.notify();
                        return;
                    }
                    match res {
                        Ok(objs) => {
                            let count = objs.len();
                            // Expanding a schema folder only caches its objects for completion;
                            // it must NOT switch `current_schema` or clear other schemas' columns.
                            s.schema_catalog.set_schema_tables(&schema, &objs);
                            let raw_conn = s.raw_conn.clone();
                            let engine = s.info.engine;
                            let catalog = s.schema_catalog.clone();
                            let tbl_names = relation_table_names(&objs);
                            let schema_for_cols = schema.clone();
                            tokio_rt().spawn(async move {
                                let cols = fetch_database_columns(
                                    &raw_conn,
                                    engine,
                                    &schema_for_cols,
                                    &tbl_names,
                                )
                                .await;
                                catalog.set_schema_columns(&schema_for_cols, cols);
                            });
                            s.replace_schema_objects(&schema, objs);
                            s.search_matches.remove(&schema);
                            s.status = tf(Msg::ObjectsCount, &[("count", &count.to_string())]);
                        }
                        Err(e) => {
                            s.expanded_schemas.remove(&schema);
                            s.status = tf(Msg::ErrorWithMsg, &[("error", &e.to_string())]);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn select_table_kind_in(
        &mut self,
        tab_id: Uuid,
        table: String,
        kind: Option<ObjectKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page_size = ace_store::load_settings()
            .unwrap_or_default()
            .table
            .page_size();
        let Some(session) = self.session_by_tab_mut(tab_id) else {
            return;
        };
        session.page_size = page_size;
        let conn = session.conn.clone();
        let expected_conn_id = conn.id();
        let db = session.object_schema().to_string();

        // Always bump request sequence and cancel any in-flight load before returning
        // or spawning new work, so stale responses from a previous table can never
        // overwrite a routine or newly selected object.
        session.table_load_seq = session.table_load_seq.wrapping_add(1);
        let seq = session.table_load_seq;
        if let Some(prev) = session.active_cancel.take() {
            prev.cancel();
        }

        session.selected_kind = match kind {
            Some(k) => Some(k),
            None if session.selected_table.as_deref() == Some(table.as_str())
                && session.selected_kind.is_some() =>
            {
                session.selected_kind
            }
            None => session.infer_object_kind(&db, &table),
        };
        let expected_kind = session.selected_kind;
        session.selected_table = Some(table.clone());
        session.table_meta = None;
        session.triggers.clear();
        session.row_count = None;
        session.row_count_is_estimate = false;
        session.page_offset = 0;
        session.sort_column = None;
        session.sort_desc = false;
        session.where_clause = None;
        session.selected_cell = None;
        session.selected_structure_row = None;
        session.selected_index_row = None;
        session.selected_relation_row = None;
        session.selected_trigger_row = None;
        session.content_columns.clear();
        session.content_raw = None;

        // Functions/procedures (and other non-browsable kinds) clear all detail panes and stop.
        if !session.can_perform(&db, &table, expected_kind, ObjectAction::BrowseData) {
            let comment_in = session.table_comment_input.clone();
            session.content_table.update(cx, |t, cx| {
                t.clear_selection(cx);
                t.delegate_mut().clear();
                t.refresh(cx);
            });
            session.structure_table.update(cx, |t, cx| {
                t.clear_selection(cx);
                t.delegate_mut().clear();
                t.refresh(cx);
            });
            session.index_table.update(cx, |t, cx| {
                t.clear_selection(cx);
                t.delegate_mut().clear();
                t.refresh(cx);
            });
            session.relation_table.update(cx, |t, cx| {
                t.clear_selection(cx);
                t.delegate_mut().clear();
                t.refresh(cx);
            });
            session.trigger_table.update(cx, |t, cx| {
                t.clear_selection(cx);
                t.delegate_mut().clear();
                t.refresh(cx);
            });
            set_input_val(&comment_in, "", window, cx);
            if session.is_selected_routine() {
                session.status = tf(
                    Msg::RoutineBrowseOnly,
                    &[("schema", &db), ("name", &table)],
                );
            } else {
                session.status = t_str(Msg::UnsupportedObjectOperation).to_string();
            }
            cx.notify();
            return;
        }

        let cancel = CancelToken::new();
        session.active_cancel = Some(cancel.child());
        session.loading.begin(
            LoadingScope::Structure,
            tf(Msg::LoadingTable, &[("table", &table)]),
        );
        session.loading.begin(
            LoadingScope::Content,
            tf(Msg::LoadingTable, &[("table", &table)]),
        );
        let filter_inp = session.content_filter_value.clone();
        set_input_val(&filter_inp, "", window, cx);
        cx.notify();

        let tbl_a = table.clone();
        let tbl_b = table.clone();
        let conn_a = conn.clone();
        let db_a = db.clone();
        let expected_table = table.clone();
        let expected_schema = db.clone();
        let metadata_table = table.clone();
        let metadata_schema = db.clone();

        cx.spawn_in(window, async move |this, cx| {
            let content_res = tokio_rt()
                .spawn(async move {
                    fetch_table_page(&conn, &db, &tbl_b, page_size, 0, None, None, cancel).await
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Content);
                    if s.conn.id() != expected_conn_id
                        || s.table_load_seq != seq
                        || s.object_schema() != expected_schema
                        || s.selected_table.as_deref() != Some(expected_table.as_str())
                        || s.selected_kind != expected_kind
                    {
                        cx.notify();
                        return;
                    }
                    s.active_cancel = None;
                    match content_res {
                        Ok(page) => {
                            s.content_columns = page.columns.clone();
                            s.update_page_row_count(page.total_count, page.cells.len(), 0);
                            s.content_raw = Some(page.raw_result);
                            let mut filter_items: Vec<SharedString> = vec![t(Msg::CustomWhere)];
                            filter_items.extend(page.columns.iter().cloned().map(Into::into));
                            s.filter_col_select.update(cx, |sel, cx| {
                                sel.set_items(SearchableVec::new(filter_items), window, cx);
                                sel.set_selected_index(Some(IndexPath::new(0)), window, cx);
                            });
                            s.content_table.update(cx, |t, cx| {
                                t.clear_selection(cx);
                                t.delegate_mut()
                                    .set_data(page.columns, page.cells, None, false);
                                t.refresh(cx);
                            });
                            s.status = tf(
                                Msg::TableRows,
                                &[
                                    ("db", &s.current_db),
                                    ("table", &table),
                                    ("count", &s.row_count_label()),
                                ],
                            );
                        }
                        Err(ace_core::AceError::Cancelled) => {
                            s.status = t_str(Msg::QueryCancelled).to_string();
                        }
                        Err(e) => {
                            s.status = tf(Msg::ContentError, &[("error", &e.to_string())]);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
            let struct_res = tokio_rt()
                .spawn(async move { fetch_structure(&conn_a, &db_a, &tbl_a).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            // Load metadata after displaying the first page.
            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Structure);
                    if s.conn.id() == expected_conn_id
                        && s.table_load_seq == seq
                        && s.selected_table.as_deref() == Some(metadata_table.as_str())
                        && s.object_schema() == metadata_schema
                        && s.selected_kind == expected_kind
                    {
                        if let Ok((meta, triggers)) = struct_res {
                            apply_structure_to_session(s, meta, triggers, window, cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn reload_selected_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab_id = self.active_tab().id;
        let sel = self
            .active_tab()
            .session
            .as_ref()
            .and_then(|s| s.selected_table.clone().map(|t| (t, s.selected_kind)));
        if let Some((table, kind)) = sel {
            self.select_table_kind_in(tab_id, table, kind, window, cx);
        }
    }

    pub(crate) fn toggle_pin_selected_table(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let db = s.object_schema().to_string();
        self.toggle_pin_table(&db, &table, cx);
    }

    pub(crate) fn toggle_pin_table(&mut self, db: &str, table: &str, cx: &mut Context<Self>) {
        let key = (db.to_string(), table.to_string());
        if let Ok(store) = HistoryStore::open() {
            if self.pinned_tables.contains(&key) {
                let _ = store.unpin_table(db, table);
                self.pinned_tables.retain(|p| p != &key);
            } else {
                let _ = store.pin_table(db, table);
                self.pinned_tables.push(key);
            }
        }
        cx.notify();
    }

    pub(crate) fn unpin_table_if_pinned(&mut self, db: &str, table: &str) {
        let key = (db.to_string(), table.to_string());
        if !self.pinned_tables.contains(&key) {
            return;
        }
        if let Ok(store) = HistoryStore::open() {
            let _ = store.unpin_table(db, table);
        }
        self.pinned_tables.retain(|p| p != &key);
    }

    pub(crate) fn retarget_pinned_table(&mut self, db: &str, old_name: &str, new_name: &str) {
        let old = (db.to_string(), old_name.to_string());
        if !self.pinned_tables.contains(&old) {
            return;
        }
        if let Ok(store) = HistoryStore::open() {
            let _ = store.unpin_table(db, old_name);
            let _ = store.pin_table(db, new_name);
        }
        self.pinned_tables.retain(|p| p != &old);
        let new = (db.to_string(), new_name.to_string());
        if !self.pinned_tables.contains(&new) {
            self.pinned_tables.push(new);
        }
    }

    pub(crate) fn copy_table_name(&mut self, database: &str, table: &str, cx: &mut Context<Self>) {
        let text = crate::gui::table_list_menu::copy_table_name_text(database, table);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.set_session_status(t_str(Msg::TableNameCopied), cx);
    }

    pub(crate) fn open_table_in_new_window(
        &mut self,
        schema: String,
        table: String,
        kind: Option<ObjectKind>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.active_tab().session.as_ref() else {
            return;
        };
        let selected_schema = if schema.is_empty() {
            None
        } else {
            Some(schema)
        };
        let snapshot = snapshot_for_duplicate(
            &session.info,
            &session.current_db,
            selected_schema,
            Some(table),
            kind,
            MainViewTab::Content,
            String::new(),
        );
        crate::gui::root::open_connected_window(snapshot, cx);
    }

    /// Stop the in-flight content/query request: flip the cancel token, bump
    /// load seq so late results are ignored, clear loading UI, and ask the
    /// server to kill the backend query when supported.
    pub(crate) fn cancel_active_work(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        let Some(cancel) = session.active_cancel.take() else {
            return;
        };
        cancel.cancel();
        session.table_load_seq = session.table_load_seq.wrapping_add(1);
        while session.loading.content() {
            session.loading.end(LoadingScope::Content);
        }
        while session.loading.query() {
            session.loading.end(LoadingScope::Query);
        }
        session.status = t_str(Msg::QueryCancelled).to_string();
        if session.main_tab == MainViewTab::CustomQuery {
            session.query_error = None;
            session.query_message = t_str(Msg::QueryCancelled).to_string();
        }
        cx.notify();
    }
}

// ─── Content Pagination, Sort, Filter, Cell Edit & Row Ops ──────────────
pub(crate) fn apply_structure_to_session(
    session: &mut WorkspaceSession,
    meta: TableMeta,
    triggers: Vec<TriggerMeta>,
    window: &mut Window,
    cx: &mut Context<AceApp>,
) {
    let (sc, sr) = structure_column_rows(&meta.columns);
    session.structure_table.update(cx, |t, cx| {
        t.clear_selection(cx);
        t.delegate_mut().set_data(sc, sr, None, false);
        t.refresh(cx);
    });
    let (ic, ir) = index_rows(&meta.indexes);
    session.index_table.update(cx, |t, cx| {
        t.clear_selection(cx);
        t.delegate_mut().set_data(ic, ir, None, false);
        t.refresh(cx);
    });
    let (rc, rr) = relation_rows(&meta.foreign_keys);
    session.relation_table.update(cx, |t, cx| {
        t.clear_selection(cx);
        t.delegate_mut().set_data(rc, rr, None, false);
        t.refresh(cx);
    });
    let (tc, tr) = trigger_rows(&triggers);
    session.trigger_table.update(cx, |t, cx| {
        t.clear_selection(cx);
        t.delegate_mut().set_data(tc, tr, None, false);
        t.refresh(cx);
    });
    let comment = meta.comment.clone().unwrap_or_default();
    let comment_in = session.table_comment_input.clone();
    set_input_val(&comment_in, comment, window, cx);
    let col_hints: Vec<ColumnHint> = meta.columns.iter().map(ColumnHint::from).collect();
    let schema_key = if meta.database.is_empty() {
        session.object_schema().to_string()
    } else {
        meta.database.clone()
    };
    session
        .schema_catalog
        .set_table_columns(&schema_key, &meta.name, col_hints);
    session.table_meta = Some(meta);
    session.triggers = triggers;
}
