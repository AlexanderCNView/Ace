// Created by Codex on 2026-12-08

use crate::gui::ddl_form::SelectOption;
use crate::gui::design::{tokens, CONTROL_SIZE};
use crate::gui::modals::modal_shell;
use crate::gui::root::AceApp;
use crate::gui::runtime::tokio_rt;
use crate::gui::state::ModalState;
use crate::gui::theme::Palette;
use crate::i18n::{t, t_str, tf, Msg};
use ace_core::AceError;
use ace_driver::{CancelToken, Connection};
use ace_io::{import_csv_into, preview_csv, CsvFieldMapping, CsvImportOptions, CsvImportReport};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, IndexPath, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

type ColumnSelect = Entity<SelectState<SearchableVec<SelectOption>>>;

pub struct CsvImportDialog {
    id: Uuid,
    conn: Arc<dyn Connection>,
    tab: Uuid,
    namespace: String,
    table: String,
    path: PathBuf,
    loading: bool,
    cancel: Option<CancelToken>,
    fields: Vec<(String, ColumnSelect)>,
    subscriptions: Vec<Subscription>,
    sample: Vec<Vec<String>>,
    result: Option<CsvImportReport>,
    error: Option<String>,
}

impl CsvImportDialog {
    fn mappings(&self, cx: &App) -> Option<Vec<CsvFieldMapping>> {
        let mut targets = BTreeSet::new();
        let mut mappings = Vec::new();
        for (source_index, (source_name, select)) in self.fields.iter().enumerate() {
            let candidate = select.read(cx).selected_value();
            let Some(target) = candidate.filter(|value| !value.is_empty()) else {
                continue;
            };
            if !targets.insert(target.to_string()) {
                return None;
            }
            mappings.push(CsvFieldMapping {
                source_index,
                source_name: source_name.clone(),
                target_column: Some(target.to_string()),
                skip: false,
            });
        }
        (!mappings.is_empty()).then_some(mappings)
    }

    pub(crate) fn cancel_if_running(&self) -> bool {
        self.cancel.as_ref().is_some_and(|token| {
            token.cancel();
            true
        })
    }
}

impl AceApp {
    pub(crate) fn open_csv_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab().id;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t(Msg::ImportCsvFile)),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.pop() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.active_tab().id == tab {
                    this.open_csv_import_path(path, window, cx);
                }
            });
        })
        .detach();
    }

    fn open_csv_import_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab().id;
        let Some(session) = self.active_tab().session.as_ref() else {
            return;
        };
        let Some(table) = session.selected_table.clone() else {
            return;
        };
        let conn = session.raw_conn.clone();
        let namespace = session.object_schema().to_owned();
        let id = Uuid::new_v4();
        self.modal = Some(ModalState::ImportCsv(Box::new(CsvImportDialog {
            id,
            tab,
            namespace: namespace.clone(),
            table: table.clone(),
            conn: conn.clone(),
            path: path.clone(),
            loading: true,
            cancel: None,
            fields: Vec::new(),
            subscriptions: Vec::new(),
            sample: Vec::new(),
            result: None,
            error: None,
        })));
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let preview = tokio_rt()
                .spawn(async move {
                    let meta = conn.table_meta(&namespace, &table).await?;
                    let columns = meta
                        .columns
                        .into_iter()
                        .filter(|column| {
                            !column.extra.as_deref().is_some_and(|extra| {
                                extra.contains("VIRTUAL GENERATED")
                                    || extra.contains("STORED GENERATED")
                            })
                        })
                        .map(|column| column.name)
                        .collect::<Vec<_>>();
                    let (headers, rows) =
                        tokio::task::spawn_blocking(move || preview_csv(&path, b',', true, 4))
                            .await
                            .map_err(|error| AceError::Io(error.to_string()))??;
                    Ok::<_, AceError>((columns, headers, rows))
                })
                .await
                .unwrap_or_else(|error| Err(AceError::Io(error.to_string())));
            view.update_in(cx, |view, window, cx| {
                let Some(ModalState::ImportCsv(dialog)) = view.modal.as_mut() else {
                    return;
                };
                if dialog.id != id {
                    return;
                }
                dialog.loading = false;
                match preview {
                    Ok((columns, headers, rows)) => {
                        let choices = std::iter::once(SelectOption::new("", t(Msg::CsvSkipColumn)))
                            .chain(
                                columns
                                    .iter()
                                    .map(|name| SelectOption::new(name.clone(), name.clone())),
                            )
                            .collect::<Vec<_>>();
                        let mut mapped = BTreeSet::new();
                        dialog.fields = headers
                            .into_iter()
                            .map(|name| {
                                let index = columns
                                    .iter()
                                    .position(|column| column == &name)
                                    .filter(|index| mapped.insert(*index))
                                    .map_or(0, |index| index + 1);
                                let options = SearchableVec::new(choices.clone());
                                let select = cx.new(|cx| {
                                    SelectState::new(
                                        options,
                                        Some(IndexPath::new(index)),
                                        window,
                                        cx,
                                    )
                                });
                                dialog.subscriptions.push(cx.subscribe(
                                    &select,
                                    |_, _, _: &SelectEvent<SearchableVec<SelectOption>>, cx| {
                                        cx.notify()
                                    },
                                ));
                                (name, select)
                            })
                            .collect();
                        dialog.sample = rows;
                    }
                    Err(error) => dialog.error = Some(error.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn commit_csv_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ModalState::ImportCsv(dialog)) = self.modal.as_mut() else {
            return;
        };
        if dialog.loading || dialog.cancel.is_some() || dialog.result.is_some() {
            return;
        }
        let Some(mappings) = dialog.mappings(cx) else {
            return;
        };
        let target = dialog.conn.clone();
        let path = dialog.path.clone();
        let namespace = dialog.namespace.clone();
        let id = dialog.id;
        let tab = dialog.tab;
        let options = CsvImportOptions {
            table_name: dialog.table.clone(),
            mappings,
            ..Default::default()
        };
        let cancel = CancelToken::new();
        dialog.cancel = Some(cancel.clone());
        dialog.error = None;
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = tokio_rt()
                .spawn(async move {
                    import_csv_into(target.as_ref(), &namespace, &path, &options, cancel).await
                })
                .await
                .unwrap_or_else(|error| Err(AceError::Io(error.to_string())));
            view.update_in(cx, |view, window, cx| {
                let Some(ModalState::ImportCsv(dialog)) = view.modal.as_mut() else {
                    return;
                };
                if dialog.id != id {
                    return;
                }
                dialog.cancel = None;
                dialog.loading = false;
                match result {
                    Ok(report) => {
                        let changed = report.inserted > 0 || report.interrupted_line.is_some();
                        let table = dialog.table.clone();
                        dialog.result = Some(report);
                        if changed
                            && view.session_by_tab_mut(tab).is_some_and(|session| {
                                session.selected_table.as_deref() == Some(&table)
                            })
                        {
                            view.select_table_kind_in(
                                tab,
                                table,
                                Some(ace_driver::meta::ObjectKind::Table),
                                window,
                                cx,
                            );
                        }
                    }
                    Err(AceError::Cancelled) => {
                        dialog.error = Some(t_str(Msg::CsvImportCancelled).to_owned())
                    }
                    Err(error) => dialog.error = Some(error.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn render_csv_import(
        &self,
        dialog: &CsvImportDialog,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let space = tokens().space;
        let busy = dialog.loading || dialog.cancel.is_some();
        let file = dialog
            .path
            .file_name()
            .unwrap_or(dialog.path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let mut body = v_flex().gap(space.md).child(
            div()
                .text_sm()
                .truncate()
                .child(format!("{} → {}.{}", file, dialog.namespace, dialog.table)),
        );
        if let Some(result) = &dialog.result {
            if result.cancelled {
                body = body.child(div().text_sm().child(t(Msg::CsvImportCancelled)));
            }
            body = body.child(div().text_sm().child(tf(
                Msg::CsvImportSummary,
                &[
                    ("inserted", &result.inserted.to_string()),
                    ("failed", &result.failed.to_string()),
                ],
            )));
            if let Some(line) = result.interrupted_line {
                body = body.child(div().text_xs().text_color(p.danger).child(tf(
                    Msg::CsvImportUnconfirmedRow,
                    &[("line", &line.to_string())],
                )));
            }
            if let Some(error) = &result.terminal_error {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(p.danger)
                        .child(tf(Msg::ImportFailed, &[("error", error)])),
                );
            }
            if !result.errors.is_empty() {
                body = body.child(
                    div()
                        .id("csv-import-errors")
                        .max_h(px(240.))
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .gap(space.xs)
                                .text_xs()
                                .text_color(p.danger)
                                .children(result.errors.iter().map(|error| {
                                    div().child(tf(
                                        Msg::CsvImportRowError,
                                        &[
                                            ("line", &error.line.to_string()),
                                            ("error", &error.error),
                                        ],
                                    ))
                                })),
                        ),
                );
            }
        } else if !dialog.fields.is_empty() {
            let headings = [Msg::CsvSourceColumn, Msg::CsvSample, Msg::CsvTargetColumn];
            body = body
                .child(
                    h_flex()
                        .gap(space.sm)
                        .text_xs()
                        .text_color(p.text_secondary)
                        .children(headings.map(|label| div().flex_1().child(t(label)))),
                )
                .child(
                    div()
                        .id("csv-import-columns")
                        .max_h(px(300.))
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .gap(space.xs)
                                .children(dialog.fields.iter().enumerate().map(
                                    |(index, (name, select))| {
                                        let sample = dialog
                                            .sample
                                            .iter()
                                            .filter_map(|row| row.get(index))
                                            .take(3)
                                            .map(String::as_str)
                                            .collect::<Vec<_>>()
                                            .join(" · ");
                                        h_flex()
                                            .items_center()
                                            .gap(space.sm)
                                            .text_xs()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_color(p.text_secondary)
                                                    .child(sample),
                                            )
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    Select::new(select)
                                                        .with_size(CONTROL_SIZE)
                                                        .w_full()
                                                        .disabled(busy)
                                                        .accessibility_label(name.clone()),
                                                ),
                                            )
                                    },
                                )),
                        ),
                );
        }
        if busy {
            body = body.child(crate::gui::loading::loading_inline(
                t(if dialog.loading {
                    Msg::CsvReading
                } else {
                    Msg::Importing
                }),
                p,
            ));
        }
        if let Some(error) = &dialog.error {
            body = body.child(div().text_xs().text_color(p.danger).child(error.clone()));
        }
        modal_shell(
            t(Msg::ImportCsvFile),
            px(610.),
            p,
            cx,
            body.into_any_element(),
            h_flex()
                .w_full()
                .justify_end()
                .gap(space.sm)
                .child(
                    Button::new("csv-import-close")
                        .outline()
                        .with_size(CONTROL_SIZE)
                        .label(t(if dialog.cancel.is_some() {
                            Msg::Cancel
                        } else {
                            Msg::Close
                        }))
                        .on_click(cx.listener(|view, _, _, cx| view.close_modal(cx))),
                )
                .when(dialog.result.is_none(), |row| {
                    row.child(
                        Button::new("csv-import-run")
                            .primary()
                            .with_size(CONTROL_SIZE)
                            .disabled(busy || dialog.mappings(cx).is_none())
                            .label(t(Msg::Import))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.commit_csv_import(window, cx)
                            })),
                    )
                })
                .into_any_element(),
        )
        .into_any_element()
    }
}
