//! Sequel Ace Workspace screen: Tab bar, Unified Toolbar, Resizable Tables Sidebar,
//! all 6 Database Views (Structure, Content, Relations, Triggers, Table Info, Query),
//! and the collapsible bottom SQL Query Console.

use crate::gui::content_edit::{content_row_range, has_next_content_page};
use crate::gui::design::CONTROL_SIZE;
use crate::gui::loading::{
    loading_inline_with_action, loading_pane, loading_pane_empty, loading_pane_with_action,
};
use crate::gui::root::apply_locale;
use crate::gui::root::AceApp;
use crate::gui::shortcuts::mod_shortcut;
use crate::gui::state::{object_allows, ObjectAction, QueryDrawerTab, WorkspaceSession};
use crate::gui::theme::{favorite_tint, Palette};
#[cfg(windows)]
use crate::gui::window_tab_drag::{hovered_placement, TabPlacement};
use crate::gui::window_tabs::can_close_tab;
use crate::i18n::{current_locale, t, t_str, tf, Locale, Msg};
use crate::views::MainViewTab;
use ace_core::EngineKind;
use ace_driver::meta::ObjectKind;
use ace_io::ExportFormat;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::ScrollBounce;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, Input};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenuItem};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::Select;
use gpui_kit::component::table::DataTable;
use gpui_kit::component::{
    h_flex, v_flex, Disableable as _, Icon, Sizable as _, StyleSized as _, TitleBar,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;

enum SidebarRow {
    Heading(SharedString),
    Object {
        name: SharedString,
        kind: ObjectKind,
        rows_estimate: Option<u64>,
        section: &'static str,
        pinned: bool,
        selected: bool,
    },
}

#[cfg(windows)]
fn tab_insert_marker(accent: Rgba) -> impl IntoElement {
    div()
        .absolute()
        .left(px(-3.))
        .top(px(3.))
        .bottom(px(3.))
        .w(px(2.))
        .rounded(px(1.))
        .bg(accent)
}

impl AceApp {
    /// Integrated custom TitleBar + multi-tab bar (transparent macOS traffic lights + cross-platform controls).
    pub(crate) fn render_tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::for_app(cx);
        let active_idx = self.active_tab;
        let can_close = can_close_tab(self.tabs.len());
        #[cfg(windows)]
        let placement = hovered_placement(&cx.entity(), cx);

        let tab_strip = h_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(px(4.))
            .items_center();
        #[cfg(windows)]
        let tab_strip = tab_strip
            .when(placement == Some(TabPlacement::Merge), |el| {
                el.border_b_2().border_color(p.accent)
            })
            .child(self.tab_drop_target.hit_area());
        let new_tab_area = div()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            });
        #[cfg(windows)]
        let new_tab_area = new_tab_area
            .relative()
            .when(placement == Some(TabPlacement::End), |el| {
                el.child(tab_insert_marker(p.accent))
            });

        TitleBar::new()
            .bg(p.tabbar_bg)
            .border_color(p.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        tab_strip
                            .when(!cfg!(target_os = "macos"), |el| {
                                el.child(
                                    div().flex().items_center().mr(px(4.)).child(
                                        img("icons/ace-64.png")
                                            .size(px(18.))
                                            .rounded(px(4.))
                                            .flex_shrink_0(),
                                    ),
                                )
                            })
                            .children(self.tabs.iter().enumerate().map(|(idx, tab)| {
                                let is_active = idx == active_idx;
                                let title = tab.title(cx);
                                let tint = favorite_tint(tab.color_index());
                                let connected = tab.session.is_some();

                                let is_sync = tab.sync.is_some();
                                let item = h_flex()
                                    .id(SharedString::from(format!("win-tab-{}", tab.id)))
                                    .occlude()
                                    .h(px(24.))
                                    .max_w(px(220.))
                                    .min_w(px(110.))
                                    .px(px(9.))
                                    .gap(px(6.))
                                    .items_center()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .when(is_active, |el| {
                                        el.bg(p.toolbar_bg).border_1().border_color(p.border)
                                    })
                                    .when(!is_active, |el| el.hover(|h| h.bg(p.hover_bg)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.switch_tab(idx, cx);
                                    }));
                                #[cfg(windows)]
                                let item = item
                                    .relative()
                                    .child(self.tab_drop_target.tab_hit_area(tab.id))
                                    .when(placement == Some(TabPlacement::Before(tab.id)), |el| {
                                        el.child(tab_insert_marker(p.accent))
                                    })
                                    .when(
                                        self.modal.is_none() && tab.can_move_between_windows(),
                                        |el| {
                                            let source = cx.entity().downgrade();
                                            let drag_title = SharedString::from(title.clone());
                                            el.on_drag(tab.id, move |id, _, window, cx| {
                                                super::window_tab_drag::start_drag(
                                                    *id,
                                                    drag_title.clone(),
                                                    source.clone(),
                                                    window,
                                                    cx,
                                                )
                                            })
                                        },
                                    );

                                item.child(if is_sync {
                                    Icon::new(Lucide::ArrowLeftRight)
                                        .size(px(11.))
                                        .text_color(if is_active { p.accent } else { p.text_muted })
                                        .into_any_element()
                                } else {
                                    match tint {
                                        Some(c) => div()
                                            .size(px(7.))
                                            .rounded(px(4.))
                                            .bg(c)
                                            .flex_shrink_0()
                                            .into_any_element(),
                                        None => div()
                                            .size(px(7.))
                                            .rounded(px(4.))
                                            .bg(if connected {
                                                p.success
                                            } else {
                                                p.text_disabled
                                            })
                                            .flex_shrink_0()
                                            .into_any_element(),
                                    }
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_size(px(11.))
                                        .when(is_active, |el| {
                                            el.font_weight(FontWeight::MEDIUM).text_color(p.text)
                                        })
                                        .when(!is_active, |el| el.text_color(p.text_muted))
                                        .child(title),
                                )
                                .when(can_close, |el| {
                                    el.child(
                                        div()
                                            .id(SharedString::from(format!("close-tab-{}", tab.id)))
                                            .size(px(15.))
                                            .rounded(px(3.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .hover(|h| h.bg(p.hover_bg))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.close_tab(idx, window, cx);
                                            }))
                                            .child(
                                                Icon::new(Lucide::X)
                                                    .size(px(10.))
                                                    .text_color(p.text_muted),
                                            ),
                                    )
                                })
                            }))
                            .child(
                                new_tab_area.child(
                                    Button::new("new-win-tab")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(Lucide::Plus).size(px(12.)))
                                        .tooltip(tf(
                                            Msg::NewConnectionTabShortcut,
                                            &[("shortcut", &mod_shortcut("T"))],
                                        ))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.new_tab(window, cx);
                                        })),
                                ),
                            )
                            .child(div().flex_1()),
                    )
                    .child(
                        div()
                            .occlude()
                            .mr(px(4.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Button::new("global-theme-toggle")
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(if p.is_dark {
                                            Lucide::Sun
                                        } else {
                                            Lucide::Moon
                                        })
                                        .size(px(13.)),
                                    )
                                    .tooltip(if p.is_dark {
                                        t_str(Msg::SwitchToLightTheme)
                                    } else {
                                        t_str(Msg::SwitchToDarkTheme)
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_theme(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .occlude()
                            .mr(px(4.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Button::new("global-language-toggle")
                                    .ghost()
                                    .xsmall()
                                    .label(current_locale().badge())
                                    .tooltip(t(Msg::SwitchLanguage))
                                    .on_click(cx.listener(|_this, _, _window, cx| {
                                        let next = match current_locale() {
                                            Locale::English => Locale::ChineseSimplified,
                                            Locale::ChineseSimplified => Locale::English,
                                        };
                                        apply_locale(next, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .occlude()
                            .mr(px(8.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Button::new("global-open-settings")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(Lucide::Settings).size(px(13.)))
                                    .tooltip(t(Msg::SettingsTitle))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_settings(cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Inactive minimalist toolbar shown on the Connection screen (matches Sequel Ace chrome).
    pub(crate) fn render_connection_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::for_app(cx);
        h_flex()
            .h(px(40.))
            .w_full()
            .px(px(12.))
            .gap(px(14.))
            .items_center()
            .bg(p.toolbar_bg)
            .border_b_1()
            .border_color(p.border)
            .child(
                h_flex()
                    .w(px(210.))
                    .gap(px(6.))
                    .items_center()
                    .child(
                        Icon::new(Lucide::Database)
                            .size(px(13.))
                            .text_color(p.text_disabled),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_disabled)
                            .child(t(Msg::ChooseDatabase)),
                    ),
            )
            .child(div().w(px(1.)).h(px(18.)).bg(p.hairline))
            .children(MainViewTab::all().iter().map(|tab| {
                h_flex()
                    .gap(px(5.))
                    .items_center()
                    .child(
                        Icon::new(tab_icon(*tab))
                            .size(px(13.))
                            .text_color(p.text_disabled),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_disabled)
                            .child(tab.localized_label()),
                    )
            }))
            .child(div().flex_1())
            .child(div().text_xs().text_color(p.text_disabled).child("Ace"))
            .into_any_element()
    }

    pub(crate) fn render_workspace_screen(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::for_app(cx);
        let Some(session) = self.active_tab().session.as_ref() else {
            return div().flex_1().bg(p.window_bg).into_any_element();
        };

        let tint = favorite_tint(session.info.color_index);
        let console_open = session.console_open;

        let toolbar = self.render_workspace_toolbar(session, p, cx);
        let sidebar = self.render_tables_sidebar(session, p, cx);
        let main_view = self.render_active_view(session, p, cx);

        let right_pane: AnyElement = if console_open {
            let console_pane = self.render_console_drawer(session, p, cx);
            v_resizable("workspace-console-split")
                .child(resizable_panel().child(main_view))
                .child(
                    resizable_panel()
                        .size(px(190.))
                        .size_range(px(110.)..px(420.))
                        .child(console_pane),
                )
                .into_any_element()
        } else {
            main_view
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(p.window_bg)
            .when_some(tint, |el, c| el.child(div().w_full().h(px(2.5)).bg(c)))
            .child(toolbar)
            .child(
                div().flex_1().min_h_0().w_full().child(
                    h_resizable("workspace-main-split")
                        .child(
                            resizable_panel()
                                .size(px(228.))
                                .size_range(px(160.)..px(380.))
                                .child(sidebar),
                        )
                        .child(resizable_panel().child(right_pane)),
                ),
            )
            .into_any_element()
    }

    fn render_workspace_toolbar(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active_tab = session.main_tab;
        let console_count = session.console.len();
        let is_sqlite = session.info.engine == ace_core::EngineKind::Sqlite;
        let is_oracle = session.info.engine == ace_core::EngineKind::Oracle;
        let capabilities = session.conn.capabilities();
        let server_tools =
            capabilities.process_list || capabilities.server_variables || capabilities.users;

        h_flex()
            .h(px(42.))
            .w_full()
            .px(px(10.))
            .gap(px(8.))
            .items_center()
            .bg(p.toolbar_bg)
            .border_b_1()
            .border_color(p.border)
            // Left: Choose Database dropdown + Add/Refresh DB
            .child(
                h_flex()
                    .w(px(218.))
                    .flex_shrink_0()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Select::new(&session.db_select)
                                .with_size(CONTROL_SIZE)
                                .disabled(is_oracle && session.loading.objects())
                                .placeholder(t(if is_oracle {
                                    Msg::ChooseSchema
                                } else {
                                    Msg::ChooseDatabase
                                }))
                                .menu_width(px(220.)),
                        ),
                    )
                    .when(!is_sqlite && !is_oracle, |el| {
                        el.child(
                            Button::new("tb-add-db")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::Plus).size(px(12.)))
                                .tooltip(t(Msg::AddDatabase))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_database_modal(window, cx);
                                })),
                        )
                        .child(
                            Button::new("tb-drop-db")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::Minus).size(px(12.)))
                                .tooltip(t(Msg::DropCurrentDatabase))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_drop_current_database(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("tb-refresh-dbs")
                            .ghost()
                            .xsmall()
                            .loading(session.loading.objects())
                            .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                            .tooltip(t(if is_oracle {
                                Msg::RefreshTables
                            } else {
                                Msg::RefreshDatabasesTables
                            }))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refresh_databases_and_tables(window, cx);
                            })),
                    ),
            )
            .child(div().w(px(1.)).h(px(20.)).bg(p.hairline))
            // Center: 6 Sequel Ace view buttons
            .child(h_flex().gap(px(2.)).items_center().children(
                MainViewTab::all().iter().enumerate().map(|(i, tab)| {
                    let mode = *tab;
                    let selected = active_tab == mode;
                    h_flex()
                        .id(SharedString::from(format!("view-tab-{}", mode.stable_id())))
                        .h(px(28.))
                        .px(px(9.))
                        .gap(px(5.))
                        .items_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(selected, |el| {
                            el.bg(p.accent_subtle)
                                .text_color(p.accent)
                                .font_weight(FontWeight::MEDIUM)
                        })
                        .when(!selected, |el| {
                            el.text_color(p.text_secondary)
                                .hover(|h| h.bg(p.hover_bg).text_color(p.text))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_main_tab(mode, cx);
                        }))
                        .child(
                            Icon::new(tab_icon(mode))
                                .size(px(13.))
                                .text_color(if selected { p.accent } else { p.text_muted }),
                        )
                        .child(div().text_xs().child(mode.localized_label()))
                        .when(false, |el| el.child(format!("{}", i + 1)))
                }),
            ))
            .child(div().flex_1())
            // Status summary — content/query loading feedback lives in the pane badge,
            // so the toolbar stays a plain status line and avoids duplicate spinners.
            .child(
                div()
                    .max_w(px(240.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(11.))
                    .text_color(p.text_muted)
                    .child(session.status.clone()),
            )
            .child(div().w(px(1.)).h(px(20.)).bg(p.hairline))
            // Collapse Console / Export / Import / Sync / Server Tools / Disconnect
            // into one kebab menu so the toolbar stays quiet.
            .child({
                let app = cx.entity();
                let console_label: SharedString = if console_count > 0 {
                    tf(
                        Msg::SqlConsoleCount,
                        &[("count", &console_count.to_string())],
                    )
                    .into()
                } else {
                    t(Msg::ToggleSqlConsole)
                };
                Button::new("tb-more")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::EllipsisVertical).size(px(14.)))
                    .tooltip(t(Msg::WorkspaceMoreActions))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        menu.item(toolbar_menu_item(
                            console_label.clone(),
                            Lucide::SquareTerminal,
                            app.clone(),
                            |this, _, cx| this.toggle_console(cx),
                        ))
                        .item(toolbar_menu_item(
                            t(Msg::Export),
                            Lucide::Upload,
                            app.clone(),
                            |this, window, cx| this.open_export_modal(window, cx),
                        ))
                        .item(toolbar_menu_item(
                            t(Msg::Import),
                            Lucide::Download,
                            app.clone(),
                            |this, window, cx| this.open_import_modal(window, cx),
                        ))
                        .item(toolbar_menu_item(
                            t(Msg::DatabaseSync),
                            Lucide::ArrowLeftRight,
                            app.clone(),
                            |this, window, cx| {
                                this.open_sync(
                                    None,
                                    crate::gui::sync::SyncScope::Structure,
                                    crate::gui::sync::DataPolicy::InsertOnly,
                                    window,
                                    cx,
                                );
                            },
                        ))
                        .when(server_tools, |menu| {
                            menu.item(toolbar_menu_item(
                                t(Msg::ServerTools),
                                Lucide::Activity,
                                app.clone(),
                                |this, window, cx| this.open_server_tools_modal(window, cx),
                            ))
                        })
                        .separator()
                        .item(toolbar_menu_item(
                            t(Msg::Disconnect),
                            Lucide::LogOut,
                            app.clone(),
                            |this, _, cx| this.disconnect_active_tab(cx),
                        ))
                    })
            })
            .into_any_element()
    }

    fn render_tables_sidebar(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filter = session.object_filter.read(cx).value().to_string();
        let selected_table = session.selected_table.as_deref();
        let selected_schema = session.object_schema().to_string();
        let uses_schema = session.uses_schema_browser();
        let engine = session.info.engine;
        let app = cx.entity();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut flat_rows: Vec<SidebarRow> = Vec::new();

        let filter_active = !filter.trim().is_empty();
        let push_section = |title: SharedString,
                            items: &[&ace_driver::meta::DatabaseObject],
                            schema: &str,
                            prefix: &'static str,
                            indent: bool,
                            rows: &mut Vec<AnyElement>| {
            if items.is_empty() {
                return;
            }
            // In the schema tree (Postgres/Kingbase) a kind group is a tree node:
            // indented one level under its schema, with the same chevron, and it
            // can be collapsed. A filter always shows matching objects.
            let group_key = format!("{schema}\u{1f}{prefix}");
            let collapsed = indent
                && !filter_active
                && session.collapsed_sidebar_groups.contains(&group_key);
            if indent {
                let click_key = group_key.clone();
                rows.push(
                    h_flex()
                        .id(SharedString::from(format!("grp-{schema}-{prefix}")))
                        .h(px(24.))
                        .w_full()
                        .pl(px(24.))
                        .pr(px(8.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|h| h.bg(p.hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_sidebar_group(click_key.clone(), cx);
                        }))
                        .child(
                            Icon::new(if collapsed {
                                Lucide::ChevronRight
                            } else {
                                Lucide::ChevronDown
                            })
                            .size(px(12.))
                            .text_color(p.text_muted),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_secondary)
                                .child(format!("{title} ({})", items.len())),
                        )
                        .into_any_element(),
                );
            } else {
                rows.push(
                    div()
                        .px(px(10.))
                        .pt(px(8.))
                        .pb(px(3.))
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child(format!("{title} ({})", items.len()))
                        .into_any_element(),
                );
            }
            if collapsed {
                return;
            }
            for obj in items {
                let name = obj.name.clone();
                let schema_owned = schema.to_string();
                let is_sel = session.is_sidebar_row_selected(schema, &name, obj.kind);
                let is_pin = self
                    .pinned_tables
                    .iter()
                    .any(|(d, t)| d == schema && t == &name);
                let icon = match obj.kind {
                    ObjectKind::View | ObjectKind::MaterializedView => Lucide::Eye,
                    ObjectKind::Procedure | ObjectKind::Function => Lucide::Code,
                    _ => Lucide::Table2,
                };
                let rows_hint = obj.rows_estimate.map(format_compact_count);
                let click_name = name.clone();
                let click_schema = schema_owned.clone();
                let click_kind = obj.kind;
                let menu_name = name.clone();
                let menu_db = schema_owned.clone();
                let menu_kind = obj.kind;
                let menu_pinned = is_pin;
                let menu_app = app.clone();

                rows.push(
                    h_flex()
                        .id(SharedString::from(format!(
                            "obj-{prefix}-{schema}-{name}"
                        )))
                        .h(px(25.))
                        .w_full()
                        .px(px(9.))
                        .when(indent, |el| el.pl(px(46.)))
                        .gap(px(7.))
                        .items_center()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(is_sel, |el| el.bg(p.selected_bg))
                        .when(!is_sel, |el| el.hover(|h| h.bg(p.hover_bg)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_sidebar_object(
                                click_schema.clone(),
                                click_name.clone(),
                                click_kind,
                                window,
                                cx,
                            );
                        }))
                        .context_menu(move |menu, window, cx| {
                            let already_selected = menu_app
                                .read(cx)
                                .active_tab()
                                .session
                                .as_ref()
                                .map(|s| {
                                    s.is_sidebar_row_selected(&menu_db, &menu_name, menu_kind)
                                })
                                .unwrap_or(false);
                            if !already_selected {
                                let schema = menu_db.clone();
                                let name = menu_name.clone();
                                let kind = menu_kind;
                                menu_app.update(cx, |this, cx| {
                                    this.select_sidebar_object(schema, name, kind, window, cx);
                                });
                            }
                            table_list_context_menu(
                                menu,
                                window,
                                cx,
                                menu_app.clone(),
                                engine,
                                menu_db.clone(),
                                menu_name.clone(),
                                menu_kind,
                                menu_pinned,
                            )
                        })
                        .child(Icon::new(icon).size(px(12.)).text_color(if is_sel {
                            p.accent
                        } else {
                            p.text_muted
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .when(is_sel, |el| {
                                    el.font_weight(FontWeight::MEDIUM).text_color(p.text)
                                })
                                .when(!is_sel, |el| el.text_color(p.text_secondary))
                                .child(name),
                        )
                        .when(is_pin && prefix != "pin", |el| {
                            el.child(
                                Icon::new(Lucide::Pin)
                                    .size(px(10.))
                                    .text_color(p.text_disabled),
                            )
                        })
                        .when_some(rows_hint, |el, cnt| {
                            el.child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(p.text_disabled)
                                    .child(cnt),
                            )
                        })
                        .into_any_element(),
                );
            }
        };

        let item_count: usize;
        if uses_schema {
            let filter_lc = filter.trim().to_lowercase();
            for schema in &session.schemas {
                let loaded = session.has_schema_objects_loaded(schema);
                let loaded_objs = session.objects_in_schema(schema);
                let search_objs: &[ace_driver::meta::DatabaseObject] =
                    if !filter_lc.is_empty() && !loaded {
                        session
                            .search_matches
                            .get(schema)
                            .map(|v| v.as_slice())
                            .unwrap_or(&[])
                    } else {
                        &[]
                    };
                let objs = if loaded { loaded_objs } else { search_objs };
                let schema_matches =
                    filter_lc.is_empty() || schema.to_lowercase().contains(&filter_lc);
                let object_matches = objs
                    .iter()
                    .any(|o| filter_lc.is_empty() || o.name.to_lowercase().contains(&filter_lc));
                if !filter_lc.is_empty() && !schema_matches && !object_matches {
                    continue;
                }

                let expanded = should_expand_schema_row(
                    session.expanded_schemas.contains(schema),
                    !filter_lc.is_empty(),
                    object_matches,
                );
                let schema_click = schema.clone();
                let schema_menu = schema.clone();
                let schema_app = app.clone();
                rows.push(
                    h_flex()
                        .id(SharedString::from(format!("schema-{schema}")))
                        .h(px(26.))
                        .w_full()
                        .px(px(8.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|h| h.bg(p.hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_schema_expanded(schema_click.clone(), window, cx);
                        }))
                        .context_menu(move |menu, _, _| {
                            let app = schema_app.clone();
                            let sch = schema_menu.clone();
                            menu.item(xsmall_popup_item(t(Msg::RefreshSchema)).on_click(
                                move |_, window, cx| {
                                    let sch = sch.clone();
                                    app.update(cx, |this, cx| {
                                        this.refresh_schema_objects(sch, window, cx);
                                    });
                                },
                            ))
                        })
                        .child(
                            Icon::new(if expanded {
                                Lucide::ChevronDown
                            } else {
                                Lucide::ChevronRight
                            })
                            .size(px(12.))
                            .text_color(p.text_muted),
                        )
                        .child(
                            Icon::new(Lucide::Folder)
                                .size(px(12.))
                                .text_color(p.text_muted),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text)
                                .child(schema.clone()),
                        )
                        .into_any_element(),
                );

                if expanded {
                    let section_filter = if schema_matches && !object_matches {
                        ""
                    } else {
                        filter.as_str()
                    };
                    let sections = crate::gui::table_list_menu::partition_sidebar_objects(
                        objs,
                        &self.pinned_tables,
                        schema,
                        section_filter,
                    );
                    push_section(
                        t(Msg::SectionPinned),
                        &sections.pinned,
                        schema,
                        "pin",
                        true,
                        &mut rows,
                    );
                    push_section(
                        t(Msg::SectionTables),
                        &sections.tables,
                        schema,
                        "tbl",
                        true,
                        &mut rows,
                    );
                    push_section(
                        t(Msg::SectionViews),
                        &sections.views,
                        schema,
                        "vw",
                        true,
                        &mut rows,
                    );
                    push_section(
                        t(Msg::SectionMaterializedViews),
                        &sections.materialized_views,
                        schema,
                        "mv",
                        true,
                        &mut rows,
                    );
                    push_section(
                        t(Msg::SectionFunctions),
                        &sections.routines,
                        schema,
                        "fn",
                        true,
                        &mut rows,
                    );
                }
            }
            item_count = session.schema_objects.values().map(|v| v.len()).sum();
            if rows.is_empty() {
                rows.push(
                    div()
                        .px(px(12.))
                        .py(px(20.))
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(if session.current_db.is_empty() {
                            t(Msg::ChooseADatabaseAbove)
                        } else if session.schemas.is_empty() {
                            t(Msg::NoSchemasInDatabase)
                        } else if filter.is_empty() {
                            t(Msg::NoTablesInDatabase)
                        } else {
                            t(Msg::NoMatchingObjects)
                        })
                        .into_any_element(),
                );
            }
        } else {
            let db = selected_schema.clone();
            let sections = crate::gui::table_list_menu::partition_sidebar_objects(
                &session.objects,
                &self.pinned_tables,
                &db,
                &filter,
            );
            let is_pinned = |name: &str| {
                super::table_list_menu::is_table_pinned(&self.pinned_tables, &db, name)
            };
            for (title, items, section) in [
                (Msg::SectionPinned, sections.pinned, "pin"),
                (Msg::SectionTables, sections.tables, "tbl"),
                (Msg::SectionViews, sections.views, "vw"),
                (Msg::SectionMaterializedViews, sections.materialized_views, "mv"),
                (Msg::SectionRoutines, sections.routines, "fn"),
            ] {
                if items.is_empty() {
                    continue;
                }
                flat_rows.push(SidebarRow::Heading(
                    format!("{} ({})", t_str(title), items.len()).into(),
                ));
                flat_rows.extend(items.into_iter().map(|obj| SidebarRow::Object {
                    name: obj.name.as_str().into(),
                    kind: obj.kind,
                    rows_estimate: obj.rows_estimate,
                    section,
                    pinned: is_pinned(&obj.name),
                    selected: session.is_sidebar_row_selected(&db, &obj.name, obj.kind),
                }));
            }
            item_count = session.objects.len();
        }

        let db = selected_schema;
        let is_selected_pinned = selected_table
            .map(|t| self.pinned_tables.iter().any(|(d, n)| d == &db && n == t))
            .unwrap_or(false);

        let object_list = if uses_schema {
            div()
                .size_full()
                .overflow_y_scrollbar()
                .child(
                    v_flex()
                        .w_full()
                        .px(px(5.))
                        .pb(px(10.))
                        .gap(px(1.))
                        .children(rows),
                )
                .into_any_element()
        } else if flat_rows.is_empty() {
            div()
                .px(px(17.))
                .py(px(20.))
                .text_xs()
                .text_color(p.text_muted)
                .child(if session.current_db.is_empty() {
                    t(Msg::ChooseADatabaseAbove)
                } else if filter.is_empty() {
                    t(Msg::NoTablesInDatabase)
                } else {
                    t(Msg::NoMatchingObjects)
                })
                .into_any_element()
        } else {
            let scroll = &session.object_list_scroll;
            let list = uniform_list(
                "sidebar-object-list",
                flat_rows.len(),
                cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                    flat_rows[range]
                        .iter()
                        .map(|row| {
                            div()
                                .h(px(26.))
                                .w_full()
                                .child(render_sidebar_row(row, engine, &db, p, cx))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .size_full()
            .px(px(5.))
            .pb(px(10.))
            .with_sizing_behavior(ListSizingBehavior::Auto)
            .track_scroll(scroll);
            div()
                .relative()
                .size_full()
                .child(ScrollBounce::new(
                    "sidebar-object-scroll-bounce",
                    scroll,
                    list,
                ))
                .vertical_scrollbar(scroll)
                .into_any_element()
        };

        v_flex()
            .size_full()
            .bg(p.sidebar_bg)
            .child(
                div().px(px(8.)).py(px(8.)).child(
                    Input::new(&session.object_filter)
                        .with_size(CONTROL_SIZE)
                        .cleanable(true)
                        .prefix(
                            Icon::new(Lucide::Search)
                                .size(px(12.))
                                .text_color(p.text_muted),
                        ),
                ),
            )
            // Scrollable objects list (with scoped non-blocking loading indicator)
            .child(div().flex_1().min_h_0().w_full().child(loading_pane(
                "sidebar-objects-loading",
                session.loading.objects(),
                if uses_schema {
                    session.schemas.is_empty()
                } else {
                    session.objects.is_empty()
                },
                t(Msg::LoadingTables),
                p,
                object_list,
            )))
            .child(
                h_flex()
                    .h(px(30.))
                    .w_full()
                    .px(px(6.))
                    .gap(px(2.))
                    .items_center()
                    .bg(p.sidebar_bg)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        Button::new("tbl-add")
                            .disabled(!session.supports_gui_mutations())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Plus).size(px(13.)))
                            .tooltip(t(Msg::NewTable))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_add_table_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("tbl-drop")
                            .ghost()
                            .xsmall()
                            .disabled(
                                !session.supports_gui_mutations()
                                    || !session.can_perform_on_selected(ObjectAction::Drop),
                            )
                            .icon(Icon::new(Lucide::Minus).size(px(13.)))
                            .tooltip(t(Msg::DropSelectedTable))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_drop_selected_table(cx);
                            })),
                    )
                    .child(
                        Button::new("tbl-pin")
                            .ghost()
                            .xsmall()
                            .toggled(is_selected_pinned)
                            .icon(
                                Icon::new(if is_selected_pinned {
                                    Lucide::PinOff
                                } else {
                                    Lucide::Pin
                                })
                                .size(px(12.)),
                            )
                            .tooltip(t(Msg::PinUnpinSelectedTable))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_pin_selected_table(cx);
                            })),
                    )
                    .child(
                        Button::new("tbl-refresh")
                            .ghost()
                            .xsmall()
                            .loading(session.loading.objects())
                            .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                            .tooltip(t(Msg::RefreshTables))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refresh_current_database_objects(window, cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .pr(px(4.))
                            .text_size(px(11.))
                            .text_color(p.text_muted)
                            .child(tf(
                                Msg::ItemsCount,
                                &[("count", &item_count.to_string())],
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_active_view(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match session.main_tab {
            MainViewTab::Structure => self.render_structure_view(session, p, cx),
            MainViewTab::Content => self.render_content_view(session, p, cx),
            MainViewTab::Relations => self.render_relations_view(session, p, cx),
            MainViewTab::Triggers => self.render_triggers_view(session, p, cx),
            MainViewTab::TableInfo => self.render_table_info_view(session, p, cx),
            MainViewTab::CustomQuery => self.render_query_view(session, p, cx),
        }
    }

    // ─── View 1: Structure ──────────────────────────────────────────────────

    fn render_structure_view(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if session.selected_table.is_none() {
            return empty_view(t(Msg::SelectTableToInspectStructure), p);
        }
        let col_count = session
            .table_meta
            .as_ref()
            .map(|m| m.columns.len())
            .unwrap_or(0);
        let idx_count = session
            .table_meta
            .as_ref()
            .map(|m| m.indexes.len())
            .unwrap_or(0);

        let struct_loading = session.loading.structure();
        let can_edit_structure = session.can_perform_on_selected(ObjectAction::EditStructure);

        let columns_pane = v_flex()
            .size_full()
            .bg(p.window_bg)
            .child(section_header(
                t(Msg::Columns),
                Some(format!("{col_count}")),
                p,
            ))
            .child(
                div().flex_1().min_h_0().w_full().child(loading_pane(
                    "structure-cols-loading",
                    struct_loading,
                    col_count == 0,
                    t(Msg::LoadingStructure),
                    p,
                    DataTable::new(&session.structure_table)
                        .stripe(true)
                        .bordered(false)
                        .small(),
                )),
            )
            .child(
                h_flex()
                    .h(px(30.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        Button::new("str-add-col")
                            .ghost()
                            .xsmall()
                            .disabled(!session.supports_gui_mutations() || !can_edit_structure)
                            .icon(Icon::new(Lucide::Plus).size(px(12.)))
                            .label(t(Msg::AddColumn))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_add_column_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("str-edit-col")
                            .ghost()
                            .xsmall()
                            .disabled(struct_loading || !can_edit_structure)
                            .icon(Icon::new(Lucide::Pencil).size(px(12.)))
                            .label(t(Msg::Edit))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_edit_selected_column_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("str-drop-col")
                            .ghost()
                            .xsmall()
                            .disabled(!session.supports_gui_mutations() || !can_edit_structure)
                            .icon(Icon::new(Lucide::Minus).size(px(12.)))
                            .label(t(Msg::Drop))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_drop_selected_column(cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("str-refresh")
                            .ghost()
                            .xsmall()
                            .loading(struct_loading)
                            .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                            .tooltip(t(Msg::ReloadTableStructure))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reload_selected_table(window, cx);
                            })),
                    ),
            );

        let indexes_pane = v_flex()
            .size_full()
            .bg(p.window_bg)
            .child(section_header(
                t(Msg::Indexes),
                Some(format!("{idx_count}")),
                p,
            ))
            .child(
                div().flex_1().min_h_0().w_full().child(loading_pane(
                    "structure-idx-loading",
                    struct_loading,
                    idx_count == 0,
                    t(Msg::LoadingIndexes),
                    p,
                    DataTable::new(&session.index_table)
                        .stripe(true)
                        .bordered(false)
                        .small(),
                )),
            )
            .child(
                h_flex()
                    .h(px(30.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        Button::new("idx-add")
                            .ghost()
                            .xsmall()
                            .disabled(!session.supports_gui_mutations() || !can_edit_structure)
                            .icon(Icon::new(Lucide::Plus).size(px(12.)))
                            .label(t(Msg::AddIndex))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_add_index_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("idx-drop")
                            .ghost()
                            .xsmall()
                            .disabled(!session.supports_gui_mutations() || !can_edit_structure)
                            .icon(Icon::new(Lucide::Minus).size(px(12.)))
                            .label(t(Msg::Drop))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_drop_selected_index(cx);
                            })),
                    ),
            );

        div()
            .size_full()
            .child(
                v_resizable("structure-split")
                    .child(resizable_panel().child(columns_pane))
                    .child(
                        resizable_panel()
                            .size(px(210.))
                            .size_range(px(110.)..px(420.))
                            .child(indexes_pane),
                    ),
            )
            .into_any_element()
    }

    // ─── View 2: Content ────────────────────────────────────────────────────

    fn render_content_view(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if session.selected_table.is_none() {
            return empty_view(t(Msg::SelectTableToBrowseRows), p);
        }

        let offset = session.page_offset;
        let page = session.page_size;
        let loaded = session.content_table.read(cx).delegate().row_count();
        let has_prev = page > 0 && offset > 0;
        let has_next = has_next_content_page(
            offset,
            loaded,
            page,
            session.row_count.filter(|_| !session.row_count_is_estimate),
        );
        let has_filter = session.where_clause.is_some();
        let content_loading = session.loading.content();
        let selected_rows = session
            .content_table
            .read(cx)
            .delegate()
            .selected_row_count();

        let selected_cell_info = session.selected_cell.and_then(|(r, c)| {
            let col_name = session.content_columns.get(c)?;
            let val = Self::raw_cell_value(session, r, c, cx);
            let col_ty = Self::column_type_for(session, c);
            let mode = crate::gui::field_editors::detect_field_editor_mode(&val, col_ty.as_deref());
            Some((
                tf(
                    Msg::RowColumn,
                    &[("row", &(offset + r + 1).to_string()), ("column", col_name)],
                ),
                mode,
            ))
        });
        let can_edit_data = session.can_perform_on_selected(ObjectAction::EditData);
        let can_edit_rows = can_edit_data && (selected_rows > 0 || session.selected_cell.is_some());

        v_flex()
            .size_full()
            .bg(p.window_bg)
            // Sequel Ace Filter Bar: [Column] [Operator] [Value] [Filter] [Reset]
            .child(
                h_flex()
                    .h(px(36.))
                    .w_full()
                    .px(px(10.))
                    .gap(px(6.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        Icon::new(Lucide::Funnel)
                            .size(px(12.))
                            .text_color(if has_filter { p.accent } else { p.text_muted }),
                    )
                    .child(
                        div().w(px(155.)).child(
                            Select::new(&session.filter_col_select)
                                .with_size(CONTROL_SIZE)
                                .placeholder(t(Msg::ColumnOrWhere))
                                .menu_width(px(180.)),
                        ),
                    )
                    .child(
                        div().w(px(112.)).child(
                            Select::new(&session.filter_op_select)
                                .with_size(CONTROL_SIZE)
                                .menu_width(px(130.)),
                        ),
                    )
                    .child(
                        div().flex_1().min_w(px(120.)).child(
                            Input::new(&session.content_filter_value)
                                .with_size(CONTROL_SIZE)
                                .cleanable(true),
                        ),
                    )
                    .child(
                        Button::new("cnt-filter-apply")
                            .primary()
                            .xsmall()
                            .loading(content_loading)
                            .label(t(Msg::Filter))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_content_filter(window, cx);
                            })),
                    )
                    .when(has_filter, |el| {
                        el.child(
                            Button::new("cnt-filter-reset")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::RotateCcw).size(px(12.)))
                                .label(t(Msg::Reset))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_content_filter(window, cx);
                                })),
                        )
                    }),
            )
            // Main Virtualized DataTable (scoped non-blocking loading indicator)
            .child({
                let stop = (content_loading && session.active_cancel.is_some()).then(|| {
                    Button::new("cnt-stop-query")
                        .ghost()
                        .xsmall()
                        .icon(
                            Icon::new(Lucide::CircleStop)
                                .size(px(12.))
                                .text_color(p.danger),
                        )
                        .label(t(Msg::StopQuery))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_active_work(window, cx);
                        }))
                        .into_any_element()
                });
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(loading_pane_with_action(
                        "content-rows-loading",
                        content_loading,
                        loaded == 0,
                        t(Msg::LoadingRows),
                        p,
                        stop,
                        DataTable::new(&session.content_table)
                            .stripe(true)
                            .bordered(false)
                            .small(),
                    ))
            })
            // Inline Cell Inspector / Editor bar (appears when a cell is selected — full width!)
            .when_some(selected_cell_info, |el, (label, mode)| {
                let (expand_icon, badge) = match mode {
                    crate::gui::field_editors::FieldEditorMode::Json => {
                        (Lucide::Braces, Some("JSON"))
                    }
                    crate::gui::field_editors::FieldEditorMode::Hex => {
                        (Lucide::Binary, Some("BLOB"))
                    }
                    crate::gui::field_editors::FieldEditorMode::Image => {
                        (Lucide::Image, Some("IMG"))
                    }
                    crate::gui::field_editors::FieldEditorMode::Geometry => {
                        (Lucide::MapPin, Some("GEOM"))
                    }
                    crate::gui::field_editors::FieldEditorMode::Text => (Lucide::Maximize2, None),
                };
                el.child(
                    h_flex()
                        .h(px(34.))
                        .w_full()
                        .px(px(10.))
                        .gap(px(6.))
                        .items_center()
                        .bg(p.surface_subtle)
                        .border_t_1()
                        .border_color(p.border)
                        .child(
                            div()
                                .max_w(px(170.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child(label),
                        )
                        .when_some(badge, |el, tag| {
                            el.child(
                                Button::new("cell-mode-badge")
                                    .outline()
                                    .xsmall()
                                    .icon(Icon::new(expand_icon).size(px(11.)))
                                    .label(tag)
                                    .tooltip(t(Msg::OpenFieldEditor))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_selected_cell_editor(window, cx);
                                    })),
                            )
                        })
                        .child(
                            div().flex_1().min_w(px(140.)).child(
                                Input::new(&session.cell_edit_input).with_size(CONTROL_SIZE),
                            ),
                        )
                        .child(
                            Button::new("cell-save")
                                .primary()
                                .xsmall()
                                .disabled(!session.can_edit_content() || !can_edit_data)
                                .label(t(Msg::Save))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_inline_cell_edit(false, window, cx);
                                })),
                        )
                        .child(
                            Button::new("cell-null")
                                .outline()
                                .xsmall()
                                .disabled(!session.can_edit_content() || !can_edit_data)
                                .label("NULL")
                                .tooltip(t(Msg::SetCellToNull))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_inline_cell_edit(true, window, cx);
                                })),
                        )
                        .child(
                            Button::new("cell-expand")
                                .disabled(!session.can_edit_content())
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(expand_icon).size(px(12.)))
                                .tooltip(t(Msg::OpenFieldEditor))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_selected_cell_editor(window, cx);
                                })),
                        )
                        .child(
                            Button::new("cell-edit-row")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::Pencil).size(px(12.)))
                                .tooltip(t(Msg::EditRow))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_edit_row_modal(window, cx);
                                })),
                        )
                        .child(
                            Button::new("cell-copy")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::Copy).size(px(12.)))
                                .tooltip(t(Msg::CopyCellValue))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_selected_cell(cx);
                                })),
                        ),
                )
            })
            // Minimalist Sequel Ace Content Footer: Row ops + Pagination
            .child(
                h_flex()
                    .h(px(30.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        Button::new("cnt-add-row")
                            .ghost()
                            .xsmall()
                            .disabled(!session.can_edit_content() || !can_edit_data)
                            .icon(Icon::new(Lucide::Plus).size(px(13.)))
                            .tooltip(t(Msg::InsertRow))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_insert_row_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("cnt-edit-row")
                            .ghost()
                            .xsmall()
                            .disabled(!can_edit_rows)
                            .icon(Icon::new(Lucide::Pencil).size(px(12.)))
                            .label(if selected_rows > 1 {
                                t(Msg::BatchEditRows)
                            } else {
                                t(Msg::EditRow)
                            })
                            .tooltip(if selected_rows > 1 {
                                t(Msg::BatchEditRows)
                            } else {
                                t(Msg::EditRow)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_edit_row_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("cnt-select-all")
                            .ghost()
                            .xsmall()
                            .label(t(Msg::SelectAll))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.select_all_content_rows(window, cx);
                            })),
                    )
                    .child(
                        Button::new("cnt-del-row")
                            .ghost()
                            .xsmall()
                            .disabled(selected_rows == 0 || !session.can_edit_content())
                            .icon(Icon::new(Lucide::Minus).size(px(13.)))
                            .tooltip(t(Msg::Delete))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.request_delete_content_rows(window, cx);
                            })),
                    )
                    .child(
                        Button::new("cnt-dup-row")
                            .disabled(!session.can_edit_content())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Copy).size(px(12.)))
                            .tooltip(t(Msg::DuplicateSelectedRow))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.duplicate_selected_row(window, cx);
                            })),
                    )
                    .child(
                        Button::new("cnt-copy-insert")
                            .ghost()
                            .xsmall()
                            .label(t(Msg::CopySql))
                            .tooltip(t(Msg::CopyRowAsInsert))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_selected_row_as_insert(cx);
                            })),
                    )
                    .child(
                        Button::new("cnt-refresh")
                            .ghost()
                            .xsmall()
                            .loading(content_loading)
                            .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                            .tooltip(t(Msg::ReloadContent))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.load_content_page(offset, window, cx);
                            })),
                    )
                    .when(selected_rows > 0, |el| {
                        el.child(div().text_size(px(11.)).text_color(p.text_muted).child(tf(
                            Msg::QueryRowsSelected,
                            &[("count", &selected_rows.to_string())],
                        )))
                    })
                    .child(div().flex_1())
                    // Page size selector
                    .child(
                        Button::new("cnt-limit")
                            .ghost()
                            .xsmall()
                            .label(if page == 0 {
                                t(Msg::UnlimitedRows)
                            } else {
                                tf(Msg::LimitPage, &[("page", &page.to_string())]).into()
                            })
                            .tooltip(t(Msg::SettingsTitle))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_settings(cx);
                            })),
                    )
                    .child(div().w(px(1.)).h(px(14.)).bg(p.hairline))
                    // Pagination controls
                    .child(
                        Button::new("cnt-prev")
                            .ghost()
                            .xsmall()
                            .disabled(!has_prev || content_loading)
                            .icon(Icon::new(Lucide::ChevronLeft).size(px(13.)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.load_content_page(offset.saturating_sub(page), window, cx);
                            })),
                    )
                    .child(
                        div()
                            .px(px(6.))
                            .text_size(px(11.))
                            .text_color(p.text_secondary)
                            .child(content_row_range(offset, loaded, session.row_count)),
                    )
                    .child(
                        Button::new("cnt-next")
                            .ghost()
                            .xsmall()
                            .disabled(!has_next || content_loading)
                            .icon(Icon::new(Lucide::ChevronRight).size(px(13.)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.load_content_page(offset + page, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    // ─── View 3: Relations ──────────────────────────────────────────────────

    fn render_relations_view(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if session.selected_table.is_none() {
            return empty_view(t(Msg::SelectTableForRelations), p);
        }
        let count = session
            .table_meta
            .as_ref()
            .map(|m| m.foreign_keys.len())
            .unwrap_or(0);
        let struct_loading = session.loading.structure();

        v_flex()
            .size_full()
            .bg(p.window_bg)
            .child(section_header(
                t(Msg::ForeignKeyRelations),
                Some(format!("{count}")),
                p,
            ))
            .child(
                div().flex_1().min_h_0().w_full().child(loading_pane(
                    "relations-loading",
                    struct_loading,
                    count == 0,
                    t(Msg::LoadingRelations),
                    p,
                    DataTable::new(&session.relation_table)
                        .stripe(true)
                        .bordered(false)
                        .small(),
                )),
            )
            .child(
                h_flex()
                    .h(px(30.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        Button::new("rel-add")
                            .disabled(!session.supports_gui_mutations())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Plus).size(px(12.)))
                            .label(t(Msg::AddRelation))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_add_foreign_key_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("rel-drop")
                            .disabled(!session.supports_gui_mutations())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Minus).size(px(12.)))
                            .label(t(Msg::Drop))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_drop_selected_relation(cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("rel-refresh")
                            .ghost()
                            .xsmall()
                            .loading(struct_loading)
                            .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reload_selected_table(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    // ─── View 4: Triggers ───────────────────────────────────────────────────

    fn render_triggers_view(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if session.selected_table.is_none() {
            return empty_view(t(Msg::SelectTableForTriggers), p);
        }
        let selected_stmt = session
            .selected_trigger_row
            .and_then(|i| session.triggers.get(i))
            .map(|t| t.statement.clone())
            .unwrap_or_else(|| t_str(Msg::SelectTriggerToViewDefinition).to_string());
        let struct_loading = session.loading.structure();

        let top = v_flex()
            .size_full()
            .bg(p.window_bg)
            .child(section_header(
                t(Msg::TabTriggers),
                Some(format!("{}", session.triggers.len())),
                p,
            ))
            .child(
                div().flex_1().min_h_0().w_full().child(loading_pane(
                    "triggers-loading",
                    struct_loading,
                    session.triggers.is_empty(),
                    t(Msg::LoadingTriggers),
                    p,
                    DataTable::new(&session.trigger_table)
                        .stripe(true)
                        .bordered(false)
                        .small(),
                )),
            )
            .child(
                h_flex()
                    .h(px(30.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        Button::new("trg-add")
                            .disabled(!session.supports_gui_mutations())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Plus).size(px(12.)))
                            .label(t(Msg::AddTrigger))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_add_trigger_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("trg-drop")
                            .disabled(!session.supports_gui_mutations())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Minus).size(px(12.)))
                            .label(t(Msg::Drop))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_drop_selected_trigger(cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("trg-refresh")
                            .ghost()
                            .xsmall()
                            .loading(struct_loading)
                            .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reload_selected_table(window, cx);
                            })),
                    ),
            );

        let preview = v_flex()
            .size_full()
            .bg(p.window_bg)
            .child(section_header(t(Msg::TriggerStatement), None, p))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(12.))
                    .bg(p.code_bg)
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .text_xs()
                            .font_family("Menlo")
                            .text_color(p.text)
                            .child(selected_stmt),
                    ),
            );

        div()
            .size_full()
            .child(
                v_resizable("triggers-split")
                    .child(resizable_panel().child(top))
                    .child(
                        resizable_panel()
                            .size(px(170.))
                            .size_range(px(90.)..px(360.))
                            .child(preview),
                    ),
            )
            .into_any_element()
    }

    // ─── View 5: Table Info ─────────────────────────────────────────────────

    fn render_table_info_view(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let struct_loading = session.loading.structure();
        let Some(meta) = &session.table_meta else {
            if session.selected_table.is_some() && struct_loading {
                return loading_pane_empty("table-info-loading", t(Msg::LoadingTableInfo), p);
            }
            return empty_view(t(Msg::SelectTableForTableInfo), p);
        };
        let is_sqlite = session.info.engine == ace_core::EngineKind::Sqlite;
        let create_sql = meta.create_sql.clone().unwrap_or_else(|| "—".into());
        let create_sql_copy = create_sql.clone();
        let row_count_text = session.row_count_label();

        let content = div()
            .size_full()
            .bg(p.window_bg)
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(860.))
                    .p(px(20.))
                    .gap(px(16.))
                    // Header + quick maintenance actions
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .pb(px(10.))
                            .border_b_1()
                            .border_color(p.hairline)
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text)
                                            .child(meta.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.text_muted)
                                            .child(format!("{}.{}", meta.database, meta.name)),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(
                                        Button::new("info-rename")
                                            .outline()
                                            .xsmall()
                                            .disabled(
                                                !session.supports_gui_mutations()
                                                    || !session.can_perform_on_selected(
                                                        ObjectAction::Rename,
                                                    ),
                                            )
                                            .label(t(Msg::RenameEllipsis))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_rename_table_modal(window, cx);
                                            })),
                                    )
                                    .when(!is_sqlite && session.supports_gui_mutations(), |el| {
                                        let can_maint = session
                                            .can_perform_on_selected(ObjectAction::EditStructure);
                                        el.child(
                                            Button::new("info-optimize")
                                                .outline()
                                                .xsmall()
                                                .disabled(!can_maint)
                                                .label(t(Msg::Optimize))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.run_table_maintenance(
                                                        "OPTIMIZE TABLE",
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("info-analyze")
                                                .outline()
                                                .xsmall()
                                                .disabled(!can_maint)
                                                .label(t(Msg::Analyze))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.run_table_maintenance(
                                                        "ANALYZE TABLE",
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("info-check")
                                                .outline()
                                                .xsmall()
                                                .disabled(!can_maint)
                                                .label(t(Msg::Check))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.run_table_maintenance(
                                                        "CHECK TABLE",
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new("info-truncate")
                                            .danger()
                                            .xsmall()
                                            .disabled(
                                                !session.supports_gui_mutations()
                                                    || !session.can_perform_on_selected(
                                                        ObjectAction::Truncate,
                                                    ),
                                            )
                                            .label(t(Msg::TruncateEllipsis))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.request_truncate_selected_table(cx);
                                            })),
                                    ),
                            ),
                    )
                    // Metadata card
                    .child(
                        v_flex()
                            .w_full()
                            .rounded(px(8.))
                            .bg(p.card_bg)
                            .border_1()
                            .border_color(p.border)
                            .p(px(14.))
                            .gap(px(8.))
                            .child(info_kv(
                                t(Msg::Engine),
                                meta.engine.as_deref().unwrap_or("—"),
                                p,
                            ))
                            .child(info_kv(
                                t(Msg::Encoding),
                                meta.charset.as_deref().unwrap_or("—"),
                                p,
                            ))
                            .child(info_kv(
                                t(Msg::Collation),
                                meta.collation.as_deref().unwrap_or("—"),
                                p,
                            ))
                            .child(info_kv(t(Msg::RowCount), &row_count_text, p))
                            .child(info_kv(t(Msg::Columns), &meta.columns.len().to_string(), p))
                            .child(info_kv(t(Msg::Indexes), &meta.indexes.len().to_string(), p))
                            .child(info_kv(
                                t(Msg::AutoIncrement),
                                &meta
                                    .auto_increment
                                    .map(|n| n.to_string())
                                    .unwrap_or_else(|| "—".into()),
                                p,
                            ))
                            .when(!is_sqlite && session.supports_gui_mutations(), |el| {
                                el.child(
                                    h_flex()
                                        .w_full()
                                        .pt(px(4.))
                                        .gap(px(8.))
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(120.))
                                                .text_xs()
                                                .text_color(p.text_muted)
                                                .child(t(Msg::Comment)),
                                        )
                                        .child(
                                            div().flex_1().child(
                                                Input::new(&session.table_comment_input)
                                                    .with_size(CONTROL_SIZE),
                                            ),
                                        )
                                        .child(
                                            Button::new("info-save-comment")
                                                .outline()
                                                .xsmall()
                                                .label(t(Msg::Save))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.save_table_comment(window, cx);
                                                })),
                                        ),
                                )
                            }),
                    )
                    // CREATE TABLE syntax box
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_secondary)
                                            .child(t(Msg::TableCreateSyntax)),
                                    )
                                    .child(
                                        Button::new("info-copy-ddl")
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(Lucide::Copy).size(px(12.)))
                                            .label(t(Msg::CopySyntax))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    create_sql_copy.clone(),
                                                ));
                                                this.set_session_status(
                                                    t_str(Msg::CopiedCreateSyntax),
                                                    cx,
                                                );
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .p(px(14.))
                                    .rounded(px(8.))
                                    .bg(p.code_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family("Menlo")
                                            .text_color(p.text)
                                            .child(create_sql),
                                    ),
                            ),
                    ),
            );

        loading_pane(
            "table-info-refresh",
            struct_loading,
            false,
            t(Msg::RefreshingTableInfo),
            p,
            content,
        )
    }

    // ─── View 6: Custom Query ───────────────────────────────────────────────

    fn render_query_view(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let drawer_open = session.query_drawer_open;
        let drawer_tab = session.query_drawer;
        let result_count = session.query_results.len();
        let active_res = session.active_result_idx;
        let query_error = session.query_error.clone();
        let query_msg = session.query_message.clone();
        let query_loading = session.loading.query();
        let selected_rows = session
            .query_result_table
            .read(cx)
            .delegate()
            .selected_row_count();
        let has_result_rows = session
            .query_results
            .get(session.active_result_idx)
            .is_some_and(|r| !r.rows.is_empty());

        let editor_pane = v_flex()
            .size_full()
            .bg(p.window_bg)
            // Query Toolbar
            .child(
                h_flex()
                    .h(px(34.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        Button::new("qry-run-sel")
                            .primary()
                            .xsmall()
                            .loading(query_loading)
                            .icon(Icon::new(Lucide::Play).size(px(11.)))
                            .label(t(Msg::RunCurrent))
                            .tooltip(if cfg!(target_os = "macos") {
                                tf(
                                    Msg::RunSelectedSqlAtCursor,
                                    &[
                                        ("primary", &mod_shortcut("Enter")),
                                        ("secondary", &mod_shortcut("R")),
                                    ],
                                )
                            } else {
                                tf(
                                    Msg::RunSelectedSqlAtCursorF5,
                                    &[
                                        ("primary", &mod_shortcut("Enter")),
                                        ("secondary", &mod_shortcut("R")),
                                    ],
                                )
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_custom_query(true, window, cx);
                            })),
                    )
                    .child(
                        Button::new("qry-run-all")
                            .outline()
                            .xsmall()
                            .disabled(query_loading)
                            .icon(Icon::new(Lucide::CirclePlay).size(px(12.)))
                            .label(t(Msg::RunAll))
                            .tooltip(tf(
                                Msg::RunAllQueriesInEditor,
                                &[
                                    ("primary", &mod_shortcut("Shift+R")),
                                    ("secondary", &mod_shortcut("Shift+Enter")),
                                ],
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_custom_query(false, window, cx);
                            })),
                    )
                    .when_some(session.query_cancel.as_ref(), |toolbar, cancel| {
                        toolbar.child(
                            Button::new("qry-stop")
                                .outline()
                                .xsmall()
                                .label(t(Msg::StopQuery))
                                .disabled(cancel.is_cancelled())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_editor_query(cx);
                                })),
                        )
                    })
                    .child(div().w(px(1.)).h(px(16.)).bg(p.hairline))
                    .child(
                        Button::new("qry-format")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Sparkles).size(px(12.)))
                            .label(t(Msg::Format))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.format_query_editor(window, cx);
                            })),
                    )
                    .child(
                        Button::new("qry-explain")
                            .disabled(query_loading || !session.conn.capabilities().explain)
                            .ghost()
                            .xsmall()
                            .label("EXPLAIN")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.explain_query(window, cx);
                            })),
                    )
                    .child(
                        Button::new("qry-save-fav")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Bookmark).size(px(12.)))
                            .label(t(Msg::Save))
                            .tooltip(t(Msg::SaveQueryToFavorites))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_save_query_favorite_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("qry-clear")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Trash).size(px(12.)))
                            .tooltip(t(Msg::ClearEditor))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_query_editor(window, cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(if query_loading {
                        let can_stop = session.active_cancel.is_some();
                        loading_inline_with_action(
                            t(Msg::RunningQuery),
                            p,
                            can_stop.then(|| {
                                Button::new("qry-stop")
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(Lucide::CircleStop)
                                            .size(px(12.))
                                            .text_color(p.danger),
                                    )
                                    .label(t(Msg::StopQuery))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel_active_work(window, cx);
                                    }))
                                    .into_any_element()
                            }),
                        )
                    } else {
                        div()
                            .text_size(px(11.))
                            .text_color(if query_error.is_some() {
                                p.danger
                            } else {
                                p.text_muted
                            })
                            .child(query_msg)
                            .into_any_element()
                    })
                    .child(
                        Button::new("qry-drawer-toggle")
                            .ghost()
                            .xsmall()
                            .toggled(drawer_open)
                            .icon(Icon::new(Lucide::Clock).size(px(12.)))
                            .label(t(Msg::History))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(s) = this.active_tab_mut().session.as_mut() {
                                    s.query_drawer_open = !s.query_drawer_open;
                                }
                                cx.notify();
                            })),
                    ),
            )
            // Multi-line SQL Code Editor with syntax highlighting & line numbers
            .child(
                div().flex_1().min_h_0().w_full().child(
                    Editor::new(&session.query_editor)
                        .h_full()
                        .bordered(false)
                        .small(),
                ),
            );

        let result_pane = v_flex()
            .size_full()
            .bg(p.window_bg)
            // Multiple result set switcher if >1 result set
            .when(result_count > 1, |el| {
                el.child(
                    h_flex()
                        .h(px(26.))
                        .w_full()
                        .px(px(8.))
                        .gap(px(4.))
                        .items_center()
                        .bg(p.toolbar_bg)
                        .border_b_1()
                        .border_color(p.border)
                        .children((0..result_count).map(|i| {
                            let is_act = i == active_res;
                            let rows_n = session.query_results[i].rows.len();
                            div()
                                .id(SharedString::from(format!("qres-tab-{i}")))
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .text_size(px(11.))
                                .when(is_act, |b| {
                                    b.bg(p.accent_subtle)
                                        .text_color(p.accent)
                                        .font_weight(FontWeight::MEDIUM)
                                })
                                .when(!is_act, |b| {
                                    b.text_color(p.text_muted).hover(|h| h.bg(p.hover_bg))
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_query_result_set(i, window, cx);
                                }))
                                .child(tf(
                                    Msg::ResultN,
                                    &[("n", &(i + 1).to_string()), ("rows", &rows_n.to_string())],
                                ))
                        })),
                )
            })
            .child(if let Some(err) = query_error {
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(
                        div().w_full().p(px(16.)).child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .p(px(12.))
                                .gap(px(8.))
                                .items_start()
                                .rounded(px(8.))
                                .bg(p.danger_subtle)
                                .border_1()
                                .border_color(p.danger)
                                .child(
                                    div().flex_shrink_0().child(
                                        Icon::new(Lucide::CircleAlert)
                                            .size(px(15.))
                                            .text_color(p.danger),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_xs()
                                        .font_family("Menlo")
                                        .text_color(p.danger)
                                        .child(err),
                                ),
                        ),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(has_result_rows, |el| {
                        el.child(
                            h_flex()
                                .h(px(28.))
                                .w_full()
                                .px(px(8.))
                                .gap(px(6.))
                                .items_center()
                                .bg(p.toolbar_bg)
                                .border_b_1()
                                .border_color(p.border)
                                .child(
                                    Button::new("qres-select-all")
                                        .ghost()
                                        .xsmall()
                                        .label(t(Msg::SelectAll))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.select_all_query_result_rows(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("qres-delete")
                                        .ghost()
                                        .xsmall()
                                        .disabled(
                                            selected_rows == 0 || !session.supports_gui_mutations(),
                                        )
                                        .icon(Icon::new(Lucide::Trash).size(px(11.)))
                                        .label(t(Msg::Delete))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.request_delete_query_result_rows(window, cx);
                                        })),
                                )
                                .child(div().flex_1())
                                .when(selected_rows > 0, |el| {
                                    el.child(
                                        div().text_size(px(11.)).text_color(p.text_muted).child(
                                            tf(
                                                Msg::QueryRowsSelected,
                                                &[("count", &selected_rows.to_string())],
                                            ),
                                        ),
                                    )
                                }),
                        )
                    })
                    .child(loading_pane(
                        "query-result-loading",
                        query_loading,
                        result_count == 0,
                        "Running query…",
                        p,
                        DataTable::new(&session.query_result_table)
                            .stripe(true)
                            .bordered(false)
                            .small(),
                    ))
                    .into_any_element()
            });

        let main_query_split = v_resizable("query-editor-split")
            .child(
                resizable_panel()
                    .size(px(230.))
                    .size_range(px(100.)..px(520.))
                    .child(editor_pane),
            )
            .child(resizable_panel().child(result_pane));

        if !drawer_open {
            return div().size_full().child(main_query_split).into_any_element();
        }

        let drawer = v_flex()
            .size_full()
            .bg(p.sidebar_bg)
            // Drawer tabs: History | Favorites
            .child(
                h_flex()
                    .h(px(34.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        Button::new("qdr-hist")
                            .ghost()
                            .xsmall()
                            .toggled(drawer_tab == QueryDrawerTab::History)
                            .label(t(Msg::History))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(s) = this.active_tab_mut().session.as_mut() {
                                    s.query_drawer = QueryDrawerTab::History;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("qdr-favs")
                            .ghost()
                            .xsmall()
                            .toggled(drawer_tab == QueryDrawerTab::Favorites)
                            .label(t(Msg::Favorites))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(s) = this.active_tab_mut().session.as_mut() {
                                    s.query_drawer = QueryDrawerTab::Favorites;
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .when(
                        drawer_tab == QueryDrawerTab::History && !self.query_history.is_empty(),
                        |el| {
                            el.child(
                                Button::new("qdr-clear-hist")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(Lucide::Trash).size(px(11.)))
                                    .tooltip(t(Msg::ClearQueryHistory))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_query_history(cx);
                                    })),
                            )
                        },
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .w_full()
                            .p(px(6.))
                            .gap(px(4.))
                            .children(match drawer_tab {
                                QueryDrawerTab::History => self
                                    .query_history
                                    .iter()
                                    .take(50)
                                    .map(|entry| {
                                        let sql = entry.sql.clone();
                                        let preview = one_line_trim(&sql, 80);
                                        let ok = entry.success;
                                        let ms = entry.duration_ms;
                                        let entry_id = entry.id;
                                        v_flex()
                                            .id(SharedString::from(format!("qhist-{}", entry.id)))
                                            .w_full()
                                            .p(px(7.))
                                            .gap(px(2.))
                                            .rounded(px(5.))
                                            .bg(p.card_bg)
                                            .border_1()
                                            .border_color(p.hairline)
                                            .cursor_pointer()
                                            .hover(|h| h.border_color(p.accent))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.load_sql_into_editor(sql.clone(), window, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .gap(px(5.))
                                                    .items_center()
                                                    .child(
                                                        Icon::new(if ok {
                                                            Lucide::CircleCheck
                                                        } else {
                                                            Lucide::CircleX
                                                        })
                                                        .size(px(11.))
                                                        .text_color(if ok {
                                                            p.success
                                                        } else {
                                                            p.danger
                                                        }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .text_size(px(10.))
                                                            .text_color(p.text_muted)
                                                            .child(format!("{ms} ms")),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "qhist-del-{entry_id}"
                                                            )))
                                                            .p(px(2.))
                                                            .rounded(px(3.))
                                                            .hover(|h| h.bg(p.hover_bg))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.delete_query_history_entry(
                                                                    entry_id, cx,
                                                                );
                                                                },
                                                            ))
                                                            .child(
                                                                Icon::new(Lucide::Trash)
                                                                    .size(px(10.))
                                                                    .text_color(p.text_muted),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .font_family("Menlo")
                                                    .text_color(p.text)
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .child(preview),
                                            )
                                            .into_any_element()
                                    })
                                    .collect::<Vec<_>>(),
                                QueryDrawerTab::Favorites => self
                                    .query_favorites
                                    .iter()
                                    .map(|fav| {
                                        let sql = fav.sql.clone();
                                        let fav_id = fav.id;
                                        let preview = one_line_trim(&sql, 70);
                                        v_flex()
                                            .id(SharedString::from(format!("qfav-{}", fav.id)))
                                            .w_full()
                                            .p(px(7.))
                                            .gap(px(2.))
                                            .rounded(px(5.))
                                            .bg(p.card_bg)
                                            .border_1()
                                            .border_color(p.hairline)
                                            .cursor_pointer()
                                            .hover(|h| h.border_color(p.accent))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.load_sql_into_editor(sql.clone(), window, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(p.text)
                                                            .child(fav.name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "qfav-del-{fav_id}"
                                                            )))
                                                            .p(px(2.))
                                                            .rounded(px(3.))
                                                            .hover(|h| h.bg(p.hover_bg))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.delete_query_favorite(
                                                                        fav_id, cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(
                                                                Icon::new(Lucide::Trash)
                                                                    .size(px(11.))
                                                                    .text_color(p.text_muted),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .font_family("Menlo")
                                                    .text_color(p.text_muted)
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .child(preview),
                                            )
                                            .into_any_element()
                                    })
                                    .collect::<Vec<_>>(),
                            }),
                    ),
            );

        div()
            .size_full()
            .child(
                h_resizable("query-drawer-split")
                    .child(resizable_panel().child(main_query_split))
                    .child(
                        resizable_panel()
                            .size(px(250.))
                            .size_range(px(180.)..px(420.))
                            .child(drawer),
                    ),
            )
            .into_any_element()
    }

    // ─── Bottom Collapsible SQL Console (Sequel Ace Signature Feature) ──────

    fn render_console_drawer(
        &self,
        session: &WorkspaceSession,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filter = session
            .console_filter
            .read(cx)
            .value()
            .to_string()
            .to_lowercase();
        let entries = session.console.snapshot();
        let filtered: Vec<_> = entries
            .into_iter()
            .rev()
            .filter(|e| {
                filter.is_empty()
                    || e.sql.to_lowercase().contains(&filter)
                    || e.database.to_lowercase().contains(&filter)
                    || e.error
                        .as_deref()
                        .map(|er| er.to_lowercase().contains(&filter))
                        .unwrap_or(false)
            })
            .collect();

        v_flex()
            .size_full()
            .bg(p.code_bg)
            .child(
                h_flex()
                    .h(px(30.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .bg(p.toolbar_bg)
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        Icon::new(Lucide::SquareTerminal)
                            .size(px(12.))
                            .text_color(p.text_muted),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(tf(
                                Msg::SqlConsoleCount,
                                &[("count", &filtered.len().to_string())],
                            )),
                    )
                    .child(
                        div()
                            .w(px(200.))
                            .child(Input::new(&session.console_filter).xsmall().cleanable(true)),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("con-copy")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Copy).size(px(12.)))
                            .label(t(Msg::Copy))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(s) = this.active_tab().session.as_ref() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        s.console.as_text(),
                                    ));
                                }
                            })),
                    )
                    .child(
                        Button::new("con-clear")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Trash).size(px(12.)))
                            .label(t(Msg::Clear))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(s) = this.active_tab().session.as_ref() {
                                    s.console.clear();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("con-close")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::X).size(px(12.)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_console(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(v_flex().w_full().p(px(8.)).gap(px(4.)).children(
                        filtered.into_iter().map(|entry| {
                            let entry = Rc::new(entry);
                            let ts = entry.timestamp.format("%H:%M:%S").to_string();
                            let has_err = entry.error.is_some();
                            let entry_to_open = entry.clone();
                            let entry_to_copy = entry.clone();
                            v_flex()
                                .id(SharedString::from(format!("con-row-{}", entry.id)))
                                .w_full()
                                .px(px(8.))
                                .py(px(5.))
                                .gap(px(2.))
                                .rounded(px(4.))
                                .when(has_err, |el| el.bg(p.danger_subtle))
                                .hover(|h| h.bg(p.hover_bg))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.load_sql_into_editor(
                                        entry_to_open.sql.clone(),
                                        window,
                                        cx,
                                    );
                                    this.set_main_tab(MainViewTab::CustomQuery, cx);
                                }))
                                .context_menu(move |menu, _, _| {
                                    let record = entry_to_copy.as_text();
                                    menu.item(PopupMenuItem::new(t(Msg::Copy)).on_click(
                                        move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                record.clone(),
                                            ));
                                        },
                                    ))
                                })
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(px(10.))
                                                .text_color(p.text_disabled)
                                                .child(ts),
                                        )
                                        .when(!entry.database.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_size(px(10.))
                                                    .text_color(p.accent)
                                                    .child(entry.database.clone()),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(px(10.))
                                                .text_color(p.text_muted)
                                                .child(format!("{} ms", entry.duration_ms)),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_family("Menlo")
                                        .text_color(p.text)
                                        .child(entry.sql.clone()),
                                )
                                .when_some(entry.error.clone(), |el, err| {
                                    el.child(
                                        div().text_size(px(11.)).text_color(p.danger).child(err),
                                    )
                                })
                        }),
                    )),
            )
            .into_any_element()
    }
}

fn tab_icon(tab: MainViewTab) -> Lucide {
    match tab {
        MainViewTab::Structure => Lucide::Columns3,
        MainViewTab::Content => Lucide::Table,
        MainViewTab::Relations => Lucide::Link2,
        MainViewTab::Triggers => Lucide::Zap,
        MainViewTab::TableInfo => Lucide::Info,
        MainViewTab::CustomQuery => Lucide::Terminal,
    }
}

fn section_header(title: impl Into<SharedString>, count: Option<String>, p: Palette) -> AnyElement {
    let title: SharedString = title.into();
    h_flex()
        .h(px(28.))
        .w_full()
        .px(px(10.))
        .gap(px(6.))
        .items_center()
        .bg(p.header_bg)
        .border_b_1()
        .border_color(p.border)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(title),
        )
        .when_some(count, |el, c| {
            el.child(
                div()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(p.surface_subtle)
                    .text_size(px(10.))
                    .text_color(p.text_muted)
                    .child(c),
            )
        })
        .into_any_element()
}

fn empty_view(msg: impl Into<SharedString>, p: Palette) -> AnyElement {
    let msg: SharedString = msg.into();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .bg(p.window_bg)
        .child(
            Icon::new(Lucide::Table2)
                .size(px(24.))
                .text_color(p.text_disabled),
        )
        .child(div().text_xs().text_color(p.text_muted).child(msg))
        .into_any_element()
}

fn info_kv(k: impl Into<SharedString>, v: &str, p: Palette) -> AnyElement {
    let k: SharedString = k.into();
    h_flex()
        .w_full()
        .gap(px(8.))
        .items_center()
        .child(
            div()
                .w(px(120.))
                .text_xs()
                .text_color(p.text_muted)
                .child(k),
        )
        .child(
            div()
                .flex_1()
                .text_xs()
                .text_color(p.text)
                .child(v.to_string()),
        )
        .into_any_element()
}

fn format_compact_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn one_line_trim(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        format!("{}…", flat.chars().take(max).collect::<String>())
    } else {
        flat
    }
}

/// PopupMenu hardcodes .text_sm() and has no Sizable impl in gpui-component
/// 0.10, so the default menu is one step larger than Ace chrome (CONTROL_SIZE
/// is Size::XSmall, mapped to text_xs). Render item labels with that control size.
fn xsmall_popup_item(label: impl Into<SharedString>) -> PopupMenuItem {
    let label = label.into();
    let shown = label.clone();
    PopupMenuItem::element(move |_, _| div().button_text_size(CONTROL_SIZE).child(shown.clone()))
}

fn toolbar_menu_item(
    label: impl Into<SharedString>,
    icon: Lucide,
    app: Entity<AceApp>,
    f: impl Fn(&mut AceApp, &mut Window, &mut Context<AceApp>) + 'static,
) -> PopupMenuItem {
    xsmall_popup_item(label)
        .icon(Icon::new(icon).size(px(13.)))
        .on_click(move |_, window, cx| {
            app.update(cx, |this, cx| f(this, window, cx));
        })
}

fn should_expand_schema_row(
    is_expanded: bool,
    filter_active: bool,
    object_matches: bool,
) -> bool {
    is_expanded || (filter_active && object_matches)
}

fn table_list_context_menu(
    menu: gpui_kit::component::menu::PopupMenu,
    window: &mut Window,
    cx: &mut Context<gpui_kit::component::menu::PopupMenu>,
    app: Entity<AceApp>,
    engine: EngineKind,
    database: String,
    table: String,
    kind: ObjectKind,
    is_pinned: bool,
) -> gpui_kit::component::menu::PopupMenu {
    let supports_mutations = app
        .read(cx)
        .active_tab()
        .session
        .as_ref()
        .is_some_and(WorkspaceSession::supports_gui_mutations);
    let can_browse = object_allows(engine, Some(kind), ObjectAction::BrowseData);
    let can_rename = supports_mutations && object_allows(engine, Some(kind), ObjectAction::Rename);
    let can_duplicate = object_allows(engine, Some(kind), ObjectAction::Duplicate);
    let can_truncate =
        supports_mutations && object_allows(engine, Some(kind), ObjectAction::Truncate);
    let can_drop = supports_mutations && object_allows(engine, Some(kind), ObjectAction::Drop);
    let can_export = object_allows(engine, Some(kind), ObjectAction::Export);
    let can_sync = object_allows(engine, Some(kind), ObjectAction::Sync);
    let pin_label = if is_pinned {
        t(Msg::UnpinTable)
    } else {
        t(Msg::PinTable)
    };

    fn act(
        app: Entity<AceApp>,
        database: String,
        table: String,
        f: impl Fn(&mut AceApp, String, String, &mut Window, &mut Context<AceApp>) + 'static,
    ) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static {
        move |_, window, cx| {
            let database = database.clone();
            let table = table.clone();
            app.update(cx, |this, cx| f(this, database, table, window, cx));
        }
    }

    menu.item(xsmall_popup_item(t(Msg::CopyTableName)).on_click({
        let app = app.clone();
        let database = database.clone();
        let table = table.clone();
        move |_, _, cx| {
            app.update(cx, |this, cx| {
                this.copy_table_name(&database, &table, cx);
            });
        }
    }))
    .item(
        xsmall_popup_item(t(Msg::RenameTableEllipsis))
            .disabled(!can_rename)
            .on_click(act(
                app.clone(),
                database.clone(),
                table.clone(),
                move |this, schema, table, window, cx| {
                    this.open_rename_table_modal_for(schema, table, Some(kind), window, cx)
                },
            )),
    )
    .item(
        xsmall_popup_item(t(Msg::DuplicateTableEllipsis))
            .disabled(!can_duplicate)
            .on_click(act(
                app.clone(),
                database.clone(),
                table.clone(),
                move |this, schema, table, window, cx| {
                    this.open_duplicate_table_modal_for(schema, table, Some(kind), window, cx)
                },
            )),
    )
    .separator()
    .item(
        xsmall_popup_item(t(Msg::TruncateTableEllipsis))
            .disabled(!can_truncate)
            .on_click(act(
                app.clone(),
                database.clone(),
                table.clone(),
                move |this, schema, table, _, cx| {
                    this.request_truncate_table(schema, table, Some(kind), cx)
                },
            )),
    )
    .item(
        xsmall_popup_item(t(Msg::DeleteTableEllipsis))
            .disabled(!can_drop)
            .on_click(act(
                app.clone(),
                database.clone(),
                table.clone(),
                move |this, schema, table, _, cx| {
                    this.request_drop_table(schema, table, Some(kind), cx)
                },
            )),
    )
    .separator()
    .item(xsmall_popup_item(pin_label).on_click({
        let app = app.clone();
        let database = database.clone();
        let table = table.clone();
        move |_, _, cx| {
            app.update(cx, |this, cx| {
                this.toggle_pin_table(&database, &table, cx);
            });
        }
    }))
    .item(xsmall_popup_item(t(Msg::OpenTableInNewWindow)).on_click({
        let app = app.clone();
        let database = database.clone();
        let table = table.clone();
        move |_, _, cx| {
            app.update(cx, |this, cx| {
                this.open_table_in_new_window(database.clone(), table.clone(), Some(kind), cx);
            });
        }
    }))
    .separator()
    .submenu(t(Msg::ExportMenu), window, cx, {
        let app = app.clone();
        let table = table.clone();
        move |menu, _, _| {
            let item = |label: SharedString, format: ExportFormat| {
                let app = app.clone();
                let table = table.clone();
                xsmall_popup_item(label)
                    .disabled(!can_export)
                    .on_click(move |_, window, cx| {
                        app.update(cx, |this, cx| {
                            this.open_export_modal_for_table(table.clone(), format, window, cx);
                        });
                    })
            };
            menu.item(item(t(Msg::ExportAsSqlDump), ExportFormat::Sql))
                .item(item(t(Msg::ExportAsCsvFile), ExportFormat::Csv))
                .item(item(t(Msg::ExportAsXmlFile), ExportFormat::Xml))
        }
    })
    .submenu(t(Msg::SyncTableMenu), window, cx, {
        let app = app.clone();
        let table = table.clone();
        move |menu, _, _| {
            let item = |label: SharedString, scope: crate::gui::sync::SyncScope| {
                let app = app.clone();
                let table = table.clone();
                xsmall_popup_item(label)
                    .disabled(!can_sync)
                    .on_click(move |_, window, cx| {
                        app.update(cx, |this, cx| {
                            this.open_sync(
                                Some(table.clone()),
                                scope,
                                crate::gui::sync::DataPolicy::InsertOnly,
                                window,
                                cx,
                            );
                        });
                    })
            };
            menu.item(item(
                t(Msg::SyncStructureEllipsis),
                crate::gui::sync::SyncScope::Structure,
            ))
            .item(item(
                t(Msg::SyncDataEllipsis),
                crate::gui::sync::SyncScope::Data,
            ))
            .item(item(
                t(Msg::SyncStructureAndDataEllipsis),
                crate::gui::sync::SyncScope::StructureAndData,
            ))
        }
    })
    .separator()
    .item(
        xsmall_popup_item(t(Msg::ShowCreateTableSyntax))
            .disabled(!can_browse)
            .on_click(act(
                app.clone(),
                database.clone(),
                table.clone(),
                |this, _schema, table, window, cx| {
                    this.show_or_copy_create_table_syntax(table, false, window, cx);
                },
            )),
    )
    .item(
        xsmall_popup_item(t(Msg::CopyCreateTableSyntax))
            .disabled(!can_browse)
            .on_click(act(app, database, table, |this, _schema, table, window, cx| {
                this.show_or_copy_create_table_syntax(table, true, window, cx);
            })),
    )
}

fn render_sidebar_row(
    row: &SidebarRow,
    engine: EngineKind,
    db: &str,
    p: Palette,
    cx: &mut Context<AceApp>,
) -> AnyElement {
    let (name, kind, rows_estimate, section, pinned, selected) = match row {
        SidebarRow::Heading(title) => {
            return div()
                .px(px(10.))
                .pt(px(8.))
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_muted)
                .child(title.clone())
                .into_any_element();
        }
        SidebarRow::Object {
            name,
            kind,
            rows_estimate,
            section,
            pinned,
            selected,
        } => (name, *kind, *rows_estimate, *section, *pinned, *selected),
    };
    let icon = match kind {
        ObjectKind::View | ObjectKind::MaterializedView => Lucide::Eye,
        ObjectKind::Procedure | ObjectKind::Function => Lucide::Code,
        _ => Lucide::Table2,
    };
    let click_name = name.clone();
    let click_schema = db.to_string();
    let menu_name = name.clone();
    let menu_db = db.to_string();
    let app = cx.entity();

    h_flex()
        .id(SharedString::from(format!("obj-{section}-{db}-{name}")))
        .h(px(25.))
        .w_full()
        .px(px(9.))
        .gap(px(7.))
        .items_center()
        .rounded(px(5.))
        .cursor_pointer()
        .when(selected, |el| el.bg(p.selected_bg))
        .when(!selected, |el| el.hover(|h| h.bg(p.hover_bg)))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.select_sidebar_object(
                click_schema.clone(),
                click_name.to_string(),
                kind,
                window,
                cx,
            );
        }))
        .context_menu(move |menu, window, cx| {
            let already_selected = app
                .read(cx)
                .active_tab()
                .session
                .as_ref()
                .map(|s| s.is_sidebar_row_selected(&menu_db, &menu_name, kind))
                .unwrap_or(false);
            if !already_selected {
                let schema = menu_db.clone();
                let name = menu_name.to_string();
                app.update(cx, |this, cx| {
                    this.select_sidebar_object(schema, name, kind, window, cx);
                });
            }
            table_list_context_menu(
                menu,
                window,
                cx,
                app.clone(),
                engine,
                menu_db.clone(),
                menu_name.to_string(),
                kind,
                pinned,
            )
        })
        .child(Icon::new(icon).size(px(12.)).text_color(if selected {
            p.accent
        } else {
            p.text_muted
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_xs()
                .when(selected, |el| {
                    el.font_weight(FontWeight::MEDIUM).text_color(p.text)
                })
                .when(!selected, |el| el.text_color(p.text_secondary))
                .child(name.clone()),
        )
        .when(pinned && section != "pin", |el| {
            el.child(
                Icon::new(Lucide::Pin)
                    .size(px(10.))
                    .text_color(p.text_disabled),
            )
        })
        .when_some(rows_estimate.map(format_compact_count), |el, count| {
            el.child(
                div()
                    .text_size(px(10.))
                    .text_color(p.text_disabled)
                    .child(count),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::should_expand_schema_row;

    #[test]
    fn filter_expands_collapsed_schema_when_objects_match() {
        // Loaded-and-collapsed or search-matched schema with matching objects auto-expands
        assert!(should_expand_schema_row(false, true, true));
        // Collapsed schema matching only by schema name (no matching objects) stays collapsed
        assert!(!should_expand_schema_row(false, true, false));
        // Without filter, follows explicit expanded state
        assert!(!should_expand_schema_row(false, false, true));
        assert!(should_expand_schema_row(true, false, false));
    }
}
