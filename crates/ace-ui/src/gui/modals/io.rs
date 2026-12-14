//! Export, import, and favorites plist sheets.

use crate::gui::design::CONTROL_SIZE;
use crate::gui::loading::loading_inline;
use crate::gui::modals::{modal_row, modal_shell};
use crate::gui::root::AceApp;
use crate::gui::state::ModalState;
use crate::gui::theme::Palette;
use crate::i18n::{t, tf, Msg};
use ace_io::ExportFormat;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::Selectable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::input::Input;
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl AceApp {
    pub(crate) fn render_io_modals(
        &self,
        modal: &ModalState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        Some(match modal {
            ModalState::Export {
                source_label,
                result,
                path,
                format,
                status,
                export_entire_table,
                entire_table,
                job,
                progress,
                ..
            } => {
                let fmt_val = *format;
                let running = job.is_some();
                let cancelling = job.as_ref().is_some_and(|job| job.cancel.is_cancelled());
                let entire = *export_entire_table;
                let can_entire = entire_table.is_some();
                let filtered = entire_table
                    .as_ref()
                    .is_some_and(|spec| spec.where_clause.is_some());
                let count_s;
                let title = if entire {
                    if let Some(spec) = entire_table.as_ref() {
                        if let Some(count) = spec.total_count {
                            count_s = count.to_string();
                            tf(
                                Msg::ExportTitle,
                                &[("source", &spec.table), ("count", &count_s)],
                            )
                        } else {
                            tf(Msg::ExportEntireTableTitle, &[("source", &spec.table)])
                        }
                    } else {
                        count_s = result.rows.len().to_string();
                        tf(
                            Msg::ExportTitle,
                            &[("source", source_label), ("count", &count_s)],
                        )
                    }
                } else {
                    count_s = result.rows.len().to_string();
                    tf(
                        Msg::ExportTitle,
                        &[("source", source_label), ("count", &count_s)],
                    )
                };
                let can_run = entire || result.is_result_set() || !result.rows.is_empty();
                modal_shell(
                    title,
                    px(490.),
                    p,
                    cx,
                    v_flex()
                        .gap(px(10.))
                        .child(modal_row(
                            t(Msg::Format),
                            h_flex().gap(px(4.)).children(
                                [
                                    (ExportFormat::Sql, "SQL"),
                                    (ExportFormat::Csv, "CSV"),
                                    (ExportFormat::Json, "JSON"),
                                    (ExportFormat::Xml, "XML"),
                                    (ExportFormat::Html, "HTML"),
                                ]
                                .into_iter()
                                .map(|(f, lbl)| {
                                    let selected = fmt_val == f;
                                    let button =
                                        Button::new(SharedString::from(format!("exp-fmt-{lbl}")))
                                            .with_size(CONTROL_SIZE)
                                            .selected(selected)
                                            .toggled(selected)
                                            .label(lbl)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.set_export_format(f, window, cx);
                                            }));
                                    if selected {
                                        button.primary()
                                    } else {
                                        button.outline()
                                    }
                                }),
                            ),
                            p,
                        ))
                        .when(can_entire, |el| {
                            el.child(
                                div().pl(px(108.)).child(
                                    Checkbox::new("exp-entire")
                                        .with_size(CONTROL_SIZE)
                                        .label(t(Msg::ExportEntireTable))
                                        .checked(entire)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.set_export_entire_table(*checked, cx);
                                        })),
                                ),
                            )
                            .when(filtered, |el| {
                                el.child(
                                    div()
                                        .pl(px(108.))
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .child(t(Msg::IncludesContentFilter)),
                                )
                            })
                        })
                        .child(modal_row(
                            t(Msg::OutputPath),
                            h_flex()
                                .w_full()
                                .gap(px(6.))
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(path).with_size(CONTROL_SIZE)),
                                )
                                .child(
                                    Button::new("exp-browse")
                                        .outline()
                                        .with_size(CONTROL_SIZE)
                                        .icon(Icon::new(Lucide::FolderOpen).size(px(13.)))
                                        .label(t(Msg::Browse))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.browse_export_path(window, cx);
                                        })),
                                ),
                            p,
                        ))
                        .when(running, |el| {
                            let done = progress.as_ref().map(|pr| pr.done).unwrap_or(0);
                            let total = progress.as_ref().and_then(|pr| pr.total);
                            let determinate = total.is_some_and(|n| n > 0);
                            let pct = if let Some(n) = total.filter(|n| *n > 0) {
                                (done as f32 / n as f32) * 100.0
                            } else {
                                0.0
                            };
                            let phase_label = if cancelling {
                                t(Msg::ExportCancelling)
                            } else {
                                t(Msg::Exporting)
                            };
                            let done_s = done.to_string();
                            let count_label = if let Some(n) = total {
                                tf(
                                    Msg::ExportProgressOf,
                                    &[("done", &done_s), ("total", &n.to_string())],
                                )
                            } else {
                                tf(Msg::ExportProgressDone, &[("done", &done_s)])
                            };
                            el.child(
                                v_flex()
                                    .pl(px(108.))
                                    .gap(px(6.))
                                    .child(
                                        Progress::new("exp-progress")
                                            .with_size(CONTROL_SIZE)
                                            .value(pct)
                                            .loading(!determinate)
                                            .accessibility_label(phase_label.clone())
                                            .w_full(),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .justify_between()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(p.text_secondary)
                                                    .child(phase_label),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(p.text_secondary)
                                                    .child(count_label),
                                            ),
                                    ),
                            )
                        })
                        .when_some(status.clone(), |el, msg| {
                            el.child(
                                div()
                                    .pl(px(108.))
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .child(msg),
                            )
                        })
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("exp-close")
                                .outline()
                                .small()
                                .label(t(if running { Msg::Cancel } else { Msg::Close }))
                                .disabled(cancelling)
                                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                        )
                        .child(
                            Button::new("exp-run")
                                .primary()
                                .small()
                                .loading(running)
                                .disabled(running || !can_run)
                                .label(t(Msg::Export))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_export(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }

            ModalState::ImportCsv(dialog) => self.render_csv_import(dialog, p, cx),
            ModalState::ImportSql {
                path,
                running,
                status,
            } => modal_shell(
                t(Msg::ImportSqlFile),
                px(470.),
                p,
                cx,
                v_flex()
                    .gap(px(8.))
                    .child(modal_row(
                        t(Msg::SqlFilePath),
                        h_flex()
                            .w_full()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(path).with_size(CONTROL_SIZE)),
                            )
                            .child(
                                Button::new("imp-browse")
                                    .outline()
                                    .with_size(CONTROL_SIZE)
                                    .icon(Icon::new(Lucide::FolderOpen).size(px(13.)))
                                    .label(t(Msg::Browse))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.browse_import_path(window, cx);
                                    })),
                            ),
                        p,
                    ))
                    .when(*running, |el| {
                        el.child(
                            div()
                                .pl(px(108.))
                                .child(loading_inline(t(Msg::ImportingSqlFile), p)),
                        )
                    })
                    .when_some(status.clone(), |el, msg| {
                        el.child(
                            div()
                                .pl(px(108.))
                                .text_xs()
                                .text_color(p.text_secondary)
                                .child(msg),
                        )
                    })
                    .into_any_element(),
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(8.))
                    .when(self.active_tab().session.as_ref().is_some_and(|session| {
                        session.selected_table.is_some()
                    }), |row| {
                        row.child(Button::new("imp-csv").ghost().with_size(CONTROL_SIZE)
                            .label(t(Msg::ImportCsvFile)).disabled(*running)
                            .on_click(cx.listener(|this, _, window, cx| this.open_csv_import(window, cx))))
                    })
                    .child(
                        Button::new("imp-close")
                            .outline()
                            .small()
                            .label(t(Msg::Close))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        Button::new("imp-run")
                            .primary()
                            .small()
                            .loading(*running)
                            .label(t(Msg::Import))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit_import_sql(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),

            ModalState::FavoritesPlist { path, status } => modal_shell(
                t(Msg::SequelAceFavoritesPlist),
                px(480.),
                p,
                cx,
                v_flex()
                    .gap(px(8.))
                    .child(modal_row(
                        t(Msg::PlistPath),
                        Input::new(path).with_size(CONTROL_SIZE),
                        p,
                    ))
                    .when_some(status.clone(), |el, msg| {
                        el.child(
                            div()
                                .pl(px(108.))
                                .text_xs()
                                .text_color(p.text_secondary)
                                .child(msg),
                        )
                    })
                    .into_any_element(),
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("pl-close")
                            .outline()
                            .small()
                            .label(t(Msg::Close))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        Button::new("pl-export")
                            .outline()
                            .small()
                            .label(t(Msg::ExportPlist))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.commit_export_plist(cx);
                            })),
                    )
                    .child(
                        Button::new("pl-import")
                            .primary()
                            .small()
                            .label(t(Msg::ImportPlist))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.commit_import_plist(cx);
                            })),
                    )
                    .into_any_element(),
            ),
            _ => return None,
        })
    }
}
