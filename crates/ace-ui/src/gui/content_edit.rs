//! Method group extracted from `root.rs` so `AceApp` stays the GPUI entity.

use crate::gui::field_editors::{
    detect_field_editor_mode, detect_image_info, encode_base64, extract_geometry_from_value,
    extract_image_bytes, format_byte_size, format_hex_spaced, geojson_to_geometry,
    geometry_to_geojson, geometry_to_wkt, image_bytes_to_write_value, inspect_json,
    is_binary_column_type, is_geometry_column_type, minify_json, parse_geometry_text,
    parse_hex_input, pretty_json, sort_json_keys, value_to_write_value,
    write_value_to_preview_value, FieldEditorMode, ImageStorageKind,
};
use crate::gui::root::{new_input, new_textarea, read_input_val, set_input_val, AceApp};
use crate::gui::runtime::{
    default_export_dir, exec_single_sql, fetch_table_page, run_sql_multi, tokio_rt,
};
use crate::gui::state::{
    FieldEditorState, GeometryEditFormat, HexEditSubMode, JsonViewMode, LoadingScope, ModalState,
    ObjectAction, PendingQueryDelete, RowDeleteTarget, RowEditorField, RowEditorModalState,
    WorkspaceSession,
};
use crate::i18n::{filter_op_by_label, is_custom_where, t, t_str, tf, Msg};
use crate::views::MainViewTab;
use ace_core::Value;
use ace_driver::query::CancelToken;
use ace_sql::{
    build_query_result_delete, build_update_row_values, CellWriteValue, FilterNode, FilterOp,
    QueryDeleteRequest, QueryUpdateError,
};
use gpui_kit::component::table::ColumnSort;
use gpui_kit::*;
use std::sync::Arc;

impl AceApp {
    pub(crate) fn order_clause(session: &WorkspaceSession) -> Option<String> {
        let col = session.sort_column.as_ref()?;
        let dir = if session.sort_desc { "DESC" } else { "ASC" };
        Some(format!("{} {dir}", session.conn.dialect().quote_ident(col)))
    }

    pub(crate) fn load_content_page(
        &mut self,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page_size = ace_store::load_settings()
            .unwrap_or_default()
            .table
            .page_size();
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::BrowseData) {
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let conn = s.conn.clone();
        let expected_conn_id = conn.id();
        let db = s.object_schema().to_string();
        let expected_schema = db.clone();
        let expected_table = table.clone();
        let expected_kind = s.selected_kind;
        let offset = if page_size == 0 || page_size != s.page_size {
            0
        } else {
            offset
        };
        s.page_size = page_size;
        let limit = page_size;
        let order = Self::order_clause(s);
        let where_clause = s.where_clause.clone();
        let sort_col = s.sort_column.clone();
        let sort_desc = s.sort_desc;
        s.table_load_seq = s.table_load_seq.wrapping_add(1);
        let seq = s.table_load_seq;
        if let Some(prev) = s.active_cancel.take() {
            prev.cancel();
        }
        let cancel = CancelToken::new();
        s.active_cancel = Some(cancel.child());
        s.loading
            .begin(LoadingScope::Content, t_str(Msg::LoadingRows));
        s.selected_cell = None;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move {
                    fetch_table_page(
                        &conn,
                        &db,
                        &table,
                        limit,
                        offset,
                        order.as_deref(),
                        where_clause.as_deref(),
                        cancel,
                    )
                    .await
                })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, _window, cx| {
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
                    s.page_offset = offset;
                    match res {
                        Ok(page) => {
                            let loaded = page.cells.len();
                            s.content_columns = page.columns.clone();
                            s.update_page_row_count(page.total_count, page.cells.len(), offset);
                            s.content_raw = Some(page.raw_result);
                            s.content_table.update(cx, |t, cx| {
                                t.clear_selection(cx);
                                t.delegate_mut().set_data(
                                    page.columns,
                                    page.cells,
                                    sort_col.as_deref(),
                                    sort_desc,
                                );
                                t.refresh(cx);
                            });
                            let start = if loaded == 0 { 0 } else { offset + 1 };
                            let end = offset + loaded;
                            let table_name = s.selected_table.clone().unwrap_or_else(|| "?".into());
                            s.status = tf(
                                Msg::TableRowsRange,
                                &[
                                    ("db", &s.current_db),
                                    ("table", &table_name),
                                    ("start", &start.to_string()),
                                    ("end", &end.to_string()),
                                    ("total", &s.row_count_label()),
                                ],
                            );
                        }
                        Err(ace_core::AceError::Cancelled) => {
                            s.status = t_str(Msg::QueryCancelled).to_string();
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

    pub(crate) fn apply_content_sort(
        &mut self,
        col: String,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            match sort {
                ColumnSort::Ascending => {
                    s.sort_column = Some(col);
                    s.sort_desc = false;
                }
                ColumnSort::Descending => {
                    s.sort_column = Some(col);
                    s.sort_desc = true;
                }
                ColumnSort::Default => {
                    s.sort_column = None;
                    s.sort_desc = false;
                }
            }
        }
        self.load_content_page(0, window, cx);
    }

    pub(crate) fn apply_content_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let col_choice = s
            .filter_col_select
            .read(cx)
            .selected_value()
            .map(|v| v.to_string())
            .unwrap_or_else(|| t_str(Msg::CustomWhere).to_string());
        let op_label = s
            .filter_op_select
            .read(cx)
            .selected_value()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "=".into());
        let raw_val = read_input_val(&s.content_filter_value, cx);
        let dialect = s.conn.dialect();

        let where_sql = if is_custom_where(&col_choice) {
            let trimmed = raw_val
                .trim()
                .trim_start_matches("WHERE")
                .trim_start_matches("where")
                .trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        } else {
            let op = filter_op_by_label(&op_label);
            if op.needs_value() && raw_val.trim().is_empty() {
                None
            } else {
                let node = FilterNode::rule(
                    col_choice,
                    op,
                    if matches!(op, FilterOp::IsNull | FilterOp::IsNotNull) {
                        None
                    } else {
                        Some(raw_val)
                    },
                );
                let clause = node.to_where_clause_for_dialect(dialect.as_ref());
                if clause.is_empty() {
                    None
                } else {
                    Some(clause)
                }
            }
        };

        if let Some(s) = self.active_tab_mut().session.as_mut() {
            if s.where_clause != where_sql {
                s.clear_content_page(cx);
            }
            s.where_clause = where_sql;
            s.invalidate_row_count();
        }
        self.load_content_page(0, window, cx);
    }

    pub(crate) fn clear_content_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inp = self
            .active_tab()
            .session
            .as_ref()
            .map(|s| s.content_filter_value.clone());
        if let Some(inp) = inp {
            set_input_val(&inp, "", window, cx);
        }
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            if s.where_clause.is_some() {
                s.clear_content_page(cx);
            }
            s.where_clause = None;
            s.invalidate_row_count();
        }
        self.load_content_page(0, window, cx);
    }

    pub(crate) fn on_select_content_cell(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cell_val = {
            let Some(s) = self.active_tab_mut().session.as_mut() else {
                return;
            };
            s.selected_cell = Some((row, col));
            let val = s
                .content_table
                .read(cx)
                .delegate()
                .cell(row, col)
                .map(|c| {
                    if c.is_null {
                        String::new()
                    } else {
                        c.display.clone()
                    }
                })
                .unwrap_or_default();
            (s.cell_edit_input.clone(), val)
        };
        set_input_val(&cell_val.0, cell_val.1, window, cx);
        cx.notify();
    }

    pub(crate) fn row_keys(
        session: &WorkspaceSession,
        row_ix: usize,
        cx: &App,
    ) -> (Vec<(String, String, bool)>, Vec<(String, String, bool)>) {
        let table = session.content_table.read(cx);
        let Some(row) = table.delegate().row(row_ix) else {
            return (Vec::new(), Vec::new());
        };
        let all: Vec<(String, String, bool)> = session
            .content_columns
            .iter()
            .enumerate()
            .map(|(i, col)| match row.get(i) {
                Some(cell) => (col.clone(), cell.display.clone(), cell.is_null),
                None => (col.clone(), String::new(), true),
            })
            .collect();

        let pks: Vec<(String, String, bool)> = session
            .table_meta
            .as_ref()
            .map(|meta| {
                meta.columns
                    .iter()
                    .filter(|c| c.primary_key)
                    .filter_map(|c| {
                        let idx = session.content_columns.iter().position(|n| n == &c.name)?;
                        let cell = row.get(idx)?;
                        Some((c.name.clone(), cell.display.clone(), cell.is_null))
                    })
                    .collect()
            })
            .unwrap_or_default();

        (pks, all)
    }

    pub(crate) fn raw_cell_value(
        session: &WorkspaceSession,
        row: usize,
        col: usize,
        cx: &App,
    ) -> Value {
        if let Some(val) = session
            .content_raw
            .as_ref()
            .and_then(|res| res.rows.get(row))
            .and_then(|r| r.get(col))
        {
            return val.clone();
        }
        session
            .content_table
            .read(cx)
            .delegate()
            .cell(row, col)
            .map(|c| {
                if c.is_null {
                    Value::Null
                } else {
                    Value::String(c.display.clone())
                }
            })
            .unwrap_or(Value::Null)
    }

    pub(crate) fn column_type_for(session: &WorkspaceSession, col_index: usize) -> Option<String> {
        let col_name = session.content_columns.get(col_index)?;
        if let Some(meta) = &session.table_meta {
            if let Some(cm) = meta
                .columns
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(col_name))
            {
                let ty = if !cm.full_type.trim().is_empty() {
                    cm.full_type.trim()
                } else {
                    cm.data_type.trim()
                };
                if !ty.is_empty() {
                    return Some(ty.to_string());
                }
            }
        }
        session
            .content_raw
            .as_ref()
            .and_then(|r| r.columns.get(col_index))
            .map(|c| c.data_type.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub(crate) fn row_value_keys(
        session: &WorkspaceSession,
        row_ix: usize,
        cx: &App,
    ) -> (Vec<(String, Value)>, Vec<(String, Value)>) {
        let all: Vec<(String, Value)> = session
            .content_columns
            .iter()
            .enumerate()
            .map(|(i, col)| (col.clone(), Self::raw_cell_value(session, row_ix, i, cx)))
            .collect();

        let pks: Vec<(String, Value)> = session
            .table_meta
            .as_ref()
            .map(|meta| {
                meta.columns
                    .iter()
                    .filter(|c| c.primary_key)
                    .filter_map(|c| {
                        let idx = session
                            .content_columns
                            .iter()
                            .position(|n| n.eq_ignore_ascii_case(&c.name))?;
                        Some((
                            c.name.clone(),
                            Self::raw_cell_value(session, row_ix, idx, cx),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();

        (pks, all)
    }

    pub(crate) fn save_inline_cell_edit(
        &mut self,
        set_null: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let Some((row, col)) = s.selected_cell else {
            return;
        };
        let col_type = Self::column_type_for(s, col);
        let write_val = if set_null {
            CellWriteValue::Null
        } else {
            let new_val = read_input_val(&s.cell_edit_input, cx);
            CellWriteValue::Scalar {
                raw: new_val,
                column_type: col_type,
            }
        };
        self.update_cell_typed(row, col, write_val, window, cx);
    }

    pub(crate) fn update_cell_typed(
        &mut self,
        row: usize,
        col: usize,
        value: CellWriteValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditData) {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some(col_name) = s.content_columns.get(col).cloned() else {
            return;
        };
        let (pks, all) = Self::row_value_keys(s, row, cx);
        let dialect = s.conn.dialect();
        let db = s.object_schema().to_string();
        let sql = match build_update_row_values(
            &dialect,
            &db,
            &table,
            &[(col_name.clone(), value)],
            &pks,
            &all,
        ) {
            Ok(sql) => sql,
            Err(e) => {
                self.set_session_status(e, cx);
                return;
            }
        };
        let conn = s.conn.clone();
        let offset = s.page_offset;
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading
                .begin(LoadingScope::Content, t_str(Msg::SavingCell));
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { exec_single_sql(&conn, &sql).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Content);
                    match res {
                        Ok(_) => {
                            s.status = tf(Msg::UpdatedColumn, &[("column", &col_name)]);
                            this.load_content_page(offset, window, cx);
                        }
                        Err(e) => s.status = tf(Msg::UpdateFailed, &[("error", &e.to_string())]),
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn make_image_cache(bytes: &[u8]) -> Option<Arc<gpui_kit::Image>> {
        let info = detect_image_info(bytes)?;
        Some(Arc::new(gpui_kit::Image::from_bytes(
            info.format.to_gpui_format(),
            bytes.to_vec(),
        )))
    }

    fn build_field_editor_state(
        &mut self,
        row: usize,
        col: usize,
        column_name: String,
        column_type: Option<String>,
        value: Value,
        forced_mode: Option<FieldEditorMode>,
        return_to_row: Option<Box<RowEditorModalState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> FieldEditorState {
        let is_null = value.is_null();
        let mode =
            forced_mode.unwrap_or_else(|| detect_field_editor_mode(&value, column_type.as_deref()));

        let mut raw_bytes: Vec<u8> = match &value {
            Value::Bytes(b) => b.clone(),
            Value::String(s) => s.as_bytes().to_vec(),
            Value::Json(j) => j.to_string().into_bytes(),
            Value::Null => Vec::new(),
            other => other.to_string().into_bytes(),
        };
        let mut image_storage = if column_type
            .as_deref()
            .is_some_and(|t| is_binary_column_type(&t.to_ascii_lowercase()))
        {
            ImageStorageKind::RawBytes
        } else {
            ImageStorageKind::RawBytes
        };
        if let Some((img_bytes, storage)) = extract_image_bytes(&value) {
            raw_bytes = img_bytes;
            image_storage = storage;
        }
        let image_cache = Self::make_image_cache(&raw_bytes);

        let mut hex_view = HexEditSubMode::HexEdit;
        let mut srid_text = String::new();
        let initial_text = match mode {
            FieldEditorMode::Json => match &value {
                Value::Null => String::new(),
                Value::Json(j) => serde_json::to_string_pretty(j).unwrap_or_else(|_| j.to_string()),
                Value::String(s) => pretty_json(s).unwrap_or_else(|_| s.clone()),
                other => other.to_string(),
            },
            FieldEditorMode::Hex => {
                if raw_bytes.len() > 65_536 {
                    hex_view = HexEditSubMode::HexDump;
                    String::new()
                } else {
                    format_hex_spaced(&raw_bytes)
                }
            }
            FieldEditorMode::Image => String::new(),
            FieldEditorMode::Geometry => {
                let (wkt, srid, _) = extract_geometry_from_value(&value);
                if let Some(id) = srid {
                    srid_text = id.to_string();
                }
                wkt
            }
            FieldEditorMode::Text => match &value {
                Value::Null => String::new(),
                Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
                other => other.to_string(),
            },
        };

        let textarea = new_textarea(window, cx, initial_text, t(Msg::FieldValue));
        let geom_srid = new_input(window, cx, srid_text, "0 / 4326", false);

        if return_to_row.is_none() {
            self._modal_subscriptions.clear();
        }
        let ta_sub = cx.subscribe_in(
            &textarea,
            window,
            |this, _, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                    if let Some(ModalState::FieldEditor(ed)) = this.modal.as_mut() {
                        ed.error = None;
                    }
                    cx.notify();
                }
            },
        );
        let srid_sub = cx.subscribe_in(
            &geom_srid,
            window,
            |this, _, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                    if let Some(ModalState::FieldEditor(ed)) = this.modal.as_mut() {
                        ed.error = None;
                    }
                    cx.notify();
                }
            },
        );
        self.bind_modal_sub(ta_sub);
        self.bind_modal_sub(srid_sub);

        FieldEditorState {
            row,
            col,
            column_name,
            column_type,
            mode,
            is_null,
            textarea,
            json_view: JsonViewMode::Source,
            raw_bytes,
            hex_view,
            image_storage,
            image_cache,
            geom_format: GeometryEditFormat::Wkt,
            geom_srid,
            error: None,
            notice: None,
            return_to_row,
        }
    }

    pub(crate) fn open_selected_cell_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((row, col, col_name, col_type, val)) =
            self.active_tab().session.as_ref().and_then(|s| {
                let (row, col) = s.selected_cell?;
                let col_name = s
                    .content_columns
                    .get(col)
                    .cloned()
                    .unwrap_or_else(|| format!("col_{col}"));
                let col_type = Self::column_type_for(s, col);
                let val = Self::raw_cell_value(s, row, col, cx);
                Some((row, col, col_name, col_type, val))
            })
        else {
            return;
        };

        let state = self
            .build_field_editor_state(row, col, col_name, col_type, val, None, None, window, cx);
        self.modal = Some(ModalState::FieldEditor(Box::new(state)));
        cx.notify();
    }

    fn sync_hex_buffer_from_textarea(&mut self, cx: &App) -> Result<(), String> {
        let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() else {
            return Ok(());
        };
        if ed.mode != FieldEditorMode::Hex || ed.is_null {
            return Ok(());
        }
        match ed.hex_view {
            HexEditSubMode::HexDump => Ok(()),
            HexEditSubMode::HexEdit => {
                let raw = ed.textarea.read(cx).value().to_string();
                let bytes = parse_hex_input(&raw)
                    .map_err(|e| tf(Msg::HexInvalidError, &[("error", &e)]))?;
                ed.raw_bytes = bytes;
                ed.image_cache = Self::make_image_cache(&ed.raw_bytes);
                Ok(())
            }
            HexEditSubMode::Base64 => {
                let raw = ed.textarea.read(cx).value().to_string();
                let bytes = crate::gui::field_editors::decode_base64(&raw)
                    .map_err(|e| tf(Msg::Base64InvalidError, &[("error", &e)]))?;
                ed.raw_bytes = bytes;
                ed.image_cache = Self::make_image_cache(&ed.raw_bytes);
                Ok(())
            }
            HexEditSubMode::Utf8 => {
                let raw = ed.textarea.read(cx).value().to_string();
                ed.raw_bytes = raw.into_bytes();
                ed.image_cache = Self::make_image_cache(&ed.raw_bytes);
                Ok(())
            }
        }
    }

    pub(crate) fn switch_field_editor_mode(
        &mut self,
        target: FieldEditorMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = match &self.modal {
            Some(ModalState::FieldEditor(ed)) => ed.mode,
            _ => return,
        };
        if current == target {
            return;
        }
        // Best-effort sync out of current mode into raw_bytes/textarea.
        if current == FieldEditorMode::Hex {
            let _ = self.sync_hex_buffer_from_textarea(cx);
        } else if matches!(
            current,
            FieldEditorMode::Text | FieldEditorMode::Json | FieldEditorMode::Geometry
        ) {
            if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                let text = ed.textarea.read(cx).value().to_string();
                if !text.is_empty() || ed.raw_bytes.is_empty() {
                    if let Some((img_bytes, storage)) =
                        extract_image_bytes(&Value::String(text.clone()))
                    {
                        ed.raw_bytes = img_bytes;
                        ed.image_storage = storage;
                    } else {
                        ed.raw_bytes = text.into_bytes();
                    }
                    ed.image_cache = Self::make_image_cache(&ed.raw_bytes);
                }
            }
        }

        let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() else {
            return;
        };
        ed.mode = target;
        ed.error = None;
        ed.notice = None;
        let ta = ed.textarea.clone();
        let srid_inp = ed.geom_srid.clone();

        match target {
            FieldEditorMode::Text => {
                let text = String::from_utf8_lossy(&ed.raw_bytes).into_owned();
                ta.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            FieldEditorMode::Json => {
                let raw = String::from_utf8_lossy(&ed.raw_bytes).into_owned();
                let formatted = pretty_json(&raw).unwrap_or(raw);
                ed.json_view = JsonViewMode::Source;
                ta.update(cx, |s, cx| s.set_value(formatted, window, cx));
            }
            FieldEditorMode::Hex => {
                if ed.raw_bytes.len() > 65_536 {
                    ed.hex_view = HexEditSubMode::HexDump;
                } else {
                    ed.hex_view = HexEditSubMode::HexEdit;
                    let hex_str = format_hex_spaced(&ed.raw_bytes);
                    ta.update(cx, |s, cx| s.set_value(hex_str, window, cx));
                }
            }
            FieldEditorMode::Image => {
                ed.image_cache = Self::make_image_cache(&ed.raw_bytes);
            }
            FieldEditorMode::Geometry => {
                ed.geom_format = GeometryEditFormat::Wkt;
                let probe_val = if std::str::from_utf8(&ed.raw_bytes).is_ok() {
                    Value::String(String::from_utf8_lossy(&ed.raw_bytes).into_owned())
                } else {
                    Value::Bytes(ed.raw_bytes.clone())
                };
                let (wkt, srid, _) = extract_geometry_from_value(&probe_val);
                ta.update(cx, |s, cx| s.set_value(wkt, window, cx));
                if let Some(id) = srid {
                    set_input_val(&srid_inp, id.to_string(), window, cx);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn set_field_editor_json_view(
        &mut self,
        view: JsonViewMode,
        cx: &mut Context<Self>,
    ) {
        if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
            ed.json_view = view;
            ed.error = None;
            cx.notify();
        }
    }

    pub(crate) fn pretty_format_field_editor_json(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ta = match &self.modal {
            Some(ModalState::FieldEditor(ed)) => ed.textarea.clone(),
            _ => return,
        };
        let raw = ta.read(cx).value().to_string();
        match pretty_json(&raw) {
            Ok(pretty) => {
                ta.update(cx, |s, cx| s.set_value(pretty, window, cx));
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.error = None;
                }
            }
            Err(e) => {
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.error = Some(tf(Msg::JsonInvalidStatus, &[("error", &e)]));
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn minify_field_editor_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ta = match &self.modal {
            Some(ModalState::FieldEditor(ed)) => ed.textarea.clone(),
            _ => return,
        };
        let raw = ta.read(cx).value().to_string();
        match minify_json(&raw) {
            Ok(compact) => {
                ta.update(cx, |s, cx| s.set_value(compact, window, cx));
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.error = None;
                }
            }
            Err(e) => {
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.error = Some(tf(Msg::JsonInvalidStatus, &[("error", &e)]));
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn sort_field_editor_json_keys(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ta = match &self.modal {
            Some(ModalState::FieldEditor(ed)) => ed.textarea.clone(),
            _ => return,
        };
        let raw = ta.read(cx).value().to_string();
        match sort_json_keys(&raw) {
            Ok(sorted) => {
                ta.update(cx, |s, cx| s.set_value(sorted, window, cx));
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.error = None;
                }
            }
            Err(e) => {
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.error = Some(tf(Msg::JsonInvalidStatus, &[("error", &e)]));
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn set_field_editor_hex_submode(
        &mut self,
        target: HexEditSubMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.sync_hex_buffer_from_textarea(cx) {
            if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                ed.error = Some(err);
            }
            cx.notify();
            return;
        }
        let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() else {
            return;
        };
        ed.hex_view = target;
        ed.error = None;
        let ta = ed.textarea.clone();
        match target {
            HexEditSubMode::HexEdit => {
                let slice = &ed.raw_bytes[..ed.raw_bytes.len().min(65_536)];
                let text = format_hex_spaced(slice);
                ta.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            HexEditSubMode::HexDump => {}
            HexEditSubMode::Base64 => {
                let slice = &ed.raw_bytes[..ed.raw_bytes.len().min(131_072)];
                let text = encode_base64(slice);
                ta.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            HexEditSubMode::Utf8 => {
                let slice = &ed.raw_bytes[..ed.raw_bytes.len().min(131_072)];
                let text = String::from_utf8_lossy(slice).into_owned();
                ta.update(cx, |s, cx| s.set_value(text, window, cx));
            }
        }
        cx.notify();
    }

    pub(crate) fn load_file_into_field_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = match &self.modal {
            Some(ModalState::FieldEditor(ed)) if ed.mode == FieldEditorMode::Image => {
                t(Msg::LoadImage)
            }
            Some(ModalState::FieldEditor(_)) => t(Msg::LoadFile),
            _ => return,
        };
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = receiver.await else {
                return;
            };
            let Some(picked) = paths.pop() else {
                return;
            };
            let file_name = picked
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();
            let read_res = tokio_rt()
                .spawn(async move { tokio::fs::read(&picked).await })
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                let Some(ModalState::FieldEditor(ed)) = this.modal.as_mut() else {
                    return;
                };
                match read_res {
                    Ok(bytes) => {
                        let size_str = format_byte_size(bytes.len());
                        ed.raw_bytes = bytes;
                        ed.is_null = false;
                        ed.error = None;
                        ed.notice = Some(tf(
                            Msg::FileLoadedNotice,
                            &[("size", &size_str), ("name", &file_name)],
                        ));
                        ed.image_cache = Self::make_image_cache(&ed.raw_bytes);
                        let ta = ed.textarea.clone();
                        match ed.mode {
                            FieldEditorMode::Hex => {
                                if ed.raw_bytes.len() > 65_536 {
                                    ed.hex_view = HexEditSubMode::HexDump;
                                } else {
                                    match ed.hex_view {
                                        HexEditSubMode::HexEdit => {
                                            let s = format_hex_spaced(&ed.raw_bytes);
                                            ta.update(cx, |st, cx| st.set_value(s, window, cx));
                                        }
                                        HexEditSubMode::Base64 => {
                                            let s = encode_base64(&ed.raw_bytes);
                                            ta.update(cx, |st, cx| st.set_value(s, window, cx));
                                        }
                                        HexEditSubMode::Utf8 => {
                                            let s =
                                                String::from_utf8_lossy(&ed.raw_bytes).into_owned();
                                            ta.update(cx, |st, cx| st.set_value(s, window, cx));
                                        }
                                        HexEditSubMode::HexDump => {}
                                    }
                                }
                            }
                            FieldEditorMode::Image => {}
                            FieldEditorMode::Json => {
                                let s = String::from_utf8_lossy(&ed.raw_bytes).into_owned();
                                let formatted = pretty_json(&s).unwrap_or(s);
                                ta.update(cx, |st, cx| st.set_value(formatted, window, cx));
                            }
                            FieldEditorMode::Geometry => {
                                let probe = if std::str::from_utf8(&ed.raw_bytes).is_ok() {
                                    Value::String(
                                        String::from_utf8_lossy(&ed.raw_bytes).into_owned(),
                                    )
                                } else {
                                    Value::Bytes(ed.raw_bytes.clone())
                                };
                                let (wkt, srid, _) = extract_geometry_from_value(&probe);
                                ta.update(cx, |st, cx| st.set_value(wkt, window, cx));
                                if let Some(id) = srid {
                                    set_input_val(&ed.geom_srid, id.to_string(), window, cx);
                                }
                            }
                            FieldEditorMode::Text => {
                                let s = String::from_utf8_lossy(&ed.raw_bytes).into_owned();
                                ta.update(cx, |st, cx| st.set_value(s, window, cx));
                            }
                        }
                    }
                    Err(e) => {
                        ed.error = Some(tf(Msg::ReadFileFailed, &[("error", &e.to_string())]));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn export_field_editor_bytes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.sync_hex_buffer_from_textarea(cx) {
            if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                ed.error = Some(err);
            }
            cx.notify();
            return;
        }
        let (bytes, suggested_name) = match &self.modal {
            Some(ModalState::FieldEditor(ed)) => {
                let ext = detect_image_info(&ed.raw_bytes)
                    .map(|i| i.format.extension())
                    .unwrap_or("bin");
                let stem = crate::gui::runtime::sanitize_export_stem(&ed.column_name);
                (ed.raw_bytes.clone(), format!("{stem}.{ext}"))
            }
            _ => return,
        };
        let dir = self
            .last_export_dir
            .clone()
            .filter(|p| p.is_dir())
            .unwrap_or_else(default_export_dir);
        let receiver = cx.prompt_for_new_path(&dir, Some(&suggested_name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(picked))) = receiver.await else {
                return;
            };
            let file_name = picked
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();
            let byte_len = bytes.len();
            let parent = picked.parent().map(|p| p.to_path_buf());
            let write_res = tokio_rt()
                .spawn(async move { tokio::fs::write(&picked, &bytes).await })
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));

            this.update_in(cx, |this, _window, cx| {
                if let Some(p) = parent.filter(|p| p.is_dir()) {
                    this.last_export_dir = Some(p);
                }
                if let Some(ModalState::FieldEditor(ed)) = this.modal.as_mut() {
                    match write_res {
                        Ok(()) => {
                            ed.error = None;
                            ed.notice = Some(tf(
                                Msg::FileSavedNotice,
                                &[("size", &format_byte_size(byte_len)), ("name", &file_name)],
                            ));
                        }
                        Err(e) => {
                            ed.error = Some(tf(Msg::WriteFileFailed, &[("error", &e.to_string())]));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn clear_field_editor_binary(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() else {
            return;
        };
        ed.raw_bytes.clear();
        ed.image_cache = None;
        ed.error = None;
        ed.notice = None;
        let ta = ed.textarea.clone();
        ta.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        cx.notify();
    }

    pub(crate) fn copy_field_editor_hex(&mut self, cx: &mut Context<Self>) {
        let _ = self.sync_hex_buffer_from_textarea(cx);
        if let Some(ModalState::FieldEditor(ed)) = &self.modal {
            let hex_str = hex::encode_upper(&ed.raw_bytes);
            cx.write_to_clipboard(ClipboardItem::new_string(hex_str));
        }
    }

    pub(crate) fn copy_field_editor_base64(&mut self, cx: &mut Context<Self>) {
        let _ = self.sync_hex_buffer_from_textarea(cx);
        if let Some(ModalState::FieldEditor(ed)) = &self.modal {
            let b64 = encode_base64(&ed.raw_bytes);
            cx.write_to_clipboard(ClipboardItem::new_string(b64));
        }
    }

    pub(crate) fn set_field_editor_geom_format(
        &mut self,
        target: GeometryEditFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (current, ta) = match &self.modal {
            Some(ModalState::FieldEditor(ed)) => (ed.geom_format, ed.textarea.clone()),
            _ => return,
        };
        if current == target {
            return;
        }
        let raw = ta.read(cx).value().to_string();
        let converted = match (current, target) {
            (GeometryEditFormat::Wkt, GeometryEditFormat::GeoJson) => {
                if raw.trim().is_empty() {
                    Ok(String::new())
                } else {
                    parse_geometry_text(&raw).and_then(|(_, g)| {
                        serde_json::to_string_pretty(&geometry_to_geojson(&g))
                            .map_err(|e| e.to_string())
                    })
                }
            }
            (GeometryEditFormat::GeoJson, GeometryEditFormat::Wkt) => {
                if raw.trim().is_empty() {
                    Ok(String::new())
                } else {
                    geojson_to_geometry(&raw).map(|g| geometry_to_wkt(&g))
                }
            }
            _ => Ok(raw),
        };
        match converted {
            Ok(text) => {
                ta.update(cx, |s, cx| s.set_value(text, window, cx));
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.geom_format = target;
                    ed.error = None;
                }
            }
            Err(e) => {
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.error = Some(tf(Msg::GeometryInvalidStatus, &[("error", &e)]));
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_field_editor_geom_template(
        &mut self,
        wkt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() else {
            return;
        };
        ed.is_null = false;
        ed.error = None;
        let ta = ed.textarea.clone();
        let text = match ed.geom_format {
            GeometryEditFormat::Wkt => wkt.to_string(),
            GeometryEditFormat::GeoJson => parse_geometry_text(wkt)
                .ok()
                .and_then(|(_, g)| serde_json::to_string_pretty(&geometry_to_geojson(&g)).ok())
                .unwrap_or_else(|| wkt.to_string()),
        };
        ta.update(cx, |s, cx| s.set_value(text, window, cx));
        cx.notify();
    }

    pub(crate) fn set_field_editor_geom_srid(
        &mut self,
        srid: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inp = match &self.modal {
            Some(ModalState::FieldEditor(ed)) => ed.geom_srid.clone(),
            _ => return,
        };
        set_input_val(&inp, srid, window, cx);
        cx.notify();
    }

    pub(crate) fn commit_field_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // First validate & compute the CellWriteValue without discarding the modal on error.
        if let Err(err) = self.sync_hex_buffer_from_textarea(cx) {
            if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                ed.error = Some(err);
            }
            cx.notify();
            return;
        }

        let write_val_res: Result<CellWriteValue, String> = match &self.modal {
            Some(ModalState::FieldEditor(ed)) => {
                if ed.is_null {
                    Ok(CellWriteValue::Null)
                } else {
                    match ed.mode {
                        FieldEditorMode::Text => Ok(CellWriteValue::Scalar {
                            raw: ed.textarea.read(cx).value().to_string(),
                            column_type: ed.column_type.clone(),
                        }),
                        FieldEditorMode::Json => {
                            let raw = ed.textarea.read(cx).value().to_string();
                            let inspection = inspect_json(&raw);
                            if !inspection.valid {
                                Err(tf(
                                    Msg::JsonInvalidStatus,
                                    &[("error", inspection.error.as_deref().unwrap_or("invalid"))],
                                ))
                            } else {
                                Ok(CellWriteValue::Json {
                                    text: raw.trim().to_string(),
                                    column_type: ed.column_type.clone(),
                                })
                            }
                        }
                        FieldEditorMode::Hex => Ok(CellWriteValue::Bytes(ed.raw_bytes.clone())),
                        FieldEditorMode::Image => Ok(image_bytes_to_write_value(
                            &ed.raw_bytes,
                            ed.image_storage,
                            ed.column_type.clone(),
                        )),
                        FieldEditorMode::Geometry => {
                            let raw = ed.textarea.read(cx).value().to_string();
                            let srid_str = read_input_val(&ed.geom_srid, cx);
                            let srid_from_input = if srid_str.trim().is_empty() {
                                None
                            } else {
                                match srid_str.trim().parse::<u32>() {
                                    Ok(n) => Some(n),
                                    Err(_) => {
                                        return {
                                            if let Some(ModalState::FieldEditor(ed_mut)) =
                                                self.modal.as_mut()
                                            {
                                                ed_mut.error = Some(tf(
                                                    Msg::GeometryInvalidStatus,
                                                    &[("error", "Invalid SRID")],
                                                ));
                                            }
                                            cx.notify();
                                        };
                                    }
                                }
                            };
                            match ed.geom_format {
                                GeometryEditFormat::Wkt => match parse_geometry_text(&raw) {
                                    Ok((parsed_srid, _)) => {
                                        let wkt_body = raw
                                            .trim()
                                            .split_once(';')
                                            .filter(|(p, _)| {
                                                p.trim().to_ascii_uppercase().starts_with("SRID=")
                                            })
                                            .map(|(_, rest)| rest.trim().to_string())
                                            .unwrap_or_else(|| raw.trim().to_string());
                                        Ok(CellWriteValue::Geometry {
                                            wkt: wkt_body,
                                            srid: srid_from_input.or(parsed_srid),
                                            column_type: ed.column_type.clone(),
                                        })
                                    }
                                    Err(e) => Err(tf(Msg::GeometryInvalidStatus, &[("error", &e)])),
                                },
                                GeometryEditFormat::GeoJson => match geojson_to_geometry(&raw) {
                                    Ok(g) => Ok(CellWriteValue::Geometry {
                                        wkt: geometry_to_wkt(&g),
                                        srid: srid_from_input,
                                        column_type: ed.column_type.clone(),
                                    }),
                                    Err(e) => Err(tf(Msg::GeometryInvalidStatus, &[("error", &e)])),
                                },
                            }
                        }
                    }
                }
            }
            _ => return,
        };

        let write_val = match write_val_res {
            Ok(v) => v,
            Err(err) => {
                if let Some(ModalState::FieldEditor(ed)) = self.modal.as_mut() {
                    ed.error = Some(err);
                }
                cx.notify();
                return;
            }
        };

        let Some(ModalState::FieldEditor(mut editor)) = self.modal.take() else {
            return;
        };
        self._modal_subscriptions.clear();

        // If opened from RowEditor, apply back to that column and return to RowEditor.
        if let Some(mut parent_row) = editor.return_to_row.take() {
            let col_idx = editor.col;
            if let Some(field) = parent_row
                .fields
                .iter_mut()
                .find(|f| f.col_index == col_idx)
            {
                match &write_val {
                    CellWriteValue::Null => {
                        field.is_null = true;
                        field.rich_value = Some(CellWriteValue::Null);
                        field.modified = true;
                    }
                    CellWriteValue::Scalar { raw, .. } if !raw.contains('\n') => {
                        field.is_null = false;
                        field.rich_value = None;
                        set_input_val(&field.input, raw.clone(), window, cx);
                        field.modified = true;
                    }
                    other => {
                        field.is_null = false;
                        field.rich_value = Some(other.clone());
                        field.modified = true;
                    }
                }
                field.editor_mode = editor.mode;
            }
            parent_row.error = None;
            self.bind_row_editor_subscriptions(&parent_row, window, cx);
            self.modal = Some(ModalState::EditRow(parent_row));
            cx.notify();
            return;
        }

        self.update_cell_typed(editor.row, editor.col, write_val, window, cx);
    }

    // ─── Row Editor & Batch Row Editor Modal ───────────────────────────────

    fn bind_row_editor_subscriptions(
        &mut self,
        row_state: &RowEditorModalState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._modal_subscriptions.clear();
        let filter_sub = cx.subscribe_in(
            &row_state.filter_input,
            window,
            |_this, _, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                    cx.notify();
                }
            },
        );
        self.bind_modal_sub(filter_sub);
        let is_batch = row_state.row_indexes.len() > 1;
        for (idx, field) in row_state.fields.iter().enumerate() {
            let sub = cx.subscribe_in(
                &field.input,
                window,
                move |this, _, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                    if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                        if let Some(ModalState::EditRow(rs)) = this.modal.as_mut() {
                            rs.error = None;
                            if is_batch {
                                if let Some(f) = rs.fields.get_mut(idx) {
                                    f.modified = true;
                                }
                            }
                        }
                        cx.notify();
                    }
                },
            );
            self.bind_modal_sub(sub);
        }
    }

    pub(crate) fn open_edit_row_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((table, row_indexes, page_offset, col_specs)) =
            self.active_tab().session.as_ref().and_then(|s| {
                if !s.can_perform_on_selected(ObjectAction::EditData) {
                    return None;
                }
                let table = s.selected_table.clone()?;
                let mut rows = s.content_table.read(cx).delegate().selected_row_indexes();
                if rows.is_empty() {
                    if let Some((r, _)) = s.selected_cell {
                        rows.push(r);
                    }
                }
                if rows.is_empty() {
                    return None;
                }
                let is_single = rows.len() == 1;
                let single_row = rows[0];
                let specs: Vec<_> = s
                    .content_columns
                    .iter()
                    .enumerate()
                    .map(|(col_ix, col_name)| {
                        let meta = s.table_meta.as_ref().and_then(|m| {
                            m.columns
                                .iter()
                                .find(|c| c.name.eq_ignore_ascii_case(col_name))
                        });
                        let data_type = Self::column_type_for(s, col_ix).unwrap_or_default();
                        let pk = meta.map(|m| m.primary_key).unwrap_or(false);
                        let nullable = meta.map(|m| m.nullable).unwrap_or(true);
                        let auto_inc = meta.map(|m| m.auto_increment).unwrap_or(false);
                        let raw_val = if is_single {
                            Some(Self::raw_cell_value(s, single_row, col_ix, cx))
                        } else {
                            None
                        };
                        (
                            col_ix,
                            col_name.clone(),
                            data_type,
                            pk,
                            nullable,
                            auto_inc,
                            raw_val,
                        )
                    })
                    .collect();
                Some((table, rows, s.page_offset, specs))
            })
        else {
            self.set_session_status(t_str(Msg::SelectARowFirst), cx);
            return;
        };

        let is_batch = row_indexes.len() > 1;
        let filter_input = new_input(window, cx, "", t(Msg::FilterColumns), false);
        let mut fields = Vec::with_capacity(col_specs.len());

        for (col_index, name, data_type, primary_key, nullable, auto_increment, raw_val) in
            col_specs
        {
            let col_ty_opt = if data_type.is_empty() {
                None
            } else {
                Some(data_type.as_str())
            };
            let editor_mode = match &raw_val {
                Some(v) => detect_field_editor_mode(v, col_ty_opt),
                None => detect_field_editor_mode(&Value::Null, col_ty_opt),
            };
            let (original, initial_text, is_null, rich_value) = if let Some(val) = raw_val {
                let write_val = value_to_write_value(&val, col_ty_opt);
                let is_null = val.is_null();
                let use_rich = !is_null
                    && (editor_mode != FieldEditorMode::Text
                        || matches!(&write_val, CellWriteValue::Scalar { raw, .. } if raw.contains('\n')));
                let text = match &val {
                    Value::Null => String::new(),
                    Value::Bytes(_) => String::new(),
                    other if !use_rich => other.to_string(),
                    _ => String::new(),
                };
                let rich = if use_rich {
                    Some(write_val.clone())
                } else {
                    None
                };
                (Some(write_val), text, is_null, rich)
            } else {
                (None, String::new(), false, None)
            };

            let placeholder = if is_batch {
                if data_type.is_empty() {
                    t_str(Msg::FieldValue).to_string()
                } else {
                    data_type.clone()
                }
            } else if data_type.is_empty() {
                String::new()
            } else {
                data_type.clone()
            };
            let input = new_input(window, cx, initial_text.clone(), placeholder, false);
            fields.push(RowEditorField {
                col_index,
                name,
                data_type,
                primary_key,
                nullable,
                auto_increment,
                editor_mode,
                original,
                input,
                rich_value,
                is_null,
                modified: false,
                initial_input_text: initial_text,
                initial_is_null: is_null,
            });
        }

        let state = Box::new(RowEditorModalState {
            table,
            row_indexes,
            page_offset,
            filter_input,
            fields,
            show_sql_preview: false,
            error: None,
        });
        self.bind_row_editor_subscriptions(&state, window, cx);
        self.modal = Some(ModalState::EditRow(state));
        cx.notify();
    }

    pub(crate) fn row_editor_field_is_modified(
        field: &RowEditorField,
        is_batch: bool,
        cx: &App,
    ) -> bool {
        if is_batch {
            return field.modified;
        }
        if field.modified || field.is_null != field.initial_is_null {
            return true;
        }
        if field.rich_value.is_some() {
            return false;
        }
        read_input_val(&field.input, cx) != field.initial_input_text
    }

    pub(crate) fn row_editor_field_write_value(field: &RowEditorField, cx: &App) -> CellWriteValue {
        if field.is_null {
            return CellWriteValue::Null;
        }
        if let Some(rich) = &field.rich_value {
            return rich.clone();
        }
        let col_type = if field.data_type.is_empty() {
            None
        } else {
            Some(field.data_type.clone())
        };
        let raw = read_input_val(&field.input, cx);
        if col_type
            .as_deref()
            .is_some_and(|t| t.to_ascii_lowercase().contains("json"))
        {
            return CellWriteValue::Json {
                text: raw,
                column_type: col_type,
            };
        }
        if col_type
            .as_deref()
            .is_some_and(|t| is_geometry_column_type(&t.to_ascii_lowercase()))
        {
            return CellWriteValue::Geometry {
                wkt: raw,
                srid: None,
                column_type: col_type,
            };
        }
        CellWriteValue::Scalar {
            raw,
            column_type: col_type,
        }
    }

    pub(crate) fn open_field_editor_from_row(
        &mut self,
        field_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ModalState::EditRow(row_state)) = self.modal.take() else {
            return;
        };
        let Some(field) = row_state.fields.get(field_idx) else {
            self.modal = Some(ModalState::EditRow(row_state));
            return;
        };
        let col_index = field.col_index;
        let col_name = field.name.clone();
        let col_type = if field.data_type.is_empty() {
            None
        } else {
            Some(field.data_type.clone())
        };
        let forced_mode = Some(field.editor_mode);
        let row_ix = row_state.row_indexes.first().copied().unwrap_or(0);
        let current_val = if row_state.row_indexes.len() == 1 || field.modified {
            write_value_to_preview_value(&Self::row_editor_field_write_value(field, cx))
        } else {
            Value::Null
        };

        let editor = self.build_field_editor_state(
            row_ix,
            col_index,
            col_name,
            col_type,
            current_val,
            forced_mode,
            Some(row_state),
            window,
            cx,
        );
        self.modal = Some(ModalState::FieldEditor(Box::new(editor)));
        cx.notify();
    }

    pub(crate) fn revert_row_editor_field(
        &mut self,
        field_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inp_and_text = {
            let Some(ModalState::EditRow(row_state)) = self.modal.as_mut() else {
                return;
            };
            let Some(field) = row_state.fields.get_mut(field_idx) else {
                return;
            };
            field.modified = false;
            field.is_null = field.initial_is_null;
            if let Some(orig) = &field.original {
                let use_rich = !field.initial_is_null
                    && (field.editor_mode != FieldEditorMode::Text
                        || matches!(orig, CellWriteValue::Scalar { raw, .. } if raw.contains('\n')));
                field.rich_value = if use_rich { Some(orig.clone()) } else { None };
            } else {
                field.rich_value = None;
            }
            (field.input.clone(), field.initial_input_text.clone())
        };
        set_input_val(&inp_and_text.0, inp_and_text.1, window, cx);
        cx.notify();
    }

    pub(crate) fn build_row_editor_sql(
        session: &WorkspaceSession,
        row_state: &RowEditorModalState,
        cx: &App,
    ) -> Result<(Vec<String>, usize), String> {
        let is_batch = row_state.row_indexes.len() > 1;
        let assignments: Vec<(String, CellWriteValue)> = row_state
            .fields
            .iter()
            .filter(|f| Self::row_editor_field_is_modified(f, is_batch, cx))
            .map(|f| (f.name.clone(), Self::row_editor_field_write_value(f, cx)))
            .collect();

        if assignments.is_empty() {
            return Err(t_str(Msg::NoColumnsChanged).to_string());
        }

        // Validate JSON fields if inline edited.
        for (col_name, val) in &assignments {
            if let CellWriteValue::Json { text, .. } = val {
                let info = inspect_json(text);
                if !info.valid {
                    return Err(format!(
                        "{col_name}: {}",
                        tf(
                            Msg::JsonInvalidStatus,
                            &[("error", info.error.as_deref().unwrap_or("invalid"))]
                        )
                    ));
                }
            }
        }

        let dialect = session.conn.dialect();
        let db = session.object_schema().to_string();
        let mut statements = Vec::with_capacity(row_state.row_indexes.len());
        for &row_ix in &row_state.row_indexes {
            let (pks, all) = Self::row_value_keys(session, row_ix, cx);
            let sql =
                build_update_row_values(&dialect, &db, &row_state.table, &assignments, &pks, &all)?;
            statements.push(sql);
        }
        Ok((statements, assignments.len()))
    }

    pub(crate) fn commit_edit_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (build_res, conn, offset) = {
            let Some(session) = self.active_tab().session.as_ref() else {
                return;
            };
            let res = match &self.modal {
                Some(ModalState::EditRow(row_state)) => {
                    Self::build_row_editor_sql(session, row_state, cx)
                }
                _ => return,
            };
            (res, session.conn.clone(), session.page_offset)
        };

        let (statements, col_count) = match build_res {
            Ok(v) => v,
            Err(err) => {
                if let Some(ModalState::EditRow(rs)) = self.modal.as_mut() {
                    rs.error = Some(err);
                }
                cx.notify();
                return;
            }
        };

        let row_count = statements.len();
        self.modal = None;
        self._modal_subscriptions.clear();

        let tab_id = self.active_tab().id;
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading
                .begin(LoadingScope::Content, t_str(Msg::UpdatingRows));
        }
        cx.notify();

        let combined_sql = statements.join(";\n") + ";";
        let cancel = CancelToken::new();
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.active_cancel = Some(cancel.child());
        }
        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { run_sql_multi(&conn, &combined_sql, cancel).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Content);
                    s.active_cancel = None;
                    match res {
                        Ok(_) => {
                            s.status = if row_count == 1 {
                                tf(Msg::RowUpdatedColumns, &[("count", &col_count.to_string())])
                            } else {
                                tf(
                                    Msg::BatchRowsUpdated,
                                    &[
                                        ("rows", &row_count.to_string()),
                                        ("cols", &col_count.to_string()),
                                    ],
                                )
                            };
                            this.load_content_page(offset, window, cx);
                        }
                        Err(e) => s.status = tf(Msg::UpdateFailed, &[("error", &e.to_string())]),
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn copy_selected_cell(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let Some((row, col)) = s.selected_cell else {
            return;
        };
        if let Some(cell) = s.content_table.read(cx).delegate().cell(row, col) {
            cx.write_to_clipboard(ClipboardItem::new_string(cell.display.clone()));
            self.set_session_status(t_str(Msg::CopiedCellValue), cx);
        }
    }

    pub(crate) fn copy_selected_row_as_insert(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some((row, _)) = s.selected_cell else {
            self.set_session_status(t_str(Msg::SelectARowFirst), cx);
            return;
        };
        let (_, all) = Self::row_keys(s, row, cx);
        if let Ok(sql) =
            ace_sql::build_insert_typed(&s.conn.dialect(), s.object_schema(), &table, &all)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(format!("{sql};")));
            self.set_session_status(t_str(Msg::CopiedInsertStatement), cx);
        }
    }

    pub(crate) fn open_insert_row_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_edit_content() {
            return;
        }
        if !s.can_perform_on_selected(ObjectAction::EditData) {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let cols: Vec<(String, String, bool)> = if let Some(meta) = &s.table_meta {
            meta.columns
                .iter()
                .map(|c| {
                    let placeholder = if c.auto_increment {
                        t_str(Msg::AutoIncrementLeaveNull).to_string()
                    } else if let Some(d) = &c.default {
                        tf(Msg::DefaultValue, &[("value", d)])
                    } else {
                        c.full_type.clone()
                    };
                    let default_null = c.auto_increment || c.nullable;
                    (c.name.clone(), placeholder, default_null)
                })
                .collect()
        } else {
            s.content_columns
                .iter()
                .map(|c| (c.clone(), String::new(), false))
                .collect()
        };
        if cols.is_empty() {
            return;
        }
        let mut columns = Vec::new();
        let mut inputs = Vec::new();
        let mut null_flags = Vec::new();
        for (name, ph, def_null) in cols {
            columns.push(name);
            inputs.push(new_input(window, cx, "", ph, false));
            null_flags.push(def_null);
        }
        self.modal = Some(ModalState::InsertRow {
            table,
            columns,
            inputs,
            null_flags,
        });
        cx.notify();
    }

    pub(crate) fn commit_insert_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::InsertRow {
            table,
            columns,
            inputs,
            null_flags,
        }) = self.modal.take()
        else {
            return;
        };
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.supports_gui_mutations() {
            return;
        }
        let entries: Vec<(String, String, bool)> = columns
            .into_iter()
            .enumerate()
            .map(|(i, col)| {
                let is_null = null_flags.get(i).copied().unwrap_or(false);
                let val = if is_null {
                    String::new()
                } else {
                    read_input_val(&inputs[i], cx)
                };
                (col, val, is_null)
            })
            .collect();

        let sql = match ace_sql::build_insert_typed(
            &s.conn.dialect(),
            s.object_schema(),
            &table,
            &entries,
        ) {
            Ok(sql) => sql,
            Err(e) => {
                self.set_session_status(e, cx);
                return;
            }
        };
        self.exec_and_reload_content(sql, t_str(Msg::RowInserted), window, cx);
    }

    pub(crate) fn duplicate_selected_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_edit_content() {
            return;
        }
        if !s.can_perform_on_selected(ObjectAction::EditData) {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some((row, _)) = s.selected_cell else {
            self.set_session_status(t_str(Msg::SelectARowToDuplicate), cx);
            return;
        };
        let (_, all) = Self::row_keys(s, row, cx);
        let auto_inc_cols: Vec<String> = s
            .table_meta
            .as_ref()
            .map(|m| {
                m.columns
                    .iter()
                    .filter(|c| c.auto_increment)
                    .map(|c| c.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let entries: Vec<(String, String, bool)> = all
            .into_iter()
            .filter(|(c, _, _)| !auto_inc_cols.contains(c))
            .collect();
        match ace_sql::build_insert_typed(&s.conn.dialect(), s.object_schema(), &table, &entries) {
            Ok(sql) => self.exec_and_reload_content(sql, t_str(Msg::RowDuplicated), window, cx),
            Err(e) => self.set_session_status(e, cx),
        }
    }

    pub(crate) fn on_content_row_click(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = window.modifiers();
        let toggle = modifiers.secondary(cx);
        let range = modifiers.shift;
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.content_table.update(cx, |t, cx| {
                t.delegate_mut().apply_row_click(row, toggle, range);
                t.refresh(cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn on_content_right_click(
        &mut self,
        row: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.content_table.update(cx, |t, cx| {
                t.delegate_mut().select_row_if_not_selected(row);
                t.refresh(cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn select_all_content_rows(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if s.main_tab != MainViewTab::Content {
            return;
        }
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.content_table.update(cx, |t, cx| {
                t.delegate_mut().select_all_rows();
                t.refresh(cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn request_delete_content_rows(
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
        if !s.can_edit_content() {
            return;
        }
        if s.main_tab != MainViewTab::Content {
            return;
        }
        let mut rows = s.content_table.read(cx).delegate().selected_row_indexes();
        if rows.is_empty() {
            if let Some((row_ix, _)) = s.selected_cell {
                rows.push(row_ix);
            }
        }
        if rows.is_empty() {
            self.set_session_status(t_str(Msg::SelectARowFirst), cx);
            return;
        }
        self.try_prepare_content_delete(
            PendingQueryDelete {
                row_indexes: rows,
                target: RowDeleteTarget::Content,
            },
            window,
            cx,
        );
    }

    pub(crate) fn try_prepare_content_delete(
        &mut self,
        pending: PendingQueryDelete,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.can_perform_on_selected(ObjectAction::EditData) {
            self.set_session_status(t_str(Msg::UnsupportedObjectOperation), cx);
            return;
        }
        let Some(table) = s.selected_table.clone() else {
            return;
        };
        let Some(result) = s.content_raw.clone() else {
            self.show_query_edit_notice(
                t_str(Msg::CannotDeleteRows),
                t_str(Msg::QueryResultNoLongerAvailable).to_string(),
                cx,
            );
            return;
        };
        let dialect = s.conn.dialect();
        let current_db = s.object_schema().to_string();
        let object_is_view = Self::object_is_view(s, &current_db, &table);
        let meta = Self::query_edit_table_meta(s, &current_db, &table).cloned();
        let source_sql = {
            let db = if current_db.is_empty() {
                None
            } else {
                Some(current_db.as_str())
            };
            format!("SELECT * FROM {}", dialect.qualified_name(db, &table))
        };

        let request = QueryDeleteRequest {
            dialect: &dialect,
            current_database: &current_db,
            source_sql: Some(source_sql.as_str()),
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
                    target: RowDeleteTarget::Content,
                });
                cx.notify();
            }
            Err(QueryUpdateError::NeedTableMeta { database, table }) => {
                let db = if database.is_empty() {
                    current_db.clone()
                } else {
                    database
                };
                self.fetch_meta_then_prepare_delete(tab_id, db, table, pending, window, cx);
            }
            Err(err) => {
                self.show_query_edit_notice(t_str(Msg::CannotDeleteRows), err.to_string(), cx);
            }
        }
    }

    pub(crate) fn execute_content_row_delete(
        &mut self,
        sql: String,
        row_indexes: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        if !s.supports_gui_mutations() {
            return;
        }
        let conn = s.conn.clone();
        let offset = s.page_offset;
        let sql_clone = sql;
        let row_count = row_indexes.len();
        let cancel = CancelToken::new();
        if let Some(s) = self.active_tab_mut().session.as_mut() {
            s.loading
                .begin(LoadingScope::Content, t_str(Msg::DeletingRows));
            s.status = t_str(Msg::DeletingRows).to_string();
            s.active_cancel = Some(cancel.child());
        }
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let delete_res = tokio_rt()
                .spawn(async move { run_sql_multi(&conn, &sql_clone, cancel).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));

            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Content);
                    s.active_cancel = None;
                }
                match delete_res {
                    Ok(_) => {
                        if let Some(s) = this.session_by_tab_mut(tab_id) {
                            s.status = tf(Msg::RowsDeleted, &[("count", &row_count.to_string())]);
                        }
                        this.load_content_page(offset, window, cx);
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
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn exec_and_reload_content(
        &mut self,
        sql: String,
        ok_msg: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab().id;
        let Some(s) = self.active_tab_mut().session.as_mut() else {
            return;
        };
        let conn = s.conn.clone();
        let offset = s.page_offset;
        s.loading
            .begin(LoadingScope::Content, t_str(Msg::UpdatingRows));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = tokio_rt()
                .spawn(async move { exec_single_sql(&conn, &sql).await })
                .await
                .unwrap_or_else(|e| Err(ace_core::AceError::Query(e.to_string())));
            this.update_in(cx, |this, window, cx| {
                if let Some(s) = this.session_by_tab_mut(tab_id) {
                    s.loading.end(LoadingScope::Content);
                    match res {
                        Ok(_) => {
                            s.status = ok_msg.into();
                            this.load_content_page(offset, window, cx);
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

    // ─── DDL Actions (DB / Table / Column / Index / FK / Trigger) ──────────
}

pub(super) fn content_row_range(offset: usize, loaded: usize, total: Option<u64>) -> String {
    let Some(total) = total else {
        return if loaded == 0 {
            t_str(Msg::NoRows).to_string()
        } else {
            tf(
                Msg::RowsRange,
                &[
                    ("start", &(offset + 1).to_string()),
                    ("end", &(offset + loaded).to_string()),
                ],
            )
        };
    };
    if loaded == 0 {
        return tf(Msg::RowsOfTotalZero, &[("total", &total.to_string())]);
    }
    tf(
        Msg::RowsOfTotal,
        &[
            ("start", &(offset + 1).to_string()),
            ("end", &(offset + loaded).to_string()),
            ("total", &total.to_string()),
        ],
    )
}

pub(super) fn has_next_content_page(
    offset: usize,
    loaded: usize,
    page_size: usize,
    total: Option<u64>,
) -> bool {
    loaded > 0
        && total.map_or(loaded >= page_size, |total| {
            ((offset + loaded) as u64) < total
        })
}

#[cfg(test)]
mod content_paging_tests {
    use super::has_next_content_page;

    #[test]
    fn a_full_page_can_advance_before_the_total_is_known() {
        assert!(has_next_content_page(100, 100, 100, None));
        assert!(!has_next_content_page(100, 50, 100, None));
        assert!(!has_next_content_page(200, 0, 100, None));
        assert!(!has_next_content_page(100, 100, 100, Some(200)));
        assert!(has_next_content_page(100, 100, 100, Some(201)));
    }
}
