//! Create/alter table, column, index, FK, and trigger sheets.

use crate::gui::design::CONTROL_SIZE;
use crate::gui::modals::{modal_row, modal_shell};
use crate::gui::root::AceApp;
use crate::gui::state::ModalState;
use crate::gui::theme::Palette;
use crate::i18n::{t, t_str, tf, Msg};
use ace_sql::schema::{
    column_option_visible, table_option_visible, ColumnOptionId, TableOptionId, CUSTOM_TYPE_OPTION,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::Select;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl AceApp {
    pub(crate) fn render_structure_modals(
        &self,
        modal: &ModalState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        Some(match modal {
            ModalState::AddDatabase {
                engine_kind,
                name,
                charset,
                collation,
            } => {
                let engine_kind = *engine_kind;
                modal_shell(
                    t(Msg::AddDatabase),
                    px(420.),
                    p,
                    cx,
                    v_flex()
                        .gap(px(8.))
                        .child(modal_row(
                            t(Msg::Name),
                            Input::new(name).with_size(CONTROL_SIZE),
                            p,
                        ))
                        .when(
                            table_option_visible(engine_kind, TableOptionId::Charset),
                            |el| {
                                el.child(modal_row(
                                    t(Msg::Encoding),
                                    Select::new(charset)
                                        .with_size(CONTROL_SIZE)
                                        .menu_width(px(260.)),
                                    p,
                                ))
                            },
                        )
                        .when(
                            table_option_visible(engine_kind, TableOptionId::Collation),
                            |el| {
                                el.child(modal_row(
                                    t(Msg::Collation),
                                    Select::new(collation)
                                        .with_size(CONTROL_SIZE)
                                        .menu_width(px(260.)),
                                    p,
                                ))
                            },
                        )
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("adb-cancel")
                                .outline()
                                .small()
                                .label(t(Msg::Cancel))
                                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                        )
                        .child(
                            Button::new("adb-ok")
                                .primary()
                                .small()
                                .label(t(Msg::CreateDatabase))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_add_database(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }

            ModalState::AddTable {
                engine_kind,
                name,
                engine,
                charset,
                collation,
                comment,
            } => {
                let engine_kind = *engine_kind;
                modal_shell(
                    t(Msg::AddTable),
                    px(480.),
                    p,
                    cx,
                    v_flex()
                        .gap(px(8.))
                        .child(modal_row(
                            t(Msg::TableName),
                            Input::new(name).with_size(CONTROL_SIZE),
                            p,
                        ))
                        .when(
                            table_option_visible(engine_kind, TableOptionId::Engine),
                            |el| {
                                el.child(modal_row(
                                    t(Msg::Engine),
                                    Select::new(engine)
                                        .with_size(CONTROL_SIZE)
                                        .menu_width(px(260.)),
                                    p,
                                ))
                            },
                        )
                        .when(
                            table_option_visible(engine_kind, TableOptionId::Charset),
                            |el| {
                                el.child(modal_row(
                                    t(Msg::Encoding),
                                    Select::new(charset)
                                        .with_size(CONTROL_SIZE)
                                        .menu_width(px(260.)),
                                    p,
                                ))
                            },
                        )
                        .when(
                            table_option_visible(engine_kind, TableOptionId::Collation),
                            |el| {
                                el.child(modal_row(
                                    t(Msg::Collation),
                                    Select::new(collation)
                                        .with_size(CONTROL_SIZE)
                                        .menu_width(px(260.)),
                                    p,
                                ))
                            },
                        )
                        .when(
                            table_option_visible(engine_kind, TableOptionId::Comment),
                            |el| {
                                el.child(modal_row(
                                    t(Msg::Comment),
                                    Input::new(comment).with_size(CONTROL_SIZE),
                                    p,
                                ))
                            },
                        )
                        .child(
                            div()
                                .pl(px(108.))
                                .text_size(px(11.))
                                .text_color(p.text_muted)
                                .child(t(Msg::CreatesTableWithAutoincrementId)),
                        )
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("atbl-cancel")
                                .outline()
                                .small()
                                .label(t(Msg::Cancel))
                                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                        )
                        .child(
                            Button::new("atbl-ok")
                                .primary()
                                .small()
                                .label(t(Msg::CreateTable))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_add_table(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }

            ModalState::RenameTable {
                old_name, new_name, ..
            } => modal_shell(
                tf(Msg::RenameTableTitle, &[("old", old_name)]),
                px(400.),
                p,
                cx,
                modal_row(
                    t(Msg::NewName),
                    Input::new(new_name).with_size(CONTROL_SIZE),
                    p,
                ),
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("rnt-cancel")
                            .outline()
                            .small()
                            .label(t(Msg::Cancel))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        Button::new("rnt-ok")
                            .primary()
                            .small()
                            .label(t(Msg::Rename))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit_rename_table(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),

            ModalState::DuplicateTable {
                old_name,
                new_name,
                copy_content,
                ..
            } => {
                let copy_content = *copy_content;
                modal_shell(
                    tf(Msg::DuplicateTableTitle, &[("old", old_name)]),
                    px(440.),
                    p,
                    cx,
                    v_flex()
                        .gap(px(12.))
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .child(tf(Msg::DuplicateTableTo, &[("old", old_name)])),
                        )
                        .child(Input::new(new_name).with_size(CONTROL_SIZE))
                        .child(
                            Checkbox::new("dup-content")
                                .with_size(CONTROL_SIZE)
                                .label(t(Msg::CopyTableContent))
                                .checked(copy_content)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    if let Some(ModalState::DuplicateTable {
                                        copy_content, ..
                                    }) = this.modal.as_mut()
                                    {
                                        *copy_content = *checked;
                                    }
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("dup-cancel")
                                .outline()
                                .small()
                                .label(t(Msg::Cancel))
                                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                        )
                        .child(
                            Button::new("dup-ok")
                                .primary()
                                .small()
                                .label(t(Msg::Duplicate))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_duplicate_table(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }

            ModalState::CreateTableSyntax { table, sql } => modal_shell(
                tf(Msg::ShowCreateTableTitle, &[("table", table)]),
                px(640.),
                p,
                cx,
                div()
                    .w_full()
                    .max_h(px(360.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(p.surface_subtle)
                    .border_1()
                    .border_color(p.border)
                    .overflow_y_scrollbar()
                    .font_family("Menlo")
                    .text_xs()
                    .text_color(p.text)
                    .child(sql.clone())
                    .into_any_element(),
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("cts-copy")
                            .outline()
                            .small()
                            .label(t(Msg::CopySyntax))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(ModalState::CreateTableSyntax { sql, .. }) = &this.modal
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(sql.clone()));
                                    this.set_session_status(t_str(Msg::CopiedCreateSyntax), cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("cts-ok")
                            .primary()
                            .small()
                            .label(t(Msg::Ok))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .into_any_element(),
            ),

            ModalState::EditColumn {
                table,
                editing_old_name,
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
                ..
            } => {
                let is_edit = editing_old_name.is_some();
                let engine_kind = *engine_kind;
                let typ = data_type
                    .read(cx)
                    .selected_value()
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let typ_for_options = typ.clone();
                let length_label =
                    if typ.eq_ignore_ascii_case("ENUM") || typ.eq_ignore_ascii_case("SET") {
                        t(Msg::LengthOrValues)
                    } else {
                        t(Msg::Length)
                    };
                let vis =
                    |id: ColumnOptionId| column_option_visible(engine_kind, id, &typ_for_options);
                let mut checks: Vec<AnyElement> = Vec::new();
                if vis(ColumnOptionId::Nullable) {
                    let on = *nullable;
                    checks.push(
                        Checkbox::new("ecol-null")
                            .with_size(CONTROL_SIZE)
                            .label(t(Msg::AllowNullLabel))
                            .checked(on)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(ModalState::EditColumn { nullable, .. }) =
                                    this.modal.as_mut()
                                {
                                    *nullable = *checked;
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
                if vis(ColumnOptionId::AutoIncrement) {
                    let on = *auto_increment;
                    checks.push(
                        Checkbox::new("ecol-ai")
                            .with_size(CONTROL_SIZE)
                            .label(t(Msg::AutoIncrement))
                            .checked(on)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(ModalState::EditColumn { auto_increment, .. }) =
                                    this.modal.as_mut()
                                {
                                    *auto_increment = *checked;
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
                if vis(ColumnOptionId::Unsigned) {
                    let on = *unsigned;
                    checks.push(
                        Checkbox::new("ecol-un")
                            .with_size(CONTROL_SIZE)
                            .label(t(Msg::Unsigned))
                            .checked(on)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(ModalState::EditColumn { unsigned, .. }) =
                                    this.modal.as_mut()
                                {
                                    *unsigned = *checked;
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
                if vis(ColumnOptionId::Zerofill) {
                    let on = *zerofill;
                    checks.push(
                        Checkbox::new("ecol-zf")
                            .with_size(CONTROL_SIZE)
                            .label(t(Msg::Zerofill))
                            .checked(on)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(ModalState::EditColumn { zerofill, .. }) =
                                    this.modal.as_mut()
                                {
                                    *zerofill = *checked;
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
                if vis(ColumnOptionId::OnUpdateCurrentTimestamp) {
                    let on = *on_update;
                    checks.push(
                        Checkbox::new("ecol-ou")
                            .with_size(CONTROL_SIZE)
                            .label(t(Msg::OnUpdateCurrentTimestamp))
                            .checked(on)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(ModalState::EditColumn { on_update, .. }) =
                                    this.modal.as_mut()
                                {
                                    *on_update = *checked;
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
                if vis(ColumnOptionId::PrimaryKey) {
                    let on = *primary_key;
                    checks.push(
                        Checkbox::new("ecol-pk")
                            .with_size(CONTROL_SIZE)
                            .label(t(Msg::PrimaryKey))
                            .checked(on)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(ModalState::EditColumn { primary_key, .. }) =
                                    this.modal.as_mut()
                                {
                                    *primary_key = *checked;
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
                modal_shell(
                    if is_edit {
                        tf(Msg::EditColumnTitle, &[("table", table)])
                    } else {
                        tf(Msg::AddColumnTitle, &[("table", table)])
                    },
                    px(540.),
                    p,
                    cx,
                    div()
                        .max_h(px(420.))
                        .w_full()
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .w_full()
                                .gap(px(8.))
                                .pr(px(6.))
                                .child(modal_row(
                                    t(Msg::FieldName),
                                    Input::new(name).with_size(CONTROL_SIZE),
                                    p,
                                ))
                                .child(modal_row(
                                    t(Msg::Type),
                                    Select::new(data_type)
                                        .with_size(CONTROL_SIZE)
                                        .menu_width(px(280.)),
                                    p,
                                ))
                                .when(typ == CUSTOM_TYPE_OPTION, |el| {
                                    el.child(modal_row(
                                        t(Msg::CustomType),
                                        Input::new(custom_type).with_size(CONTROL_SIZE),
                                        p,
                                    ))
                                })
                                .when(vis(ColumnOptionId::Length), |el| {
                                    el.child(modal_row(
                                        length_label,
                                        Input::new(length).with_size(CONTROL_SIZE),
                                        p,
                                    ))
                                })
                                .when(vis(ColumnOptionId::Charset), |el| {
                                    el.child(modal_row(
                                        t(Msg::Encoding),
                                        Select::new(charset)
                                            .with_size(CONTROL_SIZE)
                                            .menu_width(px(280.)),
                                        p,
                                    ))
                                })
                                .when(vis(ColumnOptionId::Collation), |el| {
                                    el.child(modal_row(
                                        t(Msg::Collation),
                                        Select::new(collation)
                                            .with_size(CONTROL_SIZE)
                                            .menu_width(px(280.)),
                                        p,
                                    ))
                                })
                                .when(vis(ColumnOptionId::Default), |el| {
                                    el.child(modal_row(
                                        t(Msg::Default),
                                        Input::new(default_val).with_size(CONTROL_SIZE),
                                        p,
                                    ))
                                })
                                .when(vis(ColumnOptionId::Comment), |el| {
                                    el.child(modal_row(
                                        t(Msg::Comment),
                                        Input::new(comment).with_size(CONTROL_SIZE),
                                        p,
                                    ))
                                })
                                .when(!checks.is_empty(), |el| {
                                    el.child(
                                        h_flex()
                                            .pl(px(108.))
                                            .gap(px(12.))
                                            .flex_wrap()
                                            .children(checks),
                                    )
                                }),
                        )
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("ecol-cancel")
                                .outline()
                                .small()
                                .label(t(Msg::Cancel))
                                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                        )
                        .child(
                            Button::new("ecol-ok")
                                .primary()
                                .small()
                                .label(if is_edit {
                                    t(Msg::SaveColumn)
                                } else {
                                    t(Msg::AddColumn)
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_edit_column(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }

            ModalState::AddIndex {
                table,
                name,
                columns,
                unique,
            } => {
                let uniq = *unique;
                modal_shell(
                    tf(Msg::AddIndexTitle, &[("table", table)]),
                    px(430.),
                    p,
                    cx,
                    v_flex()
                        .gap(px(8.))
                        .child(modal_row(
                            t(Msg::IndexName),
                            Input::new(name).with_size(CONTROL_SIZE),
                            p,
                        ))
                        .child(modal_row(
                            t(Msg::Columns),
                            Input::new(columns).with_size(CONTROL_SIZE),
                            p,
                        ))
                        .child(
                            div().pl(px(108.)).child(
                                Checkbox::new("aidx-uniq")
                                    .with_size(CONTROL_SIZE)
                                    .label(t(Msg::UniqueIndex))
                                    .checked(uniq)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        if let Some(ModalState::AddIndex { unique, .. }) =
                                            this.modal.as_mut()
                                        {
                                            *unique = *checked;
                                        }
                                        cx.notify();
                                    })),
                            ),
                        )
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("aidx-cancel")
                                .outline()
                                .small()
                                .label(t(Msg::Cancel))
                                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                        )
                        .child(
                            Button::new("aidx-ok")
                                .primary()
                                .small()
                                .label(t(Msg::AddIndex))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_add_index(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }

            ModalState::AddForeignKey {
                table,
                name,
                column,
                ref_table,
                ref_column,
                on_update,
                on_delete,
            } => modal_shell(
                tf(Msg::AddForeignKeyTitle, &[("table", table)]),
                px(460.),
                p,
                cx,
                v_flex()
                    .gap(px(8.))
                    .child(modal_row(
                        t(Msg::Constraint),
                        Input::new(name).with_size(CONTROL_SIZE),
                        p,
                    ))
                    .child(modal_row(
                        t(Msg::Columns),
                        Input::new(column).with_size(CONTROL_SIZE),
                        p,
                    ))
                    .child(modal_row(
                        t(Msg::RefTable),
                        Input::new(ref_table).with_size(CONTROL_SIZE),
                        p,
                    ))
                    .child(modal_row(
                        t(Msg::RefColumns),
                        Input::new(ref_column).with_size(CONTROL_SIZE),
                        p,
                    ))
                    .child(modal_row(
                        t(Msg::OnUpdate),
                        Input::new(on_update).with_size(CONTROL_SIZE),
                        p,
                    ))
                    .child(modal_row(
                        t(Msg::OnDelete),
                        Input::new(on_delete).with_size(CONTROL_SIZE),
                        p,
                    ))
                    .into_any_element(),
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("afk-cancel")
                            .outline()
                            .small()
                            .label(t(Msg::Cancel))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        Button::new("afk-ok")
                            .primary()
                            .small()
                            .label(t(Msg::AddRelation))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit_add_foreign_key(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),

            ModalState::AddTrigger {
                table,
                name,
                timing,
                event,
                body,
            } => {
                let timing_val = timing.clone();
                let event_val = event.clone();
                let body_ent = body.clone();
                modal_shell(
                    tf(Msg::AddTriggerTitle, &[("table", table)]),
                    px(520.),
                    p,
                    cx,
                    v_flex()
                        .gap(px(8.))
                        .child(modal_row(
                            t(Msg::Name),
                            Input::new(name).with_size(CONTROL_SIZE),
                            p,
                        ))
                        .child(modal_row(
                            t(Msg::Timing),
                            h_flex()
                                .gap(px(6.))
                                .children(["BEFORE", "AFTER"].into_iter().map(|t| {
                                    Button::new(SharedString::from(format!("tr-t-{t}")))
                                        .outline()
                                        .xsmall()
                                        .toggled(timing_val == t)
                                        .label(t)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(ModalState::AddTrigger { timing, .. }) =
                                                this.modal.as_mut()
                                            {
                                                *timing = t.into();
                                            }
                                            cx.notify();
                                        }))
                                })),
                            p,
                        ))
                        .child(modal_row(
                            t(Msg::Event),
                            h_flex().gap(px(6.)).children(
                                ["INSERT", "UPDATE", "DELETE"].into_iter().map(|e| {
                                    Button::new(SharedString::from(format!("tr-e-{e}")))
                                        .outline()
                                        .xsmall()
                                        .toggled(event_val == e)
                                        .label(e)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(ModalState::AddTrigger { event, .. }) =
                                                this.modal.as_mut()
                                            {
                                                *event = e.into();
                                            }
                                            cx.notify();
                                        }))
                                }),
                            ),
                            p,
                        ))
                        .child(
                            v_flex()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .child(t(Msg::StatementBody)),
                                )
                                .child(
                                    Textarea::new(&body_ent).h(px(140.)).with_size(CONTROL_SIZE),
                                ),
                        )
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("atrg-cancel")
                                .outline()
                                .small()
                                .label(t(Msg::Cancel))
                                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                        )
                        .child(
                            Button::new("atrg-ok")
                                .primary()
                                .small()
                                .label(t(Msg::CreateTrigger))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_add_trigger(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }
            _ => return None,
        })
    }
}
