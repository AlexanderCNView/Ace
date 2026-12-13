//! Server tools dialog.

use crate::gui::design::CONTROL_SIZE;
use crate::gui::loading::loading_pane;
use crate::gui::modals::{kv_line, modal_shell};
use crate::gui::root::AceApp;
use crate::gui::state::{ModalState, ServerToolsTab};
use crate::gui::theme::Palette;
use crate::i18n::{t, tf, Msg};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::Selectable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::table::DataTable;
use gpui_kit::component::{h_flex, v_flex, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl AceApp {
    pub(crate) fn render_server_modals(
        &self,
        modal: &ModalState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        Some(match modal {
            ModalState::ServerTools {
                tab,
                loading,
                processes,
                variables,
                var_filter,
                users,
                proc_table,
                var_table,
                user_table,
                error,
                ..
            } => {
                let active = *tab;
                let is_loading = *loading;
                let procs_empty = processes.is_empty();
                let vars_empty = variables.is_empty();
                let users_empty = users.is_empty();
                let server_info = self
                    .active_tab()
                    .session
                    .as_ref()
                    .and_then(|s| s.server_info.clone());

                let body: AnyElement = match active {
                    ServerToolsTab::Processes => {
                        let total = processes.len();
                        let sleep = processes
                            .iter()
                            .filter(|p| p.command.eq_ignore_ascii_case("Sleep"))
                            .count();
                        let query = processes
                            .iter()
                            .filter(|p| p.command.eq_ignore_ascii_case("Query"))
                            .count();
                        let max_time = processes.iter().map(|p| p.time_secs).max().unwrap_or(0);
                        let stats = tf(
                            Msg::ProcesslistStats,
                            &[
                                ("total", &total.to_string()),
                                ("sleep", &sleep.to_string()),
                                ("query", &query.to_string()),
                                ("max", &max_time.to_string()),
                            ],
                        );
                        v_flex()
                            .h(px(370.))
                            .w_full()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        Button::new("st-kill-q")
                                            .danger()
                                            .xsmall()
                                            .label(t(Msg::KillQuery))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.kill_selected_process(false, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("st-kill-c")
                                            .outline()
                                            .xsmall()
                                            .label(t(Msg::KillConnection))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.kill_selected_process(true, window, cx);
                                            })),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        Button::new("st-ref-p")
                                            .ghost()
                                            .xsmall()
                                            .loading(is_loading)
                                            .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                                            .label(t(Msg::Refresh))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.refresh_server_tools(window, cx);
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .border_1()
                                    .border_color(p.border)
                                    .rounded(px(6.))
                                    .overflow_hidden()
                                    .child(loading_pane(
                                        "st-proc-loading",
                                        is_loading,
                                        procs_empty,
                                        t(Msg::LoadingProcesses),
                                        p,
                                        DataTable::new(proc_table)
                                            .stripe(true)
                                            .bordered(false)
                                            .small(),
                                    )),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .px(px(4.))
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(stats),
                            )
                            .into_any_element()
                    }
                    ServerToolsTab::Variables => v_flex()
                        .h(px(370.))
                        .w_full()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(
                                    div().w(px(260.)).child(
                                        Input::new(var_filter)
                                            .with_size(CONTROL_SIZE)
                                            .cleanable(true)
                                            .prefix(
                                                Icon::new(Lucide::Search)
                                                    .size(px(12.))
                                                    .text_color(p.text_muted),
                                            ),
                                    ),
                                )
                                .child(
                                    Button::new("st-var-apply")
                                        .outline()
                                        .xsmall()
                                        .label(t(Msg::Filter))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.filter_server_variables(cx);
                                        })),
                                )
                                .child(div().flex_1())
                                .child(
                                    Button::new("st-ref-v")
                                        .ghost()
                                        .xsmall()
                                        .loading(is_loading)
                                        .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                                        .label(t(Msg::Refresh))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.refresh_server_tools(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .border_1()
                                .border_color(p.border)
                                .rounded(px(6.))
                                .overflow_hidden()
                                .child(loading_pane(
                                    "st-var-loading",
                                    is_loading,
                                    vars_empty,
                                    t(Msg::LoadingVariables),
                                    p,
                                    DataTable::new(var_table)
                                        .stripe(true)
                                        .bordered(false)
                                        .small(),
                                )),
                        )
                        .into_any_element(),
                    ServerToolsTab::Users => v_flex()
                        .h(px(370.))
                        .w_full()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .border_1()
                                .border_color(p.border)
                                .rounded(px(6.))
                                .overflow_hidden()
                                .child(loading_pane(
                                    "st-users-loading",
                                    is_loading,
                                    users_empty,
                                    t(Msg::LoadingUsers),
                                    p,
                                    DataTable::new(user_table)
                                        .stripe(true)
                                        .bordered(false)
                                        .small(),
                                )),
                        )
                        .into_any_element(),
                    ServerToolsTab::ServerInfo => v_flex()
                        .h(px(370.))
                        .w_full()
                        .p(px(12.))
                        .gap(px(8.))
                        .rounded(px(6.))
                        .bg(p.surface_subtle)
                        .children(match server_info {
                            Some(s) => vec![
                                kv_line(t(Msg::Engine), &s.engine_name, p),
                                kv_line(t(Msg::Version), &s.version, p),
                                kv_line(t(Msg::Distribution), &s.version_comment, p),
                                kv_line(t(Msg::Host), &format!("{}:{}", s.host, s.port), p),
                                kv_line(t(Msg::CurrentUser), &s.current_user, p),
                                kv_line(
                                    t(Msg::CurrentDatabase),
                                    s.current_database.as_deref().unwrap_or("—"),
                                    p,
                                ),
                                kv_line(t(Msg::ConnectionCharset), &s.charset, p),
                            ],
                            None => vec![div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(t(Msg::ServerInfoUnavailable))
                                .into_any_element()],
                        })
                        .into_any_element(),
                };

                modal_shell(
                    t(Msg::ServerTools),
                    px(760.),
                    p,
                    cx,
                    v_flex()
                        .gap(px(10.))
                        .child(
                            h_flex().gap(px(4.)).children(
                                [
                                    (
                                        ServerToolsTab::Processes,
                                        t(Msg::Processlist),
                                        Lucide::Activity,
                                    ),
                                    (
                                        ServerToolsTab::Variables,
                                        t(Msg::Variables),
                                        Lucide::SlidersHorizontal,
                                    ),
                                    (ServerToolsTab::Users, t(Msg::Users), Lucide::Users),
                                    (
                                        ServerToolsTab::ServerInfo,
                                        t(Msg::ServerInfo),
                                        Lucide::Server,
                                    ),
                                ]
                                .into_iter()
                                .map(|(tab_kind, lbl, ic)| {
                                    let selected = active == tab_kind;
                                    let mut btn = Button::new(SharedString::from(format!(
                                        "st-tab-{lbl}"
                                    )))
                                    .small()
                                    .selected(selected)
                                    .toggled(selected)
                                    .icon(Icon::new(ic).size(px(12.)))
                                    .label(lbl)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(ModalState::ServerTools { tab, .. }) =
                                            this.modal.as_mut()
                                        {
                                            *tab = tab_kind;
                                        }
                                        cx.notify();
                                    }));
                                    btn = if selected {
                                        btn.primary()
                                    } else {
                                        btn.ghost()
                                    };
                                    btn
                                }),
                            ),
                        )
                        .when_some(error.clone(), |el, err| {
                            el.child(div().text_xs().text_color(p.danger).child(err))
                        })
                        .child(body)
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .justify_end()
                        .child(
                            Button::new("st-close")
                                .outline()
                                .small()
                                .label(t(Msg::Done))
                                .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                        )
                        .into_any_element(),
                )
            }
            _ => return None,
        })
    }
}
