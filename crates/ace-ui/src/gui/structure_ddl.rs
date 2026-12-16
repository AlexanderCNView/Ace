//! Method group extracted from `root.rs` so `AceApp` stays the GPUI entity.

use crate::gui::ddl_form::{
    charset_options, collation_options, column_from_form, engine_options, table_from_form,
    type_options, SelectOption,
};
use crate::gui::ddl_messages::ddl_error_message;
use crate::gui::root::{
    new_input, new_select, new_textarea, read_input_val, read_select, replace_select_items,
    set_input_placeholder, set_input_val, AceApp,
};
use crate::gui::runtime::{
    exec_single_sql, fetch_structure, load_ddl_catalog, open_raw_connection, tokio_rt,
    LoggedConnection,
};
use crate::gui::state::{
    object_allows, ConfirmAction, LoadingScope, ModalState, NoticeTone, ObjectAction,
};
use crate::i18n::{t, t_str, tf, Msg};
use ace_core::{AceResult, EngineKind};
use ace_driver::meta::ObjectKind;
use ace_driver::Connection;
use ace_sql::schema::{default_length_for, length_placeholder_for, type_length_spec};
use ace_sql::{ColumnSpec, DdlError};
use gpui_kit::component::input::InputState;
use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
use gpui_kit::*;
use std::sync::Arc;

impl AceApp {
    pub(crate) fn open_add_database_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let engine_kind = s.info.engine;
        let catalog = s.ddl_catalog.clone();
        self._modal_subscriptions.clear();

        let charset = new_select(
            window,
            cx,
            charset_options(&catalog, catalog.default_charset.as_deref(), None),
            None,
            true,
        );
        let collation = new_select(
            window,
            cx,
            collation_options(
                &catalog,
                None,
                catalog.default_charset.as_deref(),
                catalog.default_collation.as_deref(),
                None,
                true,
            ),
            None,
            true,
        );
        let charset_sub = cx.subscribe_in(
            &charset,
            window,
            |this, _, ev: &SelectEvent<SearchableVec<SelectOption>>, window, cx| {
                let SelectEvent::Confirm(_) = ev;
                this.refresh_add_database_collations(window, cx);
            },
        );
        self.bind_modal_sub(charset_sub);

        self.modal = Some(ModalState::AddDatabase {
            engine_kind,
            name: new_input(window, cx, "", "new_database", false),
            charset,
            collation,
        });
        self.request_ddl_catalog_refresh(window, cx);
        cx.notify();
    }

    pub(crate) fn refresh_add_database_collations(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let catalog = s.ddl_catalog.clone();
        let Some(ModalState::AddDatabase {
            charset, collation, ..
        }) = self.modal.as_ref()
        else {
            return;
        };
        let selected = read_select(charset, cx);
        let inherited = selected.is_empty();
        let items = collation_options(
            &catalog,
            if inherited {
                None
            } else {
                Some(selected.as_str())
            },
            catalog.default_charset.as_deref(),
            catalog.default_collation.as_deref(),
            None,
            inherited,
        );
        let collation = collation.clone();
        replace_select_items(&collation, items, None, window, cx);
        cx.notify();
    }

    pub(crate) fn request_drop_current_database(&mut self, cx: &mut Context<Self>) {
        let Some(db) = self
            .active_tab()
            .session
            .as_ref()
            .map(|s| s.current_db.clone())
            .filter(|d| !d.is_empty())
        else {
            return;
        };
        let sql = self
            .active_tab()
            .session
            .as_ref()
            .and_then(|s| ace_sql::drop_database_sql(s.info.engine, &db).ok());
        self.modal = Some(ModalState::Confirm {
            title: tf(Msg::DropDatabaseTitle, &[("db", &db)]),
            message: tf(Msg::DropDatabaseMessage, &[("db", &db)]),
            confirm_label: t_str(Msg::DropDatabase).to_string(),
            sql,
            action: ConfirmAction::DropDatabase(db),
        });
        cx.notify();
    }

    pub(crate) fn commit_add_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::AddDatabase {
            engine_kind,
            name,
            charset,
            collation,
        }) = self.modal.take()
        else {
            return;
        };
        self._modal_subscriptions.clear();
        let db_name = read_input_val(&name, cx).trim().to_string();
        if db_name.is_empty() {
            return;
        }
        let cs = read_select(&charset, cx);
        let col = read_select(&collation, cx);
        let sql = match ace_sql::create_database_sql(engine_kind, &db_name, Some(&cs), Some(&col)) {
            Ok(sql) => sql,
            Err(err) => {
                self.show_notice(
                    t_str(Msg::CreateDatabase),
                    ddl_error_message(&err),
                    NoticeTone::Info,
                    cx,
                );
                return;
            }
        };
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        let conn = s.conn.clone();
        s.loading
            .begin(LoadingScope::Objects, t_str(Msg::CreatingDatabase));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { exec_single_sql(&conn, &sql).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Objects);
                    match res {
                        Ok(_) => {
                            s.status = tf(Msg::CreatedDatabase, &[("db", &db_name)]);
                            this.refresh_databases_and_tables(window, cx);
                        }
                        Err(e) => {
                            this.show_error_notice_for_tab(
                                tab_id,
                                t_str(Msg::CreateDatabase),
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

    pub(crate) fn open_add_table_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let engine_kind = s.info.engine;
        let catalog = s.ddl_catalog.clone();
        self._modal_subscriptions.clear();

        let engine = new_select(window, cx, engine_options(&catalog), None, false);
        let charset = new_select(
            window,
            cx,
            charset_options(&catalog, catalog.default_charset.as_deref(), None),
            None,
            true,
        );
        let collation = new_select(
            window,
            cx,
            collation_options(
                &catalog,
                None,
                catalog.default_charset.as_deref(),
                catalog.default_collation.as_deref(),
                None,
                true,
            ),
            None,
            true,
        );

        let charset_sub = cx.subscribe_in(
            &charset,
            window,
            |this, _, ev: &SelectEvent<SearchableVec<SelectOption>>, window, cx| {
                let SelectEvent::Confirm(_) = ev;
                this.refresh_add_table_collations(window, cx);
            },
        );
        self.bind_modal_sub(charset_sub);

        self.modal = Some(ModalState::AddTable {
            engine_kind,
            name: new_input(window, cx, "", "new_table", false),
            engine,
            charset,
            collation,
            comment: new_input(window, cx, "", t(Msg::OptionalComment), false),
        });
        self.request_ddl_catalog_refresh(window, cx);
        cx.notify();
    }

    pub(crate) fn refresh_add_table_collations(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let catalog = s.ddl_catalog.clone();
        let Some(ModalState::AddTable {
            charset, collation, ..
        }) = self.modal.as_ref()
        else {
            return;
        };
        let selected = read_select(charset, cx);
        let inherited = selected.is_empty();
        let items = collation_options(
            &catalog,
            if inherited {
                None
            } else {
                Some(selected.as_str())
            },
            catalog.default_charset.as_deref(),
            catalog.default_collation.as_deref(),
            None,
            inherited,
        );
        let collation = collation.clone();
        replace_select_items(&collation, items, None, window, cx);
        cx.notify();
    }

    pub(crate) fn commit_add_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::AddTable {
            engine_kind,
            name,
            engine,
            charset,
            collation,
            comment,
        }) = self.modal.take()
        else {
            return;
        };
        self._modal_subscriptions.clear();
        let tbl = read_input_val(&name, cx).trim().to_string();
        if tbl.is_empty() {
            return;
        }
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let spec = table_from_form(
            engine_kind,
            s.object_schema().to_string(),
            tbl.clone(),
            read_select(&engine, cx),
            read_select(&charset, cx),
            read_select(&collation, cx),
            read_input_val(&comment, cx),
        );
        let sqls = match ace_sql::create_table_sqls(&spec) {
            Ok(sqls) => sqls,
            Err(e) => {
                self.show_error_notice(t_str(Msg::CreateTable), ddl_error_message(&e), cx);
                return;
            }
        };
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        let conn = s.conn.clone();
        s.loading
            .begin(LoadingScope::Objects, t_str(Msg::CreatingTable));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    for sql in &sqls {
                        exec_single_sql(&conn, sql).await?;
                    }
                    AceResult::Ok(())
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, window, cx| {
                let mut created_schema: Option<String> = None;
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Objects);
                    match res {
                        Ok(_) => {
                            s.status = tf(Msg::CreatedTable, &[("table", &tbl)]);
                            created_schema = Some(s.object_schema().to_string());
                        }
                        Err(e) => {
                            this.show_error_notice_for_tab(
                                tab_id,
                                t_str(Msg::CreateTable),
                                e.user_message(),
                                cx,
                            );
                        }
                    }
                }
                if let Some(schema) = created_schema {
                    this.refresh_schema_objects(schema.clone(), window, cx);
                    this.select_sidebar_object(schema, tbl, ObjectKind::Table, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn open_rename_table_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((schema, tbl, kind)) = self.active_tab().session.as_ref().and_then(|s| {
            let tbl = s.selected_table.clone()?;
            let schema = s.object_schema().to_string();
            let kind = s.resolved_object_kind(&schema, &tbl);
            Some((schema, tbl, kind))
        }) else {
            return;
        };
        self.open_rename_table_modal_for(schema, tbl, kind, window, cx);
    }

    pub(crate) fn open_rename_table_modal_for(
        &mut self,
        schema: String,
        tbl: String,
        kind: Option<ObjectKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (engine, resolved_kind) = {
            let Some(s) = self.active_tab().session.as_ref() else {
                return;
            };
            (s.info.engine, kind.or_else(|| s.resolved_object_kind(&schema, &tbl)))
        };
        let Some(kind) =
            resolved_kind.filter(|k| object_allows(engine, Some(*k), ObjectAction::Rename))
        else {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        };
        self.modal = Some(ModalState::RenameTable {
            schema,
            old_name: tbl.clone(),
            kind,
            new_name: new_input(window, cx, tbl, t(Msg::NewTableName), false),
        });
        cx.notify();
    }

    pub(crate) fn commit_rename_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::RenameTable {
            schema,
            old_name,
            kind,
            new_name,
        }) = self.modal.take()
        else {
            return;
        };
        let new_tbl = read_input_val(&new_name, cx).trim().to_string();
        if new_tbl.is_empty() || new_tbl == old_name {
            return;
        }
        let tab_id = self.active_tab().id;
        let engine = match self.active_tab().session.as_ref() {
            Some(s) => s.info.engine,
            None => return,
        };
        if !object_allows(engine, Some(kind), ObjectAction::Rename) {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        }
        let sql = match kind {
            ObjectKind::Table => ace_sql::rename_table_sql(engine, &schema, &old_name, &new_tbl),
            ObjectKind::View => match ace_sql::rename_view_sql(engine, &schema, &old_name, &new_tbl)
            {
                Some(sql) => sql,
                None => {
                    self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
                    return;
                }
            },
            ObjectKind::MaterializedView => {
                match ace_sql::rename_materialized_view_sql(engine, &schema, &old_name, &new_tbl) {
                    Some(sql) => sql,
                    None => {
                        self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
                        return;
                    }
                }
            }
            _ => {
                self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
                return;
            }
        };
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        let conn = s.conn.clone();
        s.loading
            .begin(LoadingScope::Objects, t_str(Msg::RenamingTable));
        cx.notify();

        let schema_for_cb = schema.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { exec_single_sql(&conn, &sql).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, window, cx| {
                let mut renamed = false;
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Objects);
                    match res {
                        Ok(_) => {
                            s.status = tf(Msg::RenamedTo, &[("name", &new_tbl)]);
                            renamed = true;
                        }
                        Err(e) => {
                            this.show_error_notice_for_tab(
                                tab_id,
                                t_str(Msg::Rename),
                                e.user_message(),
                                cx,
                            );
                        }
                    }
                }
                if renamed {
                    this.retarget_pinned_table(&schema_for_cb, &old_name, &new_tbl);
                    this.refresh_schema_objects(schema_for_cb.clone(), window, cx);
                    this.select_sidebar_object(schema_for_cb, new_tbl, kind, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn request_drop_selected_table(&mut self, cx: &mut Context<Self>) {
        let Some((schema, tbl, kind)) = self.active_tab().session.as_ref().and_then(|s| {
            let tbl = s.selected_table.clone()?;
            let schema = s.object_schema().to_string();
            let kind = s.resolved_object_kind(&schema, &tbl);
            Some((schema, tbl, kind))
        }) else {
            return;
        };
        self.request_drop_table(schema, tbl, kind, cx);
    }

    pub(crate) fn request_drop_table(
        &mut self,
        schema: String,
        tbl: String,
        kind: Option<ObjectKind>,
        cx: &mut Context<Self>,
    ) {
        let (engine, resolved_kind) = {
            let Some(s) = self.active_tab().session.as_ref() else {
                return;
            };
            let k = kind.or_else(|| s.resolved_object_kind(&schema, &tbl));
            (s.info.engine, k)
        };
        let Some(kind) =
            resolved_kind.filter(|k| object_allows(engine, Some(*k), ObjectAction::Drop))
        else {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        };
        let sql = match kind {
            ObjectKind::Table => ace_sql::drop_table_sql(engine, &schema, &tbl),
            ObjectKind::View => format!("DROP VIEW {}", ace_sql::qualify(engine, &schema, &tbl)),
            ObjectKind::MaterializedView => format!(
                "DROP MATERIALIZED VIEW {}",
                ace_sql::qualify(engine, &schema, &tbl)
            ),
            _ => {
                self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
                return;
            }
        };
        let is_view = matches!(kind, ObjectKind::View | ObjectKind::MaterializedView);
        let (title, message, label) = if is_view {
            (
                tf(Msg::DropViewTitle, &[("table", &tbl)]),
                tf(Msg::DropViewMessage, &[("table", &tbl)]),
                t_str(Msg::DropView).to_string(),
            )
        } else {
            (
                tf(Msg::DropTableTitle, &[("table", &tbl)]),
                tf(Msg::DropTableMessage, &[("table", &tbl)]),
                t_str(Msg::DropTable).to_string(),
            )
        };
        self.modal = Some(ModalState::Confirm {
            title,
            message,
            confirm_label: label,
            sql: Some(sql),
            action: ConfirmAction::DropTable {
                schema,
                table: tbl,
                kind,
            },
        });
        cx.notify();
    }

    pub(crate) fn request_truncate_selected_table(&mut self, cx: &mut Context<Self>) {
        let Some((schema, tbl, kind)) = self.active_tab().session.as_ref().and_then(|s| {
            let tbl = s.selected_table.clone()?;
            let schema = s.object_schema().to_string();
            let kind = s.resolved_object_kind(&schema, &tbl);
            Some((schema, tbl, kind))
        }) else {
            return;
        };
        self.request_truncate_table(schema, tbl, kind, cx);
    }

    pub(crate) fn request_truncate_table(
        &mut self,
        schema: String,
        tbl: String,
        kind: Option<ObjectKind>,
        cx: &mut Context<Self>,
    ) {
        let (engine, resolved_kind) = {
            let Some(s) = self.active_tab().session.as_ref() else {
                return;
            };
            let k = kind.or_else(|| s.resolved_object_kind(&schema, &tbl));
            (s.info.engine, k)
        };
        let Some(kind) =
            resolved_kind.filter(|k| object_allows(engine, Some(*k), ObjectAction::Truncate))
        else {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        };
        let sql = ace_sql::truncate_table_sql(engine, &schema, &tbl);
        self.modal = Some(ModalState::Confirm {
            title: tf(Msg::TruncateTableTitle, &[("table", &tbl)]),
            message: tf(Msg::TruncateTableMessage, &[("table", &tbl)]),
            confirm_label: t_str(Msg::Truncate).to_string(),
            sql: Some(sql),
            action: ConfirmAction::TruncateTable {
                schema,
                table: tbl,
                kind,
            },
        });
        cx.notify();
    }

    pub(crate) fn open_duplicate_table_modal_for(
        &mut self,
        schema: String,
        tbl: String,
        kind: Option<ObjectKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (engine, resolved_kind) = {
            let Some(s) = self.active_tab().session.as_ref() else {
                return;
            };
            (s.info.engine, kind.or_else(|| s.resolved_object_kind(&schema, &tbl)))
        };
        let Some(kind) =
            resolved_kind.filter(|k| object_allows(engine, Some(*k), ObjectAction::Duplicate))
        else {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        };
        let default_name = crate::gui::table_list_menu::default_duplicate_table_name(&tbl);
        self.modal = Some(ModalState::DuplicateTable {
            schema,
            old_name: tbl,
            kind,
            new_name: new_input(window, cx, default_name, t(Msg::NewTableName), false),
            copy_content: false,
        });
        cx.notify();
    }

    pub(crate) fn commit_duplicate_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::DuplicateTable {
            schema,
            old_name,
            kind,
            new_name,
            copy_content,
        }) = self.modal.take()
        else {
            return;
        };
        let engine = match self.active_tab().session.as_ref() {
            Some(s) => s.info.engine,
            None => return,
        };
        if !object_allows(engine, Some(kind), ObjectAction::Duplicate) {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        }
        let new_tbl = read_input_val(&new_name, cx).trim().to_string();
        if new_tbl.is_empty() || new_tbl == old_name {
            return;
        }
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        let engine = s.info.engine;
        let conn = s.conn.clone();
        let session_id = conn.id();
        let oracle_connection = (engine == EngineKind::Oracle)
            .then(|| (s.info.clone(), s.console.clone(), s.current_db.clone()));
        let create_sql = s
            .table_meta
            .as_ref()
            .filter(|m| m.name == old_name && m.database == schema)
            .and_then(|m| m.create_sql.clone());
        let sqls = if oracle_connection.is_some() {
            Vec::new()
        } else {
            match ace_sql::duplicate_table_sqls(
                engine,
                &schema,
                &old_name,
                &new_tbl,
                copy_content,
                create_sql.as_deref(),
            ) {
                Ok(sqls) => sqls,
                Err(e) => {
                    self.show_error_notice(t_str(Msg::DuplicateTable), ddl_error_message(&e), cx);
                    return;
                }
            }
        };
        s.loading
            .begin(LoadingScope::Objects, t_str(Msg::DuplicatingTable));
        cx.notify();

        let schema_for_cb = schema.clone();
        cx.spawn_in(window, async move |this, cx| {
            let source = old_name.clone();
            let destination = new_tbl.clone();
            let namespace = schema.clone();
            let res = tokio_rt()
                .spawn(async move {
                    if let Some((info, console, database)) = oracle_connection {
                        let (connection, tunnel) = open_raw_connection(&info).await?;
                        let connection: Arc<dyn Connection> =
                            Arc::new(LoggedConnection::new(connection, console, database, tunnel));
                        let endpoint = ace_sync::Endpoint {
                            connection,
                            namespace,
                        };
                        let result = ace_sync::duplicate_oracle_table(
                            &endpoint,
                            &source,
                            &destination,
                            copy_content,
                        )
                        .await;
                        let _ = endpoint.connection.close().await;
                        return result;
                    }
                    for sql in sqls {
                        exec_single_sql(&conn, &sql).await?;
                    }
                    AceResult::Ok(())
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, window, cx| {
                let mut duplicated = false;
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    if s.conn.id() != session_id {
                        return;
                    }
                    s.loading.end(LoadingScope::Objects);
                    match res {
                        Ok(_) => {
                            s.status = tf(
                                Msg::TableDuplicated,
                                &[("from", &old_name), ("to", &new_tbl)],
                            );
                            duplicated = true;
                        }
                        Err(e) => {
                            this.show_error_notice_for_tab(
                                tab_id,
                                t_str(Msg::DuplicateTable),
                                e.user_message(),
                                cx,
                            );
                        }
                    }
                }
                if duplicated {
                    this.refresh_schema_objects(schema_for_cb.clone(), window, cx);
                    this.select_sidebar_object(schema_for_cb, new_tbl, kind, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn show_or_copy_create_table_syntax(
        &mut self,
        table: String,
        copy_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let cached = s
            .table_meta
            .as_ref()
            .filter(|m| m.name == table)
            .and_then(|m| m.create_sql.clone())
            .filter(|sql| !sql.is_empty() && sql != "—");
        if let Some(sql) = cached {
            self.finish_create_table_syntax(table, sql, copy_only, cx);
            return;
        }
        let conn = s.conn.clone();
        let db = s.object_schema().to_string();
        let tbl = table.clone();
        let tab_id = self.active_tab().id;
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading
                .begin(LoadingScope::Structure, t_str(Msg::FetchingCreateSyntax));
        }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { fetch_structure(&conn, &db, &tbl).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, _window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Structure);
                }
                match res {
                    Ok((meta, _)) => {
                        if let Some(sql) =
                            meta.create_sql.filter(|sql| !sql.is_empty() && sql != "—")
                        {
                            this.finish_create_table_syntax(table, sql, copy_only, cx);
                        } else if let Some(s) = this.session_by_tab_mut(tab_id) {
                            s.status = tf(Msg::CreateTableSyntaxUnavailable, &[("table", &table)]);
                        }
                    }
                    Err(e) => {
                        if let Some(s) = this.session_by_tab_mut(tab_id) {
                            s.status = tf(
                                Msg::CreateTableSyntaxUnavailable,
                                &[("table", &format!("{table}: {e}"))],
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

    fn finish_create_table_syntax(
        &mut self,
        table: String,
        sql: String,
        copy_only: bool,
        cx: &mut Context<Self>,
    ) {
        if copy_only {
            cx.write_to_clipboard(ClipboardItem::new_string(sql));
            self.set_session_status(t_str(Msg::CopiedCreateSyntax), cx);
        } else {
            self.modal = Some(ModalState::CreateTableSyntax { table, sql });
            cx.notify();
        }
    }

    pub(crate) fn inherited_table_charset_collation(&self) -> (Option<String>, Option<String>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return (None, None);
        };
        let meta = s.table_meta.as_ref();
        (
            meta.and_then(|m| m.charset.clone())
                .or_else(|| s.ddl_catalog.default_charset.clone()),
            meta.and_then(|m| m.collation.clone())
                .or_else(|| s.ddl_catalog.default_collation.clone()),
        )
    }

    pub(crate) fn bind_column_form_selects(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        engine_kind: EngineKind,
        data_type: &Entity<SelectState<SearchableVec<SelectOption>>>,
        charset: &Entity<SelectState<SearchableVec<SelectOption>>>,
        length: &Entity<InputState>,
    ) {
        let length = length.clone();
        let initial_type = read_select(data_type, cx);
        let mut prev_spec = type_length_spec(engine_kind, &initial_type);
        let type_sub = cx.subscribe_in(
            data_type,
            window,
            move |this, _, ev: &SelectEvent<SearchableVec<SelectOption>>, window, cx| {
                if let SelectEvent::Confirm(Some(typ)) = ev {
                    let typ = typ.to_string();
                    let next_spec = type_length_spec(engine_kind, &typ);
                    // Reset length when switching between incompatible length
                    // kinds (e.g. VARCHAR's 255 -> TIMESTAMP fractional seconds),
                    // while preserving user input across compatible types.
                    if next_spec != prev_spec {
                        let next_val = default_length_for(&typ).unwrap_or("");
                        set_input_val(&length, next_val, window, cx);
                    } else if read_input_val(&length, cx).trim().is_empty() {
                        if let Some(def) = default_length_for(&typ) {
                            set_input_val(&length, def, window, cx);
                        }
                    }
                    prev_spec = next_spec;
                    set_input_placeholder(
                        &length,
                        length_placeholder_for(engine_kind, &typ),
                        window,
                        cx,
                    );
                    this.refresh_edit_column_collations(window, cx);
                    cx.notify();
                }
            },
        );
        self.bind_modal_sub(type_sub);
        let charset_sub = cx.subscribe_in(
            charset,
            window,
            |this, _, ev: &SelectEvent<SearchableVec<SelectOption>>, window, cx| {
                let SelectEvent::Confirm(_) = ev;
                this.refresh_edit_column_collations(window, cx);
            },
        );
        self.bind_modal_sub(charset_sub);
    }

    pub(crate) fn refresh_edit_column_collations(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let catalog = s.ddl_catalog.clone();
        let (inherited_cs, inherited_col) = self.inherited_table_charset_collation();
        let Some(ModalState::EditColumn {
            charset, collation, ..
        }) = self.modal.as_ref()
        else {
            return;
        };
        let selected = read_select(charset, cx);
        let inherited = selected.is_empty();
        let items = collation_options(
            &catalog,
            if inherited {
                None
            } else {
                Some(selected.as_str())
            },
            inherited_cs.as_deref(),
            inherited_col.as_deref(),
            None,
            inherited,
        );
        let collation = collation.clone();
        replace_select_items(&collation, items, None, window, cx);
        cx.notify();
    }

    pub(crate) fn open_column_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        table: String,
        existing: Option<ColumnSpec>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let engine_kind = s.info.engine;
        let catalog = s.ddl_catalog.clone();
        let (inherited_cs, inherited_col) = self.inherited_table_charset_collation();
        self._modal_subscriptions.clear();

        let editing_old_name = existing.as_ref().map(|c| c.name.clone());
        let current_type = existing
            .as_ref()
            .map(|c| c.data_type.clone())
            .unwrap_or_else(|| "VARCHAR".into());
        let type_items = type_options(engine_kind, &current_type);
        let data_type = new_select(window, cx, type_items, Some(current_type.as_str()), true);

        let explicit_charset = existing.as_ref().and_then(|c| c.charset.clone());
        let charset_items = charset_options(
            &catalog,
            inherited_cs.as_deref(),
            explicit_charset.as_deref(),
        );
        let charset = new_select(window, cx, charset_items, explicit_charset.as_deref(), true);
        let charset_is_inherited = explicit_charset.is_none();
        let explicit_collation = existing.as_ref().and_then(|c| c.collation.clone());
        let collation_items = collation_options(
            &catalog,
            explicit_charset.as_deref(),
            inherited_cs.as_deref(),
            inherited_col.as_deref(),
            explicit_collation.as_deref(),
            charset_is_inherited,
        );
        let collation = new_select(
            window,
            cx,
            collation_items,
            explicit_collation.as_deref(),
            true,
        );

        let length_val = existing
            .as_ref()
            .and_then(|c| c.length.clone())
            .or_else(|| {
                if existing.is_none() {
                    default_length_for(&current_type).map(|s| s.to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let length = new_input(
            window,
            cx,
            length_val,
            length_placeholder_for(engine_kind, &current_type),
            false,
        );
        self.bind_column_form_selects(window, cx, engine_kind, &data_type, &charset, &length);

        let spec = existing.clone();
        self.modal = Some(ModalState::EditColumn {
            table,
            editing_old_name,
            original: existing.clone(),
            engine_kind,
            name: new_input(
                window,
                cx,
                spec.as_ref().map(|c| c.name.as_str()).unwrap_or(""),
                "column_name",
                false,
            ),
            data_type,
            custom_type: new_input(window, cx, "", t(Msg::CustomType), false),
            length,
            charset,
            collation,
            default_val: new_input(
                window,
                cx,
                spec.as_ref()
                    .and_then(|c| c.default.clone())
                    .unwrap_or_default(),
                t(Msg::OptionalDefault),
                false,
            ),
            comment: new_input(
                window,
                cx,
                spec.as_ref()
                    .and_then(|c| c.comment.clone())
                    .unwrap_or_default(),
                t(Msg::OptionalComment),
                false,
            ),
            nullable: spec.as_ref().map(|c| c.nullable).unwrap_or(true),
            auto_increment: spec.as_ref().map(|c| c.auto_increment).unwrap_or(false),
            unsigned: spec.as_ref().map(|c| c.unsigned).unwrap_or(false),
            zerofill: spec.as_ref().map(|c| c.zerofill).unwrap_or(false),
            on_update: spec
                .as_ref()
                .map(|c| c.on_update_current_timestamp)
                .unwrap_or(false),
            primary_key: spec.as_ref().map(|c| c.primary_key).unwrap_or(false),
        });
        self.request_ddl_catalog_refresh(window, cx);
        cx.notify();
    }

    pub(crate) fn open_add_column_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.active_tab().session.as_ref().and_then(|s| {
            if !s.can_perform_on_selected(ObjectAction::EditStructure) {
                return None;
            }
            s.selected_table.clone()
        }) else {
            return;
        };
        self.open_column_modal(window, cx, table, None);
    }

    pub(crate) fn open_edit_selected_column_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditStructure) {
            return;
        }
        let engine = s.info.engine;
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some(row_ix) = s.selected_structure_row else {
            self.set_session_status(t_str(Msg::SelectAColumnRowFirst), cx);
            return;
        };
        let Some(col) = s
            .table_meta
            .as_ref()
            .and_then(|m| m.columns.get(row_ix))
            .cloned()
        else {
            return;
        };
        let spec = ColumnSpec::from_meta(engine, &col);
        self.open_column_modal(window, cx, table, Some(spec));
    }

    pub(crate) fn commit_edit_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::EditColumn {
            table,
            editing_old_name,
            original,
            engine_kind,
            name,
            data_type,
            custom_type,
            length,
            charset,
            collation,
            default_val,
            comment,
            nullable,
            auto_increment,
            unsigned,
            zerofill,
            on_update,
            primary_key,
        }) = self.modal.take()
        else {
            return;
        };
        self._modal_subscriptions.clear();
        let spec = column_from_form(
            engine_kind,
            original.as_ref(),
            read_input_val(&name, cx),
            read_select(&data_type, cx),
            read_input_val(&custom_type, cx),
            read_input_val(&length, cx),
            read_select(&charset, cx),
            read_select(&collation, cx),
            read_input_val(&default_val, cx),
            read_input_val(&comment, cx),
            nullable,
            auto_increment,
            unsigned,
            zerofill,
            on_update,
            primary_key,
        );
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let editing_existing_column = editing_old_name.is_some();
        let sqls = if let Some(old) = editing_old_name {
            match ace_sql::change_column_sqls(
                engine_kind,
                s.object_schema(),
                &table,
                &old,
                original.as_ref(),
                &spec,
            ) {
                Ok(sqls) => sqls,
                Err(DdlError::SqliteAlterUnsupported) => {
                    self.show_notice(
                        t_str(Msg::SaveColumn),
                        t_str(Msg::SqliteCannotModifyColumn),
                        NoticeTone::Info,
                        cx,
                    );
                    return;
                }
                Err(e) => {
                    self.show_error_notice(t_str(Msg::SaveColumn), ddl_error_message(&e), cx);
                    return;
                }
            }
        } else {
            match ace_sql::add_column_sqls(engine_kind, s.object_schema(), &table, &spec) {
                Ok(sqls) => sqls,
                Err(e) => {
                    self.show_error_notice(t_str(Msg::AddColumn), ddl_error_message(&e), cx);
                    return;
                }
            }
        };
        if sqls.is_empty() {
            return;
        }
        self.exec_ddl_sqls(
            sqls,
            editing_existing_column,
            t_str(Msg::ColumnSaved),
            window,
            cx,
        );
    }

    pub(crate) fn request_drop_selected_column(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditStructure) {
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some(row_ix) = s.selected_structure_row else {
            self.set_session_status(t_str(Msg::SelectAColumnFirst), cx);
            return;
        };
        let Some(col) = s
            .table_meta
            .as_ref()
            .and_then(|m| m.columns.get(row_ix))
            .map(|c| c.name.clone())
        else {
            return;
        };
        self.modal = Some(ModalState::Confirm {
            title: tf(Msg::DropColumnTitle, &[("column", &col)]),
            message: tf(
                Msg::DropColumnMessage,
                &[("column", &col), ("table", &table)],
            ),
            confirm_label: t_str(Msg::DropColumn).to_string(),
            sql: None,
            action: ConfirmAction::DropColumn { table, column: col },
        });
        cx.notify();
    }

    pub(crate) fn open_add_index_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.active_tab().session.as_ref().and_then(|s| {
            if !s.can_perform_on_selected(ObjectAction::EditStructure) {
                return None;
            }
            s.selected_table.clone()
        }) else {
            return;
        };
        self.modal = Some(ModalState::AddIndex {
            table,
            name: new_input(window, cx, "", "idx_column", false),
            columns: new_input(window, cx, "", "col1, col2", false),
            unique: false,
        });
        cx.notify();
    }

    pub(crate) fn commit_add_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::AddIndex {
            table,
            name,
            columns,
            unique,
        }) = self.modal.take()
        else {
            return;
        };
        let idx_name = read_input_val(&name, cx).trim().to_string();
        let cols_raw = read_input_val(&columns, cx);
        let cols: Vec<&str> = cols_raw
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if idx_name.is_empty() || cols.is_empty() {
            return;
        }
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let sql = match ace_sql::add_index_sql(
            s.info.engine,
            s.object_schema(),
            &table,
            &idx_name,
            &cols,
            unique,
        ) {
            Ok(sql) => sql,
            Err(err) => {
                self.show_notice(
                    t_str(Msg::IndexAdded),
                    ddl_error_message(&err),
                    NoticeTone::Info,
                    cx,
                );
                return;
            }
        };
        self.exec_ddl_and_reload_table(sql, t_str(Msg::IndexAdded), window, cx);
    }

    pub(crate) fn request_drop_selected_index(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditStructure) {
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some(row_ix) = s.selected_index_row else {
            self.set_session_status(t_str(Msg::SelectAnIndexFirst), cx);
            return;
        };
        let Some(idx) = s.table_meta.as_ref().and_then(|m| m.indexes.get(row_ix)) else {
            return;
        };
        let idx_name = idx.name.clone();
        let primary = idx.primary;
        let unique_constraint = idx.unique && !idx.index_type.eq_ignore_ascii_case("INDEX");
        self.modal = Some(ModalState::Confirm {
            title: tf(Msg::DropIndexTitle, &[("name", &idx_name)]),
            message: tf(
                Msg::DropIndexMessage,
                &[("name", &idx_name), ("table", &table)],
            ),
            confirm_label: t_str(Msg::DropIndex).to_string(),
            sql: None,
            action: ConfirmAction::DropIndex {
                table,
                index: idx_name,
                primary,
                unique_constraint,
            },
        });
        cx.notify();
    }

    pub(crate) fn open_add_foreign_key_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(table) = self.active_tab().session.as_ref().and_then(|s| {
            if !s.can_perform_on_selected(ObjectAction::EditStructure) {
                return None;
            }
            s.selected_table.clone()
        }) else {
            return;
        };
        self.modal = Some(ModalState::AddForeignKey {
            table: table.clone(),
            name: new_input(window, cx, format!("fk_{table}_"), "fk_name", false),
            column: new_input(window, cx, "", "user_id", false),
            ref_table: new_input(window, cx, "", "users", false),
            ref_column: new_input(window, cx, "id", "id", false),
            on_update: new_input(
                window,
                cx,
                "RESTRICT",
                "RESTRICT / CASCADE / SET NULL",
                false,
            ),
            on_delete: new_input(
                window,
                cx,
                "RESTRICT",
                "RESTRICT / CASCADE / SET NULL",
                false,
            ),
        });
        cx.notify();
    }

    pub(crate) fn commit_add_foreign_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::AddForeignKey {
            table,
            name,
            column,
            ref_table,
            ref_column,
            on_update,
            on_delete,
        }) = self.modal.take()
        else {
            return;
        };
        let cname = read_input_val(&name, cx).trim().to_string();
        let col_raw = read_input_val(&column, cx);
        let rtbl = read_input_val(&ref_table, cx).trim().to_string();
        let rcol_raw = read_input_val(&ref_column, cx);
        let upd = read_input_val(&on_update, cx);
        let del = read_input_val(&on_delete, cx);
        let cols: Vec<&str> = col_raw
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        let rcols: Vec<&str> = rcol_raw
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if cname.is_empty() || cols.is_empty() || rtbl.is_empty() || rcols.is_empty() {
            return;
        }
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let sql = match ace_sql::add_foreign_key_sql(
            s.info.engine,
            s.object_schema(),
            &table,
            &cname,
            &cols,
            &rtbl,
            &rcols,
            if upd.trim().is_empty() {
                "RESTRICT"
            } else {
                upd.trim()
            },
            if del.trim().is_empty() {
                "RESTRICT"
            } else {
                del.trim()
            },
        ) {
            Ok(sql) => sql,
            Err(err) => {
                self.show_notice(
                    t_str(Msg::ForeignKeyAdded),
                    ddl_error_message(&err),
                    NoticeTone::Info,
                    cx,
                );
                return;
            }
        };
        self.exec_ddl_and_reload_table(sql, t_str(Msg::ForeignKeyAdded), window, cx);
    }

    pub(crate) fn request_drop_selected_relation(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditStructure) {
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some(row_ix) = s.selected_relation_row else {
            self.set_session_status(t_str(Msg::SelectAForeignKeyFirst), cx);
            return;
        };
        let Some(fk_name) = s
            .table_meta
            .as_ref()
            .and_then(|m| m.foreign_keys.get(row_ix))
            .map(|f| f.name.clone())
        else {
            return;
        };
        self.modal = Some(ModalState::Confirm {
            title: tf(Msg::DropForeignKeyTitle, &[("name", &fk_name)]),
            message: tf(
                Msg::DropForeignKeyMessage,
                &[("name", &fk_name), ("table", &table)],
            ),
            confirm_label: t_str(Msg::DropForeignKey).to_string(),
            sql: None,
            action: ConfirmAction::DropForeignKey {
                table,
                constraint: fk_name,
            },
        });
        cx.notify();
    }

    pub(crate) fn open_add_trigger_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.active_tab().session.as_ref().and_then(|s| {
            if !s.can_perform_on_selected(ObjectAction::EditStructure) {
                return None;
            }
            s.selected_table.clone()
        }) else {
            return;
        };
        self.modal = Some(ModalState::AddTrigger {
            table: table.clone(),
            name: new_input(window, cx, format!("trg_{table}_"), "trigger_name", false),
            timing: "BEFORE".into(),
            event: "INSERT".into(),
            body: new_textarea(window, cx, "BEGIN\n  -- trigger body\nEND", "BEGIN ... END"),
        });
        cx.notify();
    }

    pub(crate) fn commit_add_trigger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::AddTrigger {
            table,
            name,
            timing,
            event,
            body,
        }) = self.modal.take()
        else {
            return;
        };
        let tname = read_input_val(&name, cx).trim().to_string();
        let stmt = body.read(cx).value().to_string();
        if tname.is_empty() || stmt.trim().is_empty() {
            return;
        }
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let sql = match ace_sql::create_trigger_sql(
            s.info.engine,
            s.object_schema(),
            &tname,
            &timing,
            &event,
            &table,
            &stmt,
        ) {
            Ok(sql) => sql,
            Err(err) => {
                self.show_notice(
                    t_str(Msg::TriggerCreated),
                    ddl_error_message(&err),
                    NoticeTone::Info,
                    cx,
                );
                return;
            }
        };
        self.exec_ddl_and_reload_table(sql, t_str(Msg::TriggerCreated), window, cx);
    }

    pub(crate) fn request_drop_selected_trigger(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditStructure) {
            return;
        }
        let Some(row_ix) = s.selected_trigger_row else {
            self.set_session_status(t_str(Msg::SelectATriggerFirst), cx);
            return;
        };
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some(trigger) = s.triggers.get(row_ix).map(|t| t.name.clone()) else {
            return;
        };
        self.modal = Some(ModalState::Confirm {
            title: tf(Msg::DropTriggerTitle, &[("name", &trigger)]),
            message: tf(Msg::DropTriggerMessage, &[("name", &trigger)]),
            confirm_label: t_str(Msg::DropTrigger).to_string(),
            sql: None,
            action: ConfirmAction::DropTrigger { table, trigger },
        });
        cx.notify();
    }

    pub(crate) fn save_table_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditStructure) {
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let comment = read_input_val(&s.table_comment_input, cx);
        let sql = match ace_sql::alter_table_comment_sql(
            s.info.engine,
            s.object_schema(),
            &table,
            &comment,
        ) {
            Ok(sql) => sql,
            Err(err) => {
                self.show_notice(
                    t_str(Msg::UpdatedTableComment),
                    ddl_error_message(&err),
                    NoticeTone::Info,
                    cx,
                );
                return;
            }
        };
        self.exec_ddl_and_reload_table(sql, t_str(Msg::UpdatedTableComment), window, cx);
    }

    pub(crate) fn run_table_maintenance(
        &mut self,
        op: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditStructure) {
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let sql = format!(
            "{op} {}",
            s.conn
                .dialect()
                .qualified_name(Some(s.object_schema()), &table)
        );
        self.exec_ddl_and_reload_table(sql, op, window, cx);
    }

    pub(crate) fn request_ddl_catalog_refresh(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let conn = s.raw_conn.clone();
        let engine = s.info.engine;
        cx.spawn_in(window, async move |this, cx| {
            let catalog = tokio_rt()
                .spawn(async move { load_ddl_catalog(&conn, engine).await })
                .await
                .unwrap_or_else(|_| ace_sql::DdlCatalog::fallback(engine));
            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.ddl_catalog = catalog;
                }
                this.rebind_open_ddl_form_catalog(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn rebind_open_ddl_form_catalog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.modal.as_ref() {
            Some(ModalState::AddTable { .. }) => self.refresh_add_table_collations(window, cx),
            Some(ModalState::AddDatabase { .. }) => self.refresh_add_database_selects(window, cx),
            Some(ModalState::EditColumn { .. }) => self.refresh_edit_column_collations(window, cx),
            _ => {}
        }
    }

    pub(crate) fn refresh_add_database_selects(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let catalog = s.ddl_catalog.clone();
        let Some(ModalState::AddDatabase {
            charset, collation, ..
        }) = self.modal.as_ref()
        else {
            return;
        };
        let charset_val = read_select(charset, cx);
        let collation_val = read_select(collation, cx);
        let charset = charset.clone();
        let collation = collation.clone();
        let extra = (!charset_val.is_empty()).then_some(charset_val.as_str());
        replace_select_items(
            &charset,
            charset_options(&catalog, catalog.default_charset.as_deref(), extra),
            Some(&charset_val),
            window,
            cx,
        );
        let inherited = charset_val.is_empty();
        let items = collation_options(
            &catalog,
            if inherited {
                None
            } else {
                Some(charset_val.as_str())
            },
            catalog.default_charset.as_deref(),
            catalog.default_collation.as_deref(),
            if collation_val.is_empty() {
                None
            } else {
                Some(collation_val.as_str())
            },
            inherited,
        );
        replace_select_items(&collation, items, Some(&collation_val), window, cx);
    }

    pub(crate) fn exec_ddl_and_reload_table(
        &mut self,
        sql: String,
        ok_msg: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.exec_ddl_sqls(vec![sql], false, ok_msg, window, cx);
    }

    fn exec_ddl_sqls(
        &mut self,
        sqls: Vec<String>,
        editing_existing_column: bool,
        ok_msg: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if sqls.is_empty() {
            return;
        }
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        let engine = s.info.engine;
        if !s.supports_gui_mutations()
            && !(engine == EngineKind::Oracle && editing_existing_column && sqls.len() == 1)
        {
            return;
        }
        let conn = s.conn.clone();
        let independent_connection = editing_existing_column
            && (engine.is_postgres_family() || engine == EngineKind::Oracle);
        let connection_settings = independent_connection.then(|| {
            let mut info = s.info.clone();
            if engine.is_postgres_family() && !s.current_db.is_empty() {
                info.database = Some(s.current_db.clone());
            }
            (info, s.console.clone(), s.current_db.clone())
        });
        s.loading
            .begin(LoadingScope::Structure, t_str(Msg::ApplyingSchemaChange));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    if let Some((info, console, database)) = connection_settings {
                        let (connection, tunnel) = open_raw_connection(&info).await?;
                        let connection: Arc<dyn Connection> =
                            Arc::new(LoggedConnection::new(connection, console, database, tunnel));
                        let result = if engine.is_postgres_family() && sqls.len() > 1 {
                            connection.execute_ddl_transaction(&sqls).await
                        } else {
                            exec_single_sql(&connection, &sqls[0]).await.map(|_| ())
                        };
                        let _ = connection.close().await;
                        return result;
                    }
                    for sql in &sqls {
                        exec_single_sql(&conn, sql).await?;
                    }
                    AceResult::Ok(())
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Structure);
                    match res {
                        Ok(_) => {
                            s.status = ok_msg.into();
                            if let Some(table) = s.selected_table.clone() {
                                let kind = s.selected_kind;
                                this.select_table_kind_in(tab_id, table, kind, window, cx);
                            }
                        }
                        Err(e) => {
                            this.show_error_notice_for_tab(
                                tab_id,
                                t_str(Msg::OperationFailed),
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

    // ─── Confirm Modal Executor ─────────────────────────────────────────────
}
