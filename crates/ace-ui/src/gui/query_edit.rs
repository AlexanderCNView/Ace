//! Method group extracted from `root.rs` so `AceApp` stays the GPUI entity.

use crate::gui::data_grid::GridCell;
use crate::gui::root::{new_input, read_input_val, set_input_val, AceApp};
use crate::gui::runtime::{
    exec_single_sql, query_result_to_cells, resolve_query_result_origin, run_sql_multi, tokio_rt,
};
use crate::gui::state::{
    LoadingScope, ModalState, NoticeTone, PendingQueryDelete, PendingQueryUpdate, QueryCellEdit,
    QueryResultOrigin, RowDeleteTarget, WorkspaceSession,
};
use crate::i18n::{t, t_str, tf, Msg};
use crate::views::MainViewTab;
use ace_core::AceError;
use ace_driver::meta::{ObjectKind, TableMeta};
use ace_driver::query::{CancelToken, StatementKind};
use ace_sql::{
    build_query_result_delete, build_query_result_update, value_from_edited_text,
    QueryDeleteRequest, QueryUpdateError, QueryUpdateRequest,
};
use ace_store::HistoryStore;
use gpui_kit::component::input::InputState;
use gpui_kit::*;
use uuid::Uuid;

impl AceApp {
    pub(crate) fn run_custom_query(
        &mut self,
        current_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let editor = s.query_editor.read(cx);
        let full_sql = editor.value().to_string();
        let selected = editor.selected_text().to_string();
        let cursor_offset = editor.cursor();
        let sql_to_run = if current_only {
            if !selected.trim().is_empty() {
                selected
            } else {
                ace_sql::statement_at_cursor(&full_sql, cursor_offset)
                    .unwrap_or_else(|| full_sql.clone())
            }
        } else {
            full_sql
        };

        self.run_editor_sql(sql_to_run, false, window, cx);
    }

    fn run_editor_sql(
        &mut self,
        sql_to_run: String,
        explain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if s.loading.query() {
            return;
        }
        if sql_to_run.trim().is_empty() {
            return;
        }
        self.execute_query_sql(tab_id, sql_to_run, explain, window, cx);
    }

    /// Execute the given SQL in query tab and show its results.
    fn execute_query_sql(
        &mut self,
        tab_id: Uuid,
        sql_to_run: String,
        explain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.session_by_tab_mut(tab_id) else {
            return;
        };
        let conn = s.conn.clone();
        let raw_conn = s.raw_conn.clone();
        let engine = s.info.engine;
        let query_schema = s.query_schema.clone();
        let session_id = s.info.id.to_string();
        let sql_history = sql_to_run.clone();
        let cancel = CancelToken::new();
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading
                .begin(LoadingScope::Query, t_str(Msg::RunningQuery));
            s.query_cancel = Some(cancel.clone());
            s.main_tab = MainViewTab::CustomQuery;
            s.query_error = None;
            s.query_message = t_str(Msg::Running).to_string();
            s.active_cancel = Some(cancel.child());
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    let out = if explain {
                        crate::gui::runtime::run_explain(&conn, &sql_to_run, cancel).await?
                    } else {
                        run_sql_multi(&conn, &sql_to_run, cancel).await?
                    };
                    let mut non_empty_sets = Vec::new();
                    let mut source_sqls = Vec::new();
                    let mut origins = Vec::new();
                    for (i, result) in out.results.into_iter().enumerate() {
                        if result.columns.is_empty() {
                            continue;
                        }
                        let sql = out
                            .statements
                            .get(i)
                            .cloned()
                            .unwrap_or_else(|| sql_to_run.clone());
                        let origin = resolve_query_result_origin(
                            &raw_conn,
                            engine,
                            &query_schema,
                            sql.clone(),
                            &result,
                        )
                        .await;
                        source_sqls.push(sql);
                        origins.push(origin);
                        non_empty_sets.push(result);
                    }
                    Ok::<_, AceError>((
                        out.total_duration_ms,
                        out.total_affected,
                        out.statement_count,
                        non_empty_sets,
                        source_sqls,
                        origins,
                    ))
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.query_cancel = None;
                    s.loading.end(LoadingScope::Query);
                    s.active_cancel = None;
                    match res {
                        Ok((ms, affected, count, non_empty_sets, source_sqls, origins)) => {
                            s.query_error = None;
                            s.active_result_idx = 0;
                            s.query_source_sqls = source_sqls;
                            s.query_result_origins = origins;
                            s.query_edit = None;
                            s.query_edit_meta = None;
                            s.query_edit_ignore_blur = true;
                            if let Some(first) = non_empty_sets.first() {
                                let (cols, cells) = query_result_to_cells(first);
                                let rows_n = cells.len();
                                s.query_result_table.update(cx, |t, cx| {
                                    t.clear_selection(cx);
                                    t.delegate_mut().clear_editing();
                                    t.delegate_mut().set_data(cols, cells, None, false);
                                    t.refresh(cx);
                                });
                                s.query_message = if non_empty_sets.len() > 1 {
                                    tf(
                                        Msg::ResultSetsRowsTime,
                                        &[
                                            ("count", &non_empty_sets.len().to_string()),
                                            ("rows", &rows_n.to_string()),
                                            ("ms", &ms.to_string()),
                                        ],
                                    )
                                } else {
                                    tf(
                                        Msg::RowsTime,
                                        &[("rows", &rows_n.to_string()), ("ms", &ms.to_string())],
                                    )
                                };
                            } else {
                                s.query_result_table.update(cx, |t, cx| {
                                    t.delegate_mut().clear();
                                    t.refresh(cx);
                                });
                                s.query_message = tf(
                                    Msg::OkStatementsAffected,
                                    &[
                                        ("count", &count.to_string()),
                                        ("affected", &affected.to_string()),
                                        ("ms", &ms.to_string()),
                                    ],
                                );
                            }
                            s.query_results = non_empty_sets;
                            this.prefetch_query_edit_meta(tab_id, window, cx);

                            if let Ok(store) = HistoryStore::open() {
                                let _ = store.add_history(
                                    Some(&session_id),
                                    &sql_history,
                                    true,
                                    ms,
                                    None,
                                );
                                this.query_history = store.recent(50).unwrap_or_default();
                            }
                        }
                        Err(AceError::Cancelled) => {
                            s.query_error = None;
                            s.query_message = t_str(Msg::QueryCancelled).to_string();
                            s.status = t_str(Msg::QueryCancelled).to_string();
                        }
                        Err(e) => {
                            let err_s = e.to_string();
                            s.query_error = Some(err_s.clone());
                            s.query_message = t_str(Msg::QueryFailed).to_string();
                            s.query_results.clear();
                            s.query_source_sqls.clear();
                            s.query_result_origins.clear();
                            s.query_edit = None;
                            s.query_edit_meta = None;
                            if let Ok(store) = HistoryStore::open() {
                                let _ = store.add_history(
                                    Some(&session_id),
                                    &sql_history,
                                    false,
                                    0,
                                    Some(&err_s),
                                );
                                this.query_history = store.recent(50).unwrap_or_default();
                            }
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn cancel_editor_query(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = self
            .active_tab()
            .session
            .as_ref()
            .and_then(|session| session.query_cancel.as_ref())
        {
            token.cancel();
            cx.notify();
        }
    }

    pub(crate) fn current_query_source_sql(session: &WorkspaceSession) -> Option<String> {
        session
            .query_result_origins
            .get(session.active_result_idx)
            .map(|o| o.source_sql.clone())
            .or_else(|| {
                session
                    .query_source_sqls
                    .get(session.active_result_idx)
                    .cloned()
            })
            .filter(|s| !s.trim().is_empty())
    }

    pub(crate) fn current_query_origin(session: &WorkspaceSession) -> Option<&QueryResultOrigin> {
        session.query_result_origins.get(session.active_result_idx)
    }

    /// Resolve the real schema/database that served the active query result.
    /// Never falls back to `session.current_schema` (the sidebar selection) on PostgreSQL/Kingbase.
    pub(crate) fn resolved_query_result_schema(
        session: &WorkspaceSession,
        explicit_from_sql: Option<&str>,
    ) -> Option<String> {
        resolve_query_schema_for_edit(
            session.uses_schema_browser(),
            &session.query_schema,
            Self::current_query_origin(session),
            explicit_from_sql,
        )
    }

    pub(crate) fn query_edit_table_meta<'a>(
        session: &'a WorkspaceSession,
        database: &str,
        table: &str,
    ) -> Option<&'a TableMeta> {
        if let Some(meta) = session.query_edit_meta.as_ref() {
            if table_meta_matches(meta, database, table) {
                return Some(meta);
            }
        }
        if session.selected_table.as_deref() == Some(table)
            && session.object_schema() == database
        {
            if let Some(meta) = session.table_meta.as_ref() {
                if table_meta_matches(meta, database, table) {
                    return Some(meta);
                }
            }
        }
        None
    }

    pub(crate) fn object_is_view(session: &WorkspaceSession, schema: &str, table: &str) -> bool {
        session.objects_in_schema(schema).iter().any(|o| {
            o.name == table && matches!(o.kind, ObjectKind::View | ObjectKind::MaterializedView)
        })
    }

    pub(crate) fn focus_input(
        entity: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        entity.update(cx, |state, cx| {
            state.focus(window, cx);
            state.select_all(window, cx);
        });
    }

    pub(crate) fn exit_query_cell_edit(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        s.query_edit = None;
        s.query_edit_ignore_blur = true;
        s.query_result_table.update(cx, |t, cx| {
            t.delegate_mut().clear_editing();
            t.refresh(cx);
        });
    }

    pub(crate) fn restore_query_cell(
        &mut self,
        row: usize,
        col: usize,
        original: GridCell,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_result_table.update(cx, |t, cx| {
                t.delegate_mut().set_cell(row, col, original);
                t.delegate_mut().clear_editing();
                t.refresh(cx);
            });
            s.query_edit = None;
            s.query_edit_ignore_blur = true;
        }
    }

    pub(crate) fn apply_query_cell_display(
        &mut self,
        row: usize,
        col: usize,
        cell: GridCell,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_result_table.update(cx, |t, cx| {
                t.delegate_mut().set_cell(row, col, cell);
                t.delegate_mut().clear_editing();
                t.refresh(cx);
            });
        }
    }

    pub(crate) fn show_query_edit_notice(
        &mut self,
        title: &str,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.status = message.clone();
        }
        self.modal = Some(ModalState::Notice {
            title: title.into(),
            message,
            tone: NoticeTone::Info,
        });
        cx.notify();
    }

    pub(crate) fn begin_query_cell_edit(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal.is_some() {
            return;
        }
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.supports_gui_mutations() {
            return;
        }
        if let Some(edit) = s.query_edit.as_ref() {
            if edit.row == row && edit.col == col {
                return;
            }
        }
        let Some(cell) = s
            .query_result_table
            .read(cx)
            .delegate()
            .cell(row, col)
            .cloned()
        else {
            return;
        };
        let input = s.query_cell_edit_input.clone();
        let edit_value = if cell.is_null {
            String::new()
        } else {
            cell.display.clone()
        };
        set_input_val(&input, edit_value, window, cx);
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_edit_ignore_blur = true;
            s.query_edit = Some(QueryCellEdit {
                row,
                col,
                original: cell,
            });
            let input_ent = s.query_cell_edit_input.clone();
            s.query_result_table.update(cx, |t, cx| {
                t.delegate_mut()
                    .set_editing(Some((row, col)), Some(input_ent));
                t.refresh(cx);
            });
        }
        Self::focus_input(&input, window, cx);
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_edit_ignore_blur = false;
        }
        cx.notify();
    }

    pub(crate) fn cancel_query_cell_edit(&mut self, cx: &mut Context<Self>) {
        self.exit_query_cell_edit(cx);
        cx.notify();
    }

    pub(crate) fn commit_query_cell_edit(
        &mut self,
        cancelled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if s.query_edit_ignore_blur {
            return;
        }
        let Some(edit) = s.query_edit.clone() else {
            return;
        };
        if cancelled {
            self.exit_query_cell_edit(cx);
            cx.notify();
            return;
        }

        let new_val = read_input_val(&s.query_cell_edit_input, cx);
        let original_text = if edit.original.is_null {
            String::new()
        } else {
            edit.original.display.clone()
        };
        if new_val == original_text {
            self.exit_query_cell_edit(cx);
            cx.notify();
            return;
        }

        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_edit_ignore_blur = true;
        }
        self.try_prepare_query_update(
            PendingQueryUpdate {
                edit,
                new_val,
                set_null: false,
            },
            window,
            cx,
        );
    }

    pub(crate) fn try_prepare_query_update(
        &mut self,
        pending: PendingQueryUpdate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edit = pending.edit.clone();
        let new_val = pending.new_val.clone();
        let set_null = pending.set_null;
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let Some(result) = s.query_results.get(s.active_result_idx).cloned() else {
            self.exit_query_cell_edit(cx);
            self.show_query_edit_notice(
                t_str(Msg::CannotUpdateCell),
                t_str(Msg::QueryResultNoLongerAvailable).to_string(),
                cx,
            );
            return;
        };
        let source_sql = Self::current_query_source_sql(s);
        let dialect = s.conn.dialect();
        let parsed_ref = source_sql
            .as_deref()
            .and_then(|sql| ace_sql::updatable_select_table(sql).ok());
        let resolved_schema = Self::resolved_query_result_schema(
            s,
            parsed_ref.as_ref().and_then(|t| t.database.as_deref()),
        );
        if s.uses_schema_browser() && resolved_schema.is_none() {
            if let Some(tbl) = parsed_ref.as_ref().map(|t| t.table.as_str()) {
                self.exit_query_cell_edit(cx);
                self.show_query_edit_notice(
                    t_str(Msg::CannotUpdateCell),
                    tf(Msg::QuerySourceSchemaUnknown, &[("table", tbl)]),
                    cx,
                );
                return;
            }
        }
        let current_db = resolved_schema.unwrap_or_default();
        let table_guess = parsed_ref.map(|t| {
            (
                t.database
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| current_db.clone()),
                t.table,
            )
        });
        let origin_is_view = Self::current_query_origin(s).and_then(|o| o.resolved_is_view);
        let object_is_view = origin_is_view.unwrap_or_else(|| {
            table_guess
                .as_ref()
                .map(|(db, table)| Self::object_is_view(s, db, table))
                .unwrap_or(false)
        });
        let meta = table_guess
            .as_ref()
            .and_then(|(db, table)| Self::query_edit_table_meta(s, db, table).cloned());

        let request = QueryUpdateRequest {
            dialect: &dialect,
            current_database: &current_db,
            source_sql: source_sql.as_deref(),
            result: &result,
            row_index: edit.row,
            col_index: edit.col,
            new_value: &new_val,
            set_null,
            table_meta: meta.as_ref(),
            object_is_view,
        };

        match build_query_result_update(request) {
            Ok(plan) => {
                let new_cell = if set_null {
                    GridCell::from_value(&ace_core::Value::Null)
                } else if let Some(original) =
                    result.rows.get(edit.row).and_then(|r| r.get(edit.col))
                {
                    GridCell::from_value(&value_from_edited_text(original, &new_val, set_null))
                } else {
                    GridCell::text(new_val.clone())
                };
                self.prompt_query_update(edit, plan.sql, new_cell, cx);
            }
            Err(QueryUpdateError::NeedTableMeta { database, table }) => {
                let db = if database.is_empty() {
                    current_db.clone()
                } else {
                    database
                };
                if db.is_empty() && s.uses_schema_browser() {
                    self.exit_query_cell_edit(cx);
                    self.show_query_edit_notice(
                        t_str(Msg::CannotUpdateCell),
                        tf(Msg::QuerySourceSchemaUnknown, &[("table", &table)]),
                        cx,
                    );
                    return;
                }
                self.fetch_meta_then_prepare(tab_id, db, table, pending, window, cx);
            }
            Err(err) => {
                self.exit_query_cell_edit(cx);
                self.show_query_edit_notice(t_str(Msg::CannotUpdateCell), err.to_string(), cx);
            }
        }
    }

    pub(crate) fn fetch_meta_then_prepare(
        &mut self,
        tab_id: Uuid,
        database: String,
        table: String,
        pending: PendingQueryUpdate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let conn = s.conn.clone();
        let db = database.clone();
        let tbl = table.clone();
        self.set_session_status(tf(Msg::LoadingStructureForTable, &[("table", &table)]), cx);
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading.begin(
                LoadingScope::Query,
                tf(Msg::LoadingTable, &[("table", &table)]),
            );
            s.query_edit_ignore_blur = true;
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { conn.table_meta(&db, &tbl).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Query);
                    match res {
                        Ok(meta) => {
                            s.query_edit_meta = Some(meta);
                            s.query_edit_ignore_blur = false;
                            this.try_prepare_query_update(pending, window, cx);
                        }
                        Err(e) => {
                            this.exit_query_cell_edit(cx);
                            this.show_query_edit_notice(
                                t_str(Msg::CannotUpdateCell),
                                tf(
                                    Msg::FailedToLoadTableMetadata,
                                    &[("table", &table), ("error", &e.to_string())],
                                ),
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn prefetch_query_edit_meta(
        &mut self,
        tab_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.session_by_tab_mut(tab_id) else {
            return;
        };
        let Some(sql) = Self::current_query_source_sql(s) else {
            return;
        };
        let Ok(table_ref) = ace_sql::updatable_select_table(&sql) else {
            return;
        };
        let Some(database) = Self::resolved_query_result_schema(s, table_ref.database.as_deref())
        else {
            return;
        };
        if Self::query_edit_table_meta(s, &database, &table_ref.table).is_some() {
            return;
        }
        let conn = s.conn.clone();
        let table = table_ref.table;
        cx.spawn_in(window, async move |this, cx| {
            let db = database.clone();
            let tbl = table.clone();
            let res = tokio_rt()
                .spawn(async move { conn.table_meta(&db, &tbl).await })
                .await
                .ok()
                .and_then(Result::ok);
            this.update(cx, |this, cx| {
                if let (Some(s), Some(meta)) = (this.session_by_tab_mut(tab_id), res) {
                    if s.query_edit_meta.as_ref().is_none_or(|existing| {
                        existing.name == meta.name && existing.database == meta.database
                    }) {
                        s.query_edit_meta = Some(meta);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn execute_query_cell_update(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ModalState::ConfirmQueryUpdate {
            sql,
            row,
            col,
            new_cell,
            original,
        }) = self.modal.take()
        else {
            return;
        };
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            self.restore_query_cell(row, col, original, cx);
            return;
        };
        if !s.supports_gui_mutations() {
            self.restore_query_cell(row, col, original, cx);
            return;
        }
        let result_idx = s.active_result_idx;
        let conn = s.conn.clone();
        let sql_clone = sql.clone();
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading
                .begin(LoadingScope::Query, t_str(Msg::UpdatingCell));
            s.status = t_str(Msg::UpdatingCell).to_string();
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { exec_single_sql(&conn, &sql_clone).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, _window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Query);
                    match res {
                        Ok(out) if out.affected_rows == 0 => {
                            this.restore_query_cell(row, col, original, cx);
                            if let Some(s) = this.session_by_tab_mut(tab_id) {
                                s.status = t_str(Msg::UpdateDidNotMatchAnyRow).to_string();
                            }
                            if this.active_tab().id == tab_id {
                                this.modal = Some(ModalState::Notice {
                                    title: t_str(Msg::UpdateDidNotChangeAnyRow).to_string(),
                                    message: t_str(Msg::UpdateZeroRowsReverted).to_string(),
                                    tone: NoticeTone::Info,
                                });
                            }
                        }
                        Ok(_) => {
                            if let Some(s) = this.session_by_tab_mut(tab_id) {
                                if let Some(result) = s.query_results.get_mut(result_idx) {
                                    if let Some(value) =
                                        result.rows.get_mut(row).and_then(|r| r.get_mut(col))
                                    {
                                        let set_null = new_cell.is_null;
                                        let text = if set_null {
                                            String::new()
                                        } else {
                                            new_cell.display.clone()
                                        };
                                        *value = value_from_edited_text(value, &text, set_null);
                                    }
                                }
                                s.query_result_table.update(cx, |t, cx| {
                                    t.delegate_mut().set_cell(row, col, new_cell);
                                    t.refresh(cx);
                                });
                                s.status = t_str(Msg::CellUpdated).to_string();
                            }
                        }
                        Err(e) => {
                            this.restore_query_cell(row, col, original, cx);
                            this.show_error_notice_for_tab(
                                tab_id,
                                t_str(Msg::UpdateFailedTitle),
                                e.user_message(),
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn prompt_query_update(
        &mut self,
        edit: QueryCellEdit,
        sql: String,
        new_cell: GridCell,
        cx: &mut Context<Self>,
    ) {
        self.apply_query_cell_display(edit.row, edit.col, new_cell.clone(), cx);
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_edit = None;
            s.query_edit_ignore_blur = true;
        }
        self.modal = Some(ModalState::ConfirmQueryUpdate {
            sql,
            row: edit.row,
            col: edit.col,
            new_cell,
            original: edit.original,
        });
        cx.notify();
    }

    pub(crate) fn select_query_result_set(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        if let Some(res) = s.query_results.get(idx) {
            s.active_result_idx = idx;
            s.query_edit = None;
            s.query_edit_ignore_blur = true;
            let (cols, cells) = query_result_to_cells(res);
            s.query_result_table.update(cx, |t, cx| {
                t.clear_selection(cx);
                t.delegate_mut().clear_editing();
                t.delegate_mut().set_data(cols, cells, None, false);
                t.refresh(cx);
            });
        }
        self.prefetch_query_edit_meta(tab_id, window, cx);
        cx.notify();
    }

    pub(crate) fn format_query_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .active_tab()
            .session
            .as_ref()
            .map(|s| s.query_editor.clone())
        else {
            return;
        };
        let raw = editor.read(cx).value().to_string();
        let formatted = ace_sql::format_sql(&raw);
        editor.update(cx, |e, cx| e.set_value(formatted, window, cx));
    }

    /// Run EXPLAIN for the current statement without modifying the editor.
    ///
    /// Uses the same rule as "run current": if text is selected, that selection is
    /// explained; otherwise the statement at the caret is explained. Other
    /// statements in the editor are not executed.
    pub(crate) fn explain_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_tab().session.as_ref() else {
            return;
        };
        if !session.conn.capabilities().explain || session.loading.query() {
            return;
        }
        let editor = session.query_editor.read(cx);
        let sql = explain_statement(
            editor.value().as_ref(),
            &editor.selected_text().to_string(),
            editor.cursor(),
        );
        match sql {
            Some(sql) => self.run_editor_sql(sql, true, window, cx),
            None => {
                if let Some(session) = self.active_tab_mut().session.as_mut() {
                    session.query_message = t_str(Msg::ExplainSelectStatement).to_owned();
                    cx.notify();
                }
            }
        }
    }

    pub(crate) fn load_sql_into_editor(
        &mut self,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self
            .active_tab()
            .session
            .as_ref()
            .map(|s| s.query_editor.clone())
        {
            editor.update(cx, |e, cx| e.set_value(sql, window, cx));
        }
    }

    pub(crate) fn open_save_query_favorite_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let sql = s.query_editor.read(cx).value().to_string();
        if sql.trim().is_empty() {
            return;
        }
        self.modal = Some(ModalState::SaveQueryFavorite {
            name: new_input(window, cx, "", t(Msg::FavoriteQueryName), false),
            sql,
        });
        cx.notify();
    }

    pub(crate) fn commit_save_query_favorite(&mut self, cx: &mut Context<Self>) {
        let Some(ModalState::SaveQueryFavorite { name, sql }) = self.modal.take() else {
            return;
        };
        let n = read_input_val(&name, cx).trim().to_string();
        if n.is_empty() {
            return;
        }
        if let Ok(store) = HistoryStore::open() {
            let _ = store.add_favorite(&n, &sql);
            self.query_favorites = store.list_favorites().unwrap_or_default();
        }
        cx.notify();
    }

    pub(crate) fn delete_query_favorite(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if let Ok(store) = HistoryStore::open() {
            let _ = store.delete_favorite(id);
            self.query_favorites = store.list_favorites().unwrap_or_default();
        }
        cx.notify();
    }

    pub(crate) fn delete_query_history_entry(&mut self, id: i64, cx: &mut Context<Self>) {
        if let Ok(store) = HistoryStore::open() {
            let _ = store.delete_history(id);
            self.query_history = store.recent(50).unwrap_or_default();
        }
        cx.notify();
    }

    pub(crate) fn clear_query_history(&mut self, cx: &mut Context<Self>) {
        if let Ok(store) = HistoryStore::open() {
            let _ = store.clear_history();
            self.query_history.clear();
        }
        cx.notify();
    }

    pub(crate) fn clear_query_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self
            .active_tab()
            .session
            .as_ref()
            .map(|s| s.query_editor.clone())
        {
            editor.update(cx, |e, cx| e.set_value("", window, cx));
        }
    }

    pub(crate) fn on_query_result_row_click(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = window.modifiers();
        let toggle = modifiers.secondary(cx);
        let range = modifiers.shift;
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_result_table.update(cx, |t, cx| {
                t.delegate_mut().apply_row_click(row, toggle, range);
                t.refresh(cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn on_query_result_right_click(
        &mut self,
        row: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_result_table.update(cx, |t, cx| {
                t.delegate_mut().select_row_if_not_selected(row);
                t.refresh(cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn select_all_query_result_rows(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if s.main_tab != MainViewTab::CustomQuery {
            return;
        }
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.query_result_table.update(cx, |t, cx| {
                t.delegate_mut().select_all_rows();
                t.refresh(cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn request_delete_query_result_rows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal.is_some() {
            return;
        }
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.supports_gui_mutations() {
            return;
        }
        if s.main_tab != MainViewTab::CustomQuery {
            return;
        }
        let rows = s
            .query_result_table
            .read(cx)
            .delegate()
            .selected_row_indexes();
        if rows.is_empty() {
            return;
        }
        self.try_prepare_query_delete(
            PendingQueryDelete {
                row_indexes: rows,
                target: RowDeleteTarget::QueryResult,
            },
            window,
            cx,
        );
    }

    pub(crate) fn try_prepare_query_delete(
        &mut self,
        pending: PendingQueryDelete,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let Some(result) = s.query_results.get(s.active_result_idx).cloned() else {
            self.show_query_edit_notice(
                t_str(Msg::CannotDeleteRows),
                t_str(Msg::QueryResultNoLongerAvailable).to_string(),
                cx,
            );
            return;
        };
        let source_sql = Self::current_query_source_sql(s);
        let dialect = s.conn.dialect();
        let parsed_ref = source_sql
            .as_deref()
            .and_then(|sql| ace_sql::updatable_select_table(sql).ok());
        let resolved_schema = Self::resolved_query_result_schema(
            s,
            parsed_ref.as_ref().and_then(|t| t.database.as_deref()),
        );
        if s.uses_schema_browser() && resolved_schema.is_none() {
            if let Some(tbl) = parsed_ref.as_ref().map(|t| t.table.as_str()) {
                self.show_query_edit_notice(
                    t_str(Msg::CannotDeleteRows),
                    tf(Msg::QuerySourceSchemaUnknown, &[("table", tbl)]),
                    cx,
                );
                return;
            }
        }
        let current_db = resolved_schema.unwrap_or_default();
        let table_guess = parsed_ref.map(|t| {
            (
                t.database
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| current_db.clone()),
                t.table,
            )
        });
        let origin_is_view = Self::current_query_origin(s).and_then(|o| o.resolved_is_view);
        let object_is_view = origin_is_view.unwrap_or_else(|| {
            table_guess
                .as_ref()
                .map(|(db, table)| Self::object_is_view(s, db, table))
                .unwrap_or(false)
        });
        let meta = table_guess
            .as_ref()
            .and_then(|(db, table)| Self::query_edit_table_meta(s, db, table).cloned());

        let request = QueryDeleteRequest {
            dialect: &dialect,
            current_database: &current_db,
            source_sql: source_sql.as_deref(),
            result: &result,
            row_indexes: &pending.row_indexes,
            table_meta: meta.as_ref(),
            object_is_view,
        };

        match build_query_result_delete(request) {
            Ok(plan) => {
                self.modal = Some(ModalState::ConfirmQueryDelete {
                    sql: plan.sql,
                    row_indexes: plan.row_indexes,
                    target: pending.target,
                });
                cx.notify();
            }
            Err(QueryUpdateError::NeedTableMeta { database, table }) => {
                let db = if database.is_empty() {
                    current_db.clone()
                } else {
                    database
                };
                if db.is_empty() && s.uses_schema_browser() {
                    self.show_query_edit_notice(
                        t_str(Msg::CannotDeleteRows),
                        tf(Msg::QuerySourceSchemaUnknown, &[("table", &table)]),
                        cx,
                    );
                    return;
                }
                self.fetch_meta_then_prepare_delete(tab_id, db, table, pending, window, cx);
            }
            Err(err) => {
                self.show_query_edit_notice(t_str(Msg::CannotDeleteRows), err.to_string(), cx);
            }
        }
    }

    pub(crate) fn fetch_meta_then_prepare_delete(
        &mut self,
        tab_id: Uuid,
        database: String,
        table: String,
        pending: PendingQueryDelete,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let conn = s.conn.clone();
        let db = database.clone();
        let tbl = table.clone();
        let loading_scope = match pending.target {
            RowDeleteTarget::QueryResult => LoadingScope::Query,
            RowDeleteTarget::Content => LoadingScope::Content,
        };
        self.set_session_status(tf(Msg::LoadingStructureForTable, &[("table", &table)]), cx);
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading
                .begin(loading_scope, tf(Msg::LoadingTable, &[("table", &table)]));
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { conn.table_meta(&db, &tbl).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(loading_scope);
                    match res {
                        Ok(meta) => {
                            s.query_edit_meta = Some(meta.clone());
                            if pending.target == RowDeleteTarget::Content {
                                s.table_meta = Some(meta);
                            }
                            match pending.target {
                                RowDeleteTarget::QueryResult => {
                                    this.try_prepare_query_delete(pending, window, cx);
                                }
                                RowDeleteTarget::Content => {
                                    this.try_prepare_content_delete(pending, window, cx);
                                }
                            }
                        }
                        Err(e) => {
                            this.show_query_edit_notice(
                                t_str(Msg::CannotDeleteRows),
                                tf(
                                    Msg::FailedToLoadTableMetadata,
                                    &[("table", &table), ("error", &e.to_string())],
                                ),
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn execute_query_result_delete(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match &self.modal {
            Some(ModalState::ConfirmQueryDelete { target, .. }) => *target,
            _ => return,
        };
        if target == RowDeleteTarget::Content {
            let Some(ModalState::ConfirmQueryDelete {
                sql, row_indexes, ..
            }) = self.modal.take()
            else {
                return;
            };
            self.execute_content_row_delete(sql, row_indexes, window, cx);
            return;
        }
        let Some(ModalState::ConfirmQueryDelete {
            sql, row_indexes, ..
        }) = self.modal.take()
        else {
            return;
        };
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.supports_gui_mutations() {
            return;
        }
        let result_idx = s.active_result_idx;
        let source_sql = Self::current_query_source_sql(s);
        let conn = s.conn.clone();
        let refresh_conn = s.conn.clone();
        let sql_clone = sql.clone();
        let row_count = row_indexes.len();
        let cancel = CancelToken::new();
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading
                .begin(LoadingScope::Query, t_str(Msg::DeletingRows));
            s.status = t_str(Msg::DeletingRows).to_string();
            s.active_cancel = Some(cancel.child());
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let delete_res = tokio_rt()
                .spawn(async move { run_sql_multi(&conn, &sql_clone, cancel.child()).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            let refresh_res = match (&delete_res, source_sql.clone()) {
                (Ok(_), Some(source)) => Some(
                    tokio_rt()
                        .spawn(async move {
                            run_sql_multi(&refresh_conn, &source, CancelToken::new()).await
                        })
                        .await
                        .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string()))),
                ),
                _ => None,
            };

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Query);
                    s.active_cancel = None;
                    match delete_res {
                        Ok(_) => {
                            s.status = tf(Msg::RowsDeleted, &[("count", &row_count.to_string())]);
                            match refresh_res {
                                Some(Ok(out)) => {
                                    if let Some(first) =
                                        out.results.into_iter().find(|r| !r.columns.is_empty())
                                    {
                                        if let Some(slot) = s.query_results.get_mut(result_idx) {
                                            *slot = first.clone();
                                        }
                                        if let Some(slot) = s.query_source_sqls.get_mut(result_idx)
                                        {
                                            if let Some(src) = source_sql {
                                                *slot = src;
                                            }
                                        }
                                        let (cols, cells) = query_result_to_cells(&first);
                                        s.query_edit = None;
                                        s.query_edit_ignore_blur = true;
                                        s.query_result_table.update(cx, |t, cx| {
                                            t.clear_selection(cx);
                                            t.delegate_mut().clear_editing();
                                            t.delegate_mut().set_data(cols, cells, None, false);
                                            t.refresh(cx);
                                        });
                                    } else if let Some(existing) =
                                        s.query_results.get_mut(result_idx)
                                    {
                                        existing.rows.clear();
                                        s.query_edit = None;
                                        s.query_edit_ignore_blur = true;
                                        s.query_result_table.update(cx, |t, cx| {
                                            t.clear_selection(cx);
                                            t.delegate_mut().clear();
                                            t.refresh(cx);
                                        });
                                    }
                                    this.prefetch_query_edit_meta(tab_id, window, cx);
                                }
                                Some(Err(e)) => {
                                    this.show_error_notice_for_tab(
                                        tab_id,
                                        t_str(Msg::CannotDeleteRows),
                                        tf(
                                            Msg::DeleteRefreshFailed,
                                            &[("error", e.user_message())],
                                        ),
                                        cx,
                                    );
                                }
                                None => {
                                    if let Some(existing) = s.query_results.get_mut(result_idx) {
                                        let mut removed = row_indexes.clone();
                                        removed.sort_unstable();
                                        removed.dedup();
                                        for ix in removed.into_iter().rev() {
                                            if ix < existing.rows.len() {
                                                existing.rows.remove(ix);
                                            }
                                        }
                                        let (cols, cells) = query_result_to_cells(existing);
                                        s.query_edit = None;
                                        s.query_edit_ignore_blur = true;
                                        s.query_result_table.update(cx, |t, cx| {
                                            t.clear_selection(cx);
                                            t.delegate_mut().clear_editing();
                                            t.delegate_mut().set_data(cols, cells, None, false);
                                            t.refresh(cx);
                                        });
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            this.show_error_notice_for_tab(
                                tab_id,
                                t_str(Msg::CannotDeleteRows),
                                e.user_message(),
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ─── Export / Import / Server Tools ─────────────────────────────────────
}

fn explain_statement(source: &str, selected: &str, cursor: usize) -> Option<String> {
    let sql = if selected.trim().is_empty() {
        ace_sql::statement_at_cursor(source, cursor)?
    } else {
        selected.to_owned()
    };
    let statements = ace_sql::split_statements(&sql);
    let [statement] = statements.as_slice() else {
        return None;
    };
    if statement.sql.contains("/*!") || statement.sql.to_ascii_uppercase().contains("/*M!") {
        return None;
    }
    matches!(
        statement.kind,
        StatementKind::Select
            | StatementKind::Insert
            | StatementKind::Update
            | StatementKind::Delete
            | StatementKind::Replace
    )
    .then(|| format!("EXPLAIN {}", statement.sql))
}

fn resolve_query_schema_for_edit(
    uses_schema_browser: bool,
    query_schema: &str,
    origin: Option<&QueryResultOrigin>,
    explicit_from_sql: Option<&str>,
) -> Option<String> {
    if let Some(db) = explicit_from_sql.filter(|s| !s.is_empty()) {
        return Some(db.to_string());
    }
    if let Some(schema) = origin
        .and_then(|o| o.resolved_schema.as_deref())
        .filter(|s| !s.is_empty())
    {
        return Some(schema.to_string());
    }
    if !uses_schema_browser && !query_schema.is_empty() {
        return Some(query_schema.to_string());
    }
    None
}

fn table_meta_matches(meta: &TableMeta, schema: &str, table: &str) -> bool {
    meta.name == table && meta.database == schema
}

#[cfg(test)]
mod explain_tests {
    use super::explain_statement;

    #[test]
    fn explains_only_the_selected_or_current_statement() {
        let sql = "SELECT ';'; SELECT 2; DELETE FROM accounts;";
        assert_eq!(
            explain_statement(sql, "", 14).as_deref(),
            Some("EXPLAIN SELECT 2")
        );
        assert_eq!(
            explain_statement(sql, "SELECT ';';", 14).as_deref(),
            Some("EXPLAIN SELECT ';'")
        );
        assert!(explain_statement(sql, sql, 14).is_none());
        assert!(explain_statement("ANALYZE accounts", "", 0).is_none());
        assert!(explain_statement("EXPLAIN ANALYZE SELECT 1", "", 0).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve_query_schema_for_edit, table_meta_matches};
    use crate::gui::state::QueryResultOrigin;
    use ace_driver::meta::TableMeta;

    fn meta(schema: &str, table: &str) -> TableMeta {
        TableMeta {
            name: table.into(),
            database: schema.into(),
            engine: None,
            charset: None,
            collation: None,
            comment: None,
            auto_increment: None,
            create_options: None,
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            create_sql: None,
        }
    }

    #[test]
    fn postgres_unqualified_query_uses_execution_origin_and_refuses_unknown() {
        let resolved_origin = QueryResultOrigin {
            source_sql: "SELECT * FROM users".into(),
            resolved_schema: Some("public".into()),
            resolved_is_view: Some(false),
        };
        assert_eq!(
            resolve_query_schema_for_edit(true, "business", Some(&resolved_origin), None),
            Some("public".into())
        );

        let unknown_origin = QueryResultOrigin {
            source_sql: "SELECT * FROM users".into(),
            resolved_schema: None,
            resolved_is_view: None,
        };
        // Even if query_schema or sidebar schema is set, unknown origin must refuse edit.
        assert_eq!(
            resolve_query_schema_for_edit(true, "public", Some(&unknown_origin), None),
            None
        );

        // Explicit schema in SQL always wins.
        assert_eq!(
            resolve_query_schema_for_edit(
                true,
                "public",
                Some(&unknown_origin),
                Some("business")
            ),
            Some("business".into())
        );
    }

    #[test]
    fn table_meta_matching_requires_both_schema_and_table_name() {
        let public_users = meta("public", "users");
        assert!(table_meta_matches(&public_users, "public", "users"));
        assert!(!table_meta_matches(&public_users, "business", "users"));
        assert!(!table_meta_matches(&public_users, "", "users"));
    }
}
