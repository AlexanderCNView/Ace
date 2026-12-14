//! Reusable virtualized Sequel-Ace-style DataTable delegate built on gpui-component DataTable.

use crate::gui::design::CONTROL_SIZE;
use crate::gui::theme::Palette;
use crate::i18n::{t, tf, Msg};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{h_flex, ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::BTreeSet;
use std::rc::Rc;

#[derive(Debug, Clone)]
pub struct GridCell {
    pub display: String,
    pub is_null: bool,
    pub is_numeric: bool,
}

impl GridCell {
    pub fn from_value(v: &ace_core::Value) -> Self {
        match v {
            ace_core::Value::Null => Self {
                display: "NULL".into(),
                is_null: true,
                is_numeric: false,
            },
            ace_core::Value::I64(_) | ace_core::Value::U64(_) | ace_core::Value::F64(_) => Self {
                display: v.to_string(),
                is_null: false,
                is_numeric: true,
            },
            _ => Self {
                display: v.to_string(),
                is_null: false,
                is_numeric: false,
            },
        }
    }

    pub fn text(s: impl Into<String>) -> Self {
        let s = s.into();
        let is_null = s == "NULL";
        Self {
            display: s,
            is_null,
            is_numeric: false,
        }
    }
}

pub type SortHandler = Rc<dyn Fn(String, ColumnSort, &mut Window, &mut App)>;
pub type CellDoubleClickHandler = Rc<dyn Fn(usize, usize, &mut Window, &mut App)>;
pub type QueryGridActionHandler = Rc<dyn Fn(QueryGridAction, &mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryGridAction {
    SelectAll,
    DeleteSelected,
    EditSelectedRows,
}

pub struct AceGridDelegate {
    columns: Vec<Column>,
    rows: Vec<Vec<GridCell>>,
    sortable: bool,
    empty_label: SharedString,
    on_sort: Option<SortHandler>,
    on_cell_click: Option<CellDoubleClickHandler>,
    on_cell_double_click: Option<CellDoubleClickHandler>,
    on_grid_action: Option<QueryGridActionHandler>,
    can_delete_rows: bool,
    loading: bool,
    editing_cell: Option<(usize, usize)>,
    edit_input: Option<Entity<InputState>>,
    multi_select: bool,
    allow_row_edit: bool,
    selected_rows: BTreeSet<usize>,
    selection_anchor: Option<usize>,
}

impl AceGridDelegate {
    pub fn new(empty_label: impl Into<SharedString>, sortable: bool) -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
            sortable,
            empty_label: empty_label.into(),
            on_sort: None,
            on_cell_click: None,
            on_cell_double_click: None,
            on_grid_action: None,
            can_delete_rows: false,
            loading: false,
            editing_cell: None,
            edit_input: None,
            multi_select: false,
            allow_row_edit: false,
            selected_rows: BTreeSet::new(),
            selection_anchor: None,
        }
    }

    pub fn set_on_sort(&mut self, handler: SortHandler) {
        self.on_sort = Some(handler);
    }

    pub fn with_row_multi_select(mut self) -> Self {
        self.multi_select = true;
        self
    }

    pub fn set_allow_row_edit(&mut self, allow: bool) {
        self.allow_row_edit = allow;
    }

    pub fn set_on_cell_click(&mut self, handler: CellDoubleClickHandler) {
        self.on_cell_click = Some(handler);
    }

    pub fn set_on_cell_double_click(&mut self, handler: CellDoubleClickHandler) {
        self.on_cell_double_click = Some(handler);
    }

    pub fn set_on_grid_action(&mut self, handler: QueryGridActionHandler, can_delete_rows: bool) {
        self.on_grid_action = Some(handler);
        self.can_delete_rows = can_delete_rows;
    }

    pub fn set_empty_label(&mut self, empty_label: impl Into<SharedString>) {
        self.empty_label = empty_label.into();
    }

    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    pub fn set_data(
        &mut self,
        headers: Vec<String>,
        rows: Vec<Vec<GridCell>>,
        sort_col: Option<&str>,
        sort_desc: bool,
    ) {
        let col_count = headers.len();
        let mut widths: Vec<f32> = headers
            .iter()
            .map(|h| ((h.chars().count() as f32) * 8.2 + 34.0).clamp(72.0, 260.0))
            .collect();

        for row in rows.iter().take(60) {
            for (ci, cell) in row.iter().enumerate() {
                if ci < col_count {
                    let first_line_len = cell
                        .display
                        .lines()
                        .next()
                        .map(|l| l.chars().count())
                        .unwrap_or(0);
                    let w = (first_line_len as f32 * 7.6 + 24.0).clamp(64.0, 320.0);
                    if w > widths[ci] {
                        widths[ci] = w;
                    }
                }
            }
        }

        self.clear_row_selection();
        self.columns = headers
            .into_iter()
            .enumerate()
            .map(|(idx, name)| {
                let mut col = Column::new(name.clone(), name.clone())
                    .width(px(widths[idx]))
                    .min_width(px(50.))
                    .max_width(px(640.));
                if self.sortable {
                    let sort = match sort_col {
                        Some(sc) if sc == name => {
                            if sort_desc {
                                ColumnSort::Descending
                            } else {
                                ColumnSort::Ascending
                            }
                        }
                        _ => ColumnSort::Default,
                    };
                    col = col.sort(sort);
                }
                col
            })
            .collect();

        self.rows = rows;
    }

    pub fn set_string_data(&mut self, headers: Vec<String>, rows: Vec<Vec<String>>) {
        let cells = rows
            .into_iter()
            .map(|r| r.into_iter().map(GridCell::text).collect())
            .collect();
        self.set_data(headers, cells, None, false);
    }

    pub fn cell(&self, row: usize, col: usize) -> Option<&GridCell> {
        self.rows.get(row).and_then(|r| r.get(col))
    }

    pub fn row(&self, row: usize) -> Option<&[GridCell]> {
        self.rows.get(row).map(|r| r.as_slice())
    }

    pub fn column_names(&self) -> Vec<String> {
        self.columns.iter().map(|c| c.name.to_string()).collect()
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn clear(&mut self) {
        self.columns.clear();
        self.rows.clear();
        self.clear_row_selection();
        self.clear_editing();
    }

    pub fn selected_row_indexes(&self) -> Vec<usize> {
        self.selected_rows.iter().copied().collect()
    }

    pub fn selected_row_count(&self) -> usize {
        self.selected_rows.len()
    }

    pub fn is_row_selected(&self, row: usize) -> bool {
        self.selected_rows.contains(&row)
    }

    pub fn clear_row_selection(&mut self) {
        self.selected_rows.clear();
        self.selection_anchor = None;
    }

    pub fn select_all_rows(&mut self) {
        if !self.multi_select {
            return;
        }
        self.selected_rows = (0..self.rows.len()).collect();
        self.selection_anchor = self.selected_rows.iter().next().copied();
    }

    pub fn apply_row_click(&mut self, row: usize, toggle: bool, range: bool) {
        if !self.multi_select || row >= self.rows.len() {
            return;
        }
        if range {
            let anchor = self.selection_anchor.unwrap_or(row);
            let (start, end) = if anchor <= row {
                (anchor, row)
            } else {
                (row, anchor)
            };
            if !toggle {
                self.selected_rows.clear();
            }
            for i in start..=end {
                if i < self.rows.len() {
                    self.selected_rows.insert(i);
                }
            }
        } else if toggle {
            if !self.selected_rows.remove(&row) {
                self.selected_rows.insert(row);
            }
            self.selection_anchor = Some(row);
        } else {
            self.selected_rows.clear();
            self.selected_rows.insert(row);
            self.selection_anchor = Some(row);
        }
    }

    pub fn select_row_if_not_selected(&mut self, row: usize) {
        if !self.multi_select || row >= self.rows.len() {
            return;
        }
        if !self.selected_rows.contains(&row) {
            self.selected_rows.clear();
            self.selected_rows.insert(row);
            self.selection_anchor = Some(row);
        }
    }

    pub fn set_editing(&mut self, cell: Option<(usize, usize)>, input: Option<Entity<InputState>>) {
        self.editing_cell = cell;
        self.edit_input = input;
    }

    pub fn clear_editing(&mut self) {
        self.editing_cell = None;
        self.edit_input = None;
    }

    pub fn cell_mut(&mut self, row: usize, col: usize) -> Option<&mut GridCell> {
        self.rows.get_mut(row).and_then(|r| r.get_mut(col))
    }

    pub fn set_cell(&mut self, row: usize, col: usize, cell: GridCell) -> bool {
        if let Some(target) = self.cell_mut(row, col) {
            *target = cell;
            true
        } else {
            false
        }
    }
}

impl TableDelegate for AceGridDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        self.columns.get(col_ix).cloned().unwrap_or_default()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if let Some(col) = self.columns.get(col_ix) {
            let col_name = col.name.to_string();
            for (i, c) in self.columns.iter_mut().enumerate() {
                if i == col_ix {
                    c.sort = Some(sort);
                } else if c.sort.is_some() {
                    c.sort = Some(ColumnSort::Default);
                }
            }
            if let Some(cb) = self.on_sort.clone() {
                cb(col_name, sort, window, cx);
            }
        }
    }

    fn fit_column(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        let header_len = self
            .columns
            .get(col_ix)
            .map(|c| c.name.chars().count())
            .unwrap_or(4);
        let mut max_chars = header_len;
        for row in self.rows.iter().take(200) {
            if let Some(cell) = row.get(col_ix) {
                let len = cell
                    .display
                    .lines()
                    .next()
                    .map(|l| l.chars().count())
                    .unwrap_or(0);
                if len > max_chars {
                    max_chars = len;
                }
            }
        }
        Some(px((max_chars as f32 * 8.0 + 36.0).clamp(64.0, 560.0)))
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let p = Palette::for_app(cx);
        div()
            .id(("row", row_ix))
            .when(self.multi_select && self.is_row_selected(row_ix), |el| {
                el.bg(p.selected_bg)
            })
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(handler) = self.on_grid_action.clone() else {
            return menu;
        };
        self.select_row_if_not_selected(row_ix);
        cx.notify();
        let selected_count = self.selected_rows.len();
        let can_delete = selected_count > 0;
        let menu = if self.allow_row_edit && can_delete {
            let edit = handler.clone();
            let edit_label: SharedString = if selected_count > 1 {
                tf(
                    Msg::BatchEditRowsEllipsis,
                    &[("count", &selected_count.to_string())],
                )
                .into()
            } else {
                t(Msg::EditRowEllipsis)
            };
            menu.item(PopupMenuItem::new(edit_label).on_click(move |_, window, cx| {
                edit(QueryGridAction::EditSelectedRows, window, cx);
            }))
        } else {
            menu
        };
        let select_all = handler.clone();
        let delete = handler;
        menu.item(
            PopupMenuItem::new(t(Msg::SelectAll)).on_click(move |_, window, cx| {
                select_all(QueryGridAction::SelectAll, window, cx);
            }),
        )
        .item(
            PopupMenuItem::new(t(Msg::Delete))
                .disabled(!can_delete)
                .on_click(move |_, window, cx| {
                    delete(QueryGridAction::DeleteSelected, window, cx);
                }),
        )
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let p = Palette::for_app(cx);
        let name = self
            .columns
            .get(col_ix)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        div()
            .w_full()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.text_secondary)
            .child(name)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let p = Palette::for_app(cx);
        if self.editing_cell == Some((row_ix, col_ix)) {
            if let Some(input) = self.edit_input.clone() {
                return div()
                    .w_full()
                    .child(Input::new(&input).with_size(CONTROL_SIZE))
                    .into_any_element();
            }
        }

        let cell = self.rows.get(row_ix).and_then(|r| r.get(col_ix));
        let (text, is_null, is_numeric) = match cell {
            Some(c) => {
                let preview = single_line_preview(&c.display, 140);
                (preview, c.is_null, c.is_numeric)
            }
            None => (String::new(), false, false),
        };

        let on_click = self.on_cell_click.clone();
        let on_double_click = self.on_cell_double_click.clone();
        div()
            .id(SharedString::from(format!("qcell-{row_ix}-{col_ix}")))
            .w_full()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_xs()
            .when(is_null, |el| el.italic().text_color(p.null_fg))
            .when(!is_null, |el| el.text_color(p.text))
            .when(is_numeric, |el| el.text_right())
            .child(text)
            .when(on_click.is_some() || on_double_click.is_some(), |el| {
                el.on_click(move |e, window, cx| {
                    if e.click_count() >= 2 {
                        if let Some(handler) = on_double_click.as_ref() {
                            handler(row_ix, col_ix, window, cx);
                        }
                    } else if let Some(handler) = on_click.as_ref() {
                        handler(row_ix, col_ix, window, cx);
                    }
                })
            })
            .into_any_element()
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _cx: &App) -> Option<SharedString> {
        self.rows
            .get(row_ix)
            .and_then(|r| r.get(col_ix))
            .map(|c| SharedString::from(c.display.clone()))
    }

    fn render_empty(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        h_flex()
            .size_full()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(self.empty_label.clone())
    }

    fn loading(&self, _cx: &App) -> bool {
        self.loading
    }
}

fn single_line_preview(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max + 4));
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max {
            out.push('…');
            break;
        }
        match ch {
            '\n' => out.push_str("↵ "),
            '\r' => {}
            '\t' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}
