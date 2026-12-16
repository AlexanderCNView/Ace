//! Root `AceApp` controller: multi-tab state, keyboard shortcuts, async DB actions,
//! Keychain password persistence, and GPUI window bootstrap.

use crate::gui::data_grid::AceGridDelegate;
use crate::gui::ddl_form::{selected_index, SelectOption};
use crate::gui::runtime::tokio_rt;
use crate::gui::shortcuts::{mod_binding, mod_shortcut};
use crate::gui::state::{ConnectionDraft, ConnectionFormInputs, ModalState, WorkspaceTab};
use crate::gui::theme::{apply_theme, Palette};
use crate::gui::window_tabs::{
    active_index_after_close, cascade_offset, next_tab_index, prev_tab_index,
    snapshot_for_duplicate,
};
use crate::i18n::{
    current_locale, filter_op_by_label, filter_ops_localized, init_from_setting, is_custom_where,
    persist_locale, set_current_locale, t, t_str, tf, Locale, Msg,
};
use crate::views::MainViewTab;
use ace_core::{
    ConnectionInfo, ConnectionMethod, EngineKind, FavoriteNode, FavoritesTree, TimeZoneMode,
};
use ace_store::{load_favorites, save_favorites, HistoryEntry, HistoryStore, QueryFavorite};
use gpui_kit::component::input::{
    Copy as InputCopy, Cut as InputCut, InputEvent, InputState, Paste as InputPaste,
    Redo as InputRedo, SelectAll as InputSelectAll, ShowCompletions, TextareaState,
    Undo as InputUndo,
};
use gpui_kit::component::select::{SearchableVec, SelectState};
use gpui_kit::component::table::TableState;
use gpui_kit::component::{v_flex, ActiveTheme as _, IndexPath, TitleBar};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;
use uuid::Uuid;

actions!(
    ace_app,
    [
        Quit,
        NewWindow,
        TabStructure,
        TabContent,
        TabRelations,
        TabTriggers,
        TabTableInfo,
        TabQuery,
        RunQueryAll,
        RunQueryCurrent,
        NewWindowTab,
        CloseWindowTab,
        DuplicateConnectionTab,
        NextWindowTab,
        PrevWindowTab,
        ToggleConsole,
        DismissModal,
        QueryResultSelectAll,
        SetLanguageEnglish,
        SetLanguageChinese,
        ToggleLanguage,
        OpenSettings,
        OpenAbout,
    ]
);

pub struct AceApp {
    pub(crate) tabs: Vec<WorkspaceTab>,
    pub(crate) active_tab: usize,
    pub(crate) favorites: FavoritesTree,
    pub(crate) query_history: Vec<HistoryEntry>,
    pub(crate) query_favorites: Vec<QueryFavorite>,
    pub(crate) pinned_tables: Vec<(String, String)>,
    pub(crate) modal: Option<ModalState>,
    pub(crate) dark_mode: bool,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) _subscriptions: Vec<Subscription>,
    pub(crate) _modal_subscriptions: Vec<Subscription>,
    pub(crate) allow_close: bool,
    pub(crate) draft_save_epoch: u64,
    pub(crate) last_export_dir: Option<PathBuf>,
    #[cfg(windows)]
    pub(crate) tab_drop_target: super::window_tab_drag::TabDropTarget,
}

impl Drop for AceApp {
    fn drop(&mut self) {
        for tab in self.tabs.drain(..) {
            if let Some(session) = tab.session {
                let conn = session.conn;
                tokio_rt().spawn(async move {
                    let _ = conn.close().await;
                });
            }
        }
    }
}

pub(crate) fn new_input(
    window: &mut Window,
    cx: &mut Context<AceApp>,
    value: impl Into<SharedString>,
    placeholder: impl Into<SharedString>,
    masked: bool,
) -> Entity<InputState> {
    let value = value.into();
    let placeholder = placeholder.into();
    cx.new(|cx| {
        let mut s = InputState::new(window, cx)
            .default_value(value)
            .placeholder(placeholder);
        if masked {
            s = s.masked(true);
        }
        s
    })
}

pub(crate) fn new_textarea(
    window: &mut Window,
    cx: &mut Context<AceApp>,
    value: impl Into<SharedString>,
    placeholder: impl Into<SharedString>,
) -> Entity<TextareaState> {
    let value = value.into();
    let placeholder = placeholder.into();
    cx.new(|cx| {
        TextareaState::new(window, cx)
            .default_value(value)
            .placeholder(placeholder)
    })
}

pub(crate) fn set_input_val(
    entity: &Entity<InputState>,
    value: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<AceApp>,
) {
    let value = value.into();
    entity.update(cx, |s, cx| s.set_value(value, window, cx));
}

pub(crate) fn read_input_val(entity: &Entity<InputState>, cx: &App) -> String {
    entity.read(cx).value().to_string()
}

pub(crate) fn new_select(
    window: &mut Window,
    cx: &mut Context<AceApp>,
    items: Vec<SelectOption>,
    selected: Option<&str>,
    searchable: bool,
) -> Entity<SelectState<SearchableVec<SelectOption>>> {
    let ix = selected_index(&items, selected)
        .or(Some(0))
        .map(IndexPath::new);
    cx.new(|cx| {
        let mut s = SelectState::new(SearchableVec::new(items), ix, window, cx);
        if searchable {
            s = s.searchable(true);
        }
        s
    })
}

pub(crate) fn read_select(
    entity: &Entity<SelectState<SearchableVec<SelectOption>>>,
    cx: &App,
) -> String {
    entity
        .read(cx)
        .selected_value()
        .map(|v| v.to_string())
        .unwrap_or_default()
}

pub(crate) fn replace_select_items(
    entity: &Entity<SelectState<SearchableVec<SelectOption>>>,
    items: Vec<SelectOption>,
    selected: Option<&str>,
    window: &mut Window,
    cx: &mut Context<AceApp>,
) {
    let ix = selected_index(&items, selected)
        .or(Some(0))
        .map(IndexPath::new);
    entity.update(cx, |s, cx| {
        s.set_items(SearchableVec::new(items), window, cx);
        s.set_selected_index(ix, window, cx);
    });
}

pub(crate) fn set_input_placeholder(
    entity: &Entity<InputState>,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<AceApp>,
) {
    let placeholder = placeholder.into();
    entity.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
}

pub(crate) fn query_editor_placeholder() -> String {
    tf(
        Msg::WriteSqlPlaceholder,
        &[
            ("current", &mod_shortcut("Enter")),
            ("current_alt", &mod_shortcut("R")),
            ("all", &mod_shortcut("Shift+R")),
        ],
    )
}

pub(crate) fn set_grid_empty(
    table: &Entity<TableState<AceGridDelegate>>,
    label: SharedString,
    cx: &mut Context<AceApp>,
) {
    table.update(cx, |state, cx| {
        state.delegate_mut().set_empty_label(label);
        cx.notify();
    });
}

pub(crate) fn refresh_draft_placeholders(
    draft: &crate::gui::state::ConnectionDraft,
    window: &mut Window,
    cx: &mut Context<AceApp>,
) {
    let i = &draft.inputs;
    set_input_placeholder(&i.name, t(Msg::OptionalName), window, cx);
    set_input_placeholder(&i.password, t(Msg::Password), window, cx);
    let database_placeholder = if draft.engine == EngineKind::Oracle {
        Msg::OracleServiceName
    } else {
        Msg::Optional
    };
    set_input_placeholder(&i.database, t(database_placeholder), window, cx);
    set_input_placeholder(&i.ssh_host, t(Msg::SshHost), window, cx);
    set_input_placeholder(&i.ssh_user, t(Msg::SshUser), window, cx);
    set_input_placeholder(&i.ssh_password, t(Msg::SshPassword), window, cx);
    set_input_placeholder(&i.ssh_remote_socket, t(Msg::Optional), window, cx);
    set_input_placeholder(&i.ssl_key, t(Msg::OptionalClientKey), window, cx);
    set_input_placeholder(&i.ssl_cert, t(Msg::OptionalClientCert), window, cx);
    set_input_placeholder(&i.ssl_ca, t(Msg::OptionalCaCert), window, cx);
    set_input_placeholder(
        &i.timezone_fixed,
        t(Msg::TimezoneFixedPlaceholder),
        window,
        cx,
    );
    set_input_placeholder(&i.favorites_search, t(Msg::SearchFavorites), window, cx);
}

pub(crate) fn refresh_session_placeholders(
    session: &crate::gui::state::WorkspaceSession,
    window: &mut Window,
    cx: &mut Context<AceApp>,
) {
    set_input_placeholder(
        &session.content_filter_value,
        t(Msg::FilterValuePlaceholder),
        window,
        cx,
    );
    set_input_placeholder(
        &session.cell_edit_input,
        t(Msg::EditSelectedCell),
        window,
        cx,
    );
    set_input_placeholder(&session.query_cell_edit_input, t(Msg::EditCell), window, cx);
    set_input_placeholder(&session.object_filter, t(Msg::FilterTables), window, cx);
    set_input_placeholder(&session.console_filter, t(Msg::FilterConsole), window, cx);
    set_input_placeholder(
        &session.table_comment_input,
        t(Msg::TableComment),
        window,
        cx,
    );
    session.query_editor.update(cx, |ed, cx| {
        ed.set_placeholder(query_editor_placeholder(), window, cx);
    });

    let current_col = session
        .filter_col_select
        .read(cx)
        .selected_value()
        .map(|v| v.to_string());
    let columns = session.content_columns.clone();
    let mut filter_items: Vec<SharedString> = vec![t(Msg::CustomWhere)];
    filter_items.extend(columns.iter().cloned().map(Into::into));
    session.filter_col_select.update(cx, |sel, cx| {
        sel.set_items(SearchableVec::new(filter_items.clone()), window, cx);
        match current_col.as_deref() {
            None => sel.set_selected_index(Some(IndexPath::new(0)), window, cx),
            Some(label) if is_custom_where(label) => {
                sel.set_selected_index(Some(IndexPath::new(0)), window, cx)
            }
            Some(name) => {
                if let Some(idx) = columns.iter().position(|c| c == name) {
                    sel.set_selected_index(Some(IndexPath::new(idx + 1)), window, cx);
                }
            }
        }
    });
    let filter_ops: Vec<SharedString> = filter_ops_localized()
        .into_iter()
        .map(|(l, _)| l.into())
        .collect();
    session.filter_op_select.update(cx, |sel, cx| {
        let current = sel.selected_value().map(|v| v.to_string());
        sel.set_items(SearchableVec::new(filter_ops.clone()), window, cx);
        if let Some(label) = current {
            let op = filter_op_by_label(&label);
            if let Some(idx) = filter_ops_localized()
                .iter()
                .position(|(_, candidate)| *candidate == op)
            {
                sel.set_selected_index(Some(IndexPath::new(idx)), window, cx);
            }
        }
    });

    set_grid_empty(&session.content_table, t(Msg::NoRows), cx);
    set_grid_empty(&session.structure_table, t(Msg::NoColumns), cx);
    set_grid_empty(&session.index_table, t(Msg::NoIndexes), cx);
    set_grid_empty(&session.relation_table, t(Msg::NoForeignKeys), cx);
    set_grid_empty(&session.trigger_table, t(Msg::NoTriggers), cx);
    set_grid_empty(
        &session.query_result_table,
        t(Msg::RunQueryToSeeResults),
        cx,
    );
}

pub(crate) fn refresh_all_localized_placeholders(
    app: &AceApp,
    window: &mut Window,
    cx: &mut Context<AceApp>,
) {
    for tab in &app.tabs {
        refresh_draft_placeholders(&tab.draft, window, cx);
        if let Some(session) = &tab.session {
            refresh_session_placeholders(session, window, cx);
        }
        if let Some(sync) = &tab.sync {
            set_input_placeholder(&sync.table_filter, t(Msg::FilterTables), window, cx);
        }
    }
}

pub(crate) fn apply_locale(locale: Locale, cx: &mut App) {
    set_current_locale(locale);
    persist_locale(locale);
    install_menus(cx);
    for handle in cx.windows() {
        if let Some(handle) = handle.downcast::<AceApp>() {
            let _ = handle.update(cx, |app, window, cx| {
                app.refresh_localized_ui(window, cx);
            });
        }
    }
}

fn open_settings_on_windows(cx: &mut App) {
    // gpui-kit::open_window wraps AceApp in `Root`, so downcasting
    // window handles to AceApp always fails and would open a new window.
    let instances = crate::gui::query_stash::registered_instances();
    if instances.is_empty() {
        open_main_window(cx);
    }
    for weak in crate::gui::query_stash::registered_instances()
        .into_iter()
        .rev()
    {
        if weak
            .update(cx, |app, cx| {
                app.open_settings(cx);
            })
            .is_ok()
        {
            break;
        }
    }
}

pub(crate) fn install_menus(cx: &mut App) {
    cx.set_menus(vec![
        Menu {
            name: t(Msg::MenuAce),
            items: vec![
                MenuItem::action(t_str(Msg::MenuSettings), OpenSettings),
                MenuItem::action(t_str(Msg::MenuAbout), OpenAbout),
                MenuItem::separator(),
                MenuItem::os_submenu(t_str(Msg::MenuServices), SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(t_str(Msg::QuitAce), Quit),
            ],
            disabled: false,
        },
        Menu {
            name: t(Msg::MenuFile),
            items: vec![
                MenuItem::action(t_str(Msg::NewConnectionWindow), NewWindow),
                MenuItem::action(t_str(Msg::NewConnectionTab), NewWindowTab),
                MenuItem::action(t_str(Msg::DuplicateConnectionTab), DuplicateConnectionTab),
                MenuItem::separator(),
                MenuItem::action(t_str(Msg::CloseTab), CloseWindowTab),
            ],
            disabled: false,
        },
        Menu {
            name: t(Msg::MenuEdit),
            items: vec![
                MenuItem::os_action(t_str(Msg::Undo), InputUndo, OsAction::Undo),
                MenuItem::os_action(t_str(Msg::Redo), InputRedo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action(t_str(Msg::Cut), InputCut, OsAction::Cut),
                MenuItem::os_action(t_str(Msg::Copy), InputCopy, OsAction::Copy),
                MenuItem::os_action(t_str(Msg::Paste), InputPaste, OsAction::Paste),
                MenuItem::os_action(t_str(Msg::SelectAll), InputSelectAll, OsAction::SelectAll),
            ],
            disabled: false,
        },
        Menu {
            name: t(Msg::MenuView),
            items: vec![
                MenuItem::action(t_str(Msg::TabStructure), TabStructure),
                MenuItem::action(t_str(Msg::TabContent), TabContent),
                MenuItem::action(t_str(Msg::TabRelations), TabRelations),
                MenuItem::action(t_str(Msg::TabTriggers), TabTriggers),
                MenuItem::action(t_str(Msg::TabTableInfo), TabTableInfo),
                MenuItem::action(t_str(Msg::TabQuery), TabQuery),
                MenuItem::separator(),
                MenuItem::action(t_str(Msg::ToggleSqlConsole), ToggleConsole),
                MenuItem::separator(),
                MenuItem::action(Locale::English.native_name(), SetLanguageEnglish),
                MenuItem::action(Locale::ChineseSimplified.native_name(), SetLanguageChinese),
            ],
            disabled: false,
        },
        Menu {
            name: t(Msg::MenuWindow),
            items: vec![
                MenuItem::action(t_str(Msg::NextTab), NextWindowTab),
                MenuItem::action(t_str(Msg::PreviousTab), PrevWindowTab),
            ],
            disabled: false,
        },
        Menu {
            name: t(Msg::MenuQuery),
            items: vec![
                MenuItem::action(t_str(Msg::RunCurrentQuery), RunQueryCurrent),
                MenuItem::action(t_str(Msg::RunAllQueries), RunQueryAll),
            ],
            disabled: false,
        },
        Menu {
            name: t(Msg::MenuTools),
            items: vec![
            ],
            disabled: false,
        },
    ]);
}

pub(crate) fn create_draft(window: &mut Window, cx: &mut Context<AceApp>) -> ConnectionDraft {
    let inputs = ConnectionFormInputs {
        name: new_input(window, cx, "", t(Msg::OptionalName), false),
        host: new_input(window, cx, "127.0.0.1", "127.0.0.1", false),
        port: new_input(window, cx, "3306", "3306", false),
        user: new_input(window, cx, "root", "root", false),
        password: new_input(window, cx, "", t(Msg::Password), true),
        database: new_input(window, cx, "", t(Msg::Optional), false),
        socket: new_input(window, cx, "", "/tmp/mysql.sock", false),
        ssh_host: new_input(window, cx, "", t(Msg::SshHost), false),
        ssh_user: new_input(window, cx, "", t(Msg::SshUser), false),
        ssh_password: new_input(window, cx, "", t(Msg::SshPassword), true),
        ssh_port: new_input(window, cx, "22", "22", false),
        ssh_key: new_input(window, cx, "", "~/.ssh/id_ed25519", false),
        ssh_remote_socket: new_input(window, cx, "", t(Msg::Optional), false),
        aws_profile: new_input(window, cx, "default", "default", false),
        aws_region: new_input(window, cx, "", "us-east-1", false),
        vault_host: new_input(window, cx, "", "vault.example.com", false),
        vault_port: new_input(window, cx, "443", "443", false),
        vault_oidc: new_input(window, cx, "oidc", "oidc", false),
        vault_mount: new_input(window, cx, "databases_credentials", "mount", false),
        vault_role: new_input(window, cx, "", "role", false),
        ssl_key: new_input(window, cx, "", t(Msg::OptionalClientKey), false),
        ssl_cert: new_input(window, cx, "", t(Msg::OptionalClientCert), false),
        ssl_ca: new_input(window, cx, "", t(Msg::OptionalCaCert), false),
        timezone_fixed: new_input(window, cx, "UTC", t(Msg::TimezoneFixedPlaceholder), false),
        favorites_search: new_input(window, cx, "", t(Msg::SearchFavorites), false),
    };

    let mut draft = ConnectionDraft {
        selected_favorite: None,
        selected_group: None,
        engine: EngineKind::Mysql,
        method: ConnectionMethod::Tcp,
        color_index: -1,
        timezone: TimeZoneMode::Server,
        use_ssl: false,
        verify_server_cert: false,
        request_rsa_key: false,
        allow_data_local_infile: false,
        enable_cleartext_plugin: false,
        use_compression: true,
        form_error: None,
        test_status: None,
        connecting: false,
        testing: false,
        inputs,
        retained_password: None,
        subscriptions: Vec::new(),
    };
    bind_draft_inputs(&mut draft, window, cx);
    draft
}

pub(crate) fn bind_draft_inputs(
    draft: &mut ConnectionDraft,
    window: &mut Window,
    cx: &mut Context<AceApp>,
) {
    let inputs = &draft.inputs;
    let mut subs = Vec::new();
    // Live filter favorites & live tab title updates
    for live_in in [&inputs.favorites_search, &inputs.name] {
        subs.push(
            cx.subscribe_in(live_in, window, |_this, _, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );
    }

    // Enter in connection fields triggers Connect immediately (Sequel Ace UX)
    for submit_in in [
        &inputs.host,
        &inputs.user,
        &inputs.password,
        &inputs.database,
        &inputs.port,
        &inputs.socket,
    ] {
        subs.push(
            cx.subscribe_in(submit_in, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.connect_active_tab(window, cx);
                }
            }),
        );
    }

    draft.subscriptions = subs;
}

fn is_bundled_demo_connection(info: &ConnectionInfo) -> bool {
    if info.engine != EngineKind::Sqlite {
        return false;
    }
    let Some(database) = info.database.as_deref() else {
        return false;
    };
    let normalized = database.replace('\\', "/");
    normalized == "demo/demo.db" || normalized.ends_with("/demo/demo.db")
}

fn strip_bundled_demo_favorites(tree: &mut FavoritesTree) -> bool {
    fn strip(nodes: &mut Vec<FavoriteNode>) -> bool {
        let before = nodes.len();
        nodes.retain(|node| match node {
            FavoriteNode::Connection { info } => !is_bundled_demo_connection(info),
            FavoriteNode::Group { .. } => true,
        });
        let mut changed = nodes.len() != before;
        for node in nodes.iter_mut() {
            if let FavoriteNode::Group { children, .. } = node {
                changed |= strip(children);
            }
        }
        changed
    }
    strip(&mut tree.roots)
}

impl AceApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dark_mode = crate::gui::settings_actions::dark_for_mode(
            crate::gui::settings_actions::load_theme_mode(),
            window,
        );
        apply_theme(dark_mode, Some(window), cx);

        let mut favorites = load_favorites().unwrap_or_default();
        if favorites.roots.is_empty() {
            let mut local_mysql = ConnectionInfo::mysql_local();
            local_mysql.name = t_str(Msg::LocalMysql).to_string();
            local_mysql.color_index = 4;

            let mut grp = FavoriteNode::group(t_str(Msg::Favorites));
            if let FavoriteNode::Group { children, .. } = &mut grp {
                children.push(FavoriteNode::connection(local_mysql));
            }
            favorites.add_root(grp);
            let _ = save_favorites(&favorites);
        } else if strip_bundled_demo_favorites(&mut favorites) {
            let _ = save_favorites(&favorites);
        }

        let history = HistoryStore::open().ok();
        let query_history = history
            .as_ref()
            .and_then(|h| h.recent(50).ok())
            .unwrap_or_default();
        let query_favorites = history
            .as_ref()
            .and_then(|h| h.list_favorites().ok())
            .unwrap_or_default();
        let pinned_tables = history
            .as_ref()
            .and_then(|h| h.pinned_tables().ok())
            .unwrap_or_default();

        let first_tab = WorkspaceTab {
            id: Uuid::new_v4(),
            draft: create_draft(window, cx),
            session: None,
            sync: None,
        };

        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let subscriptions = vec![
            #[cfg(windows)]
            cx.observe_window_activation(window, |_, window, cx| {
                if !window.is_window_active() {
                    super::window_tab_drag::cancel_drag(window, cx);
                }
            }),
        ];

        Self {
            tabs: vec![first_tab],
            active_tab: 0,
            favorites,
            query_history,
            query_favorites,
            pinned_tables,
            modal: None,
            dark_mode,
            focus_handle,
            _subscriptions: subscriptions,
            _modal_subscriptions: Vec::new(),
            allow_close: false,
            draft_save_epoch: 0,
            last_export_dir: None,
            #[cfg(windows)]
            tab_drop_target: super::window_tab_drag::TabDropTarget::new(window),
        }
    }

    pub(crate) fn active_tab(&self) -> &WorkspaceTab {
        &self.tabs[self.active_tab.min(self.tabs.len() - 1)]
    }

    pub(crate) fn active_tab_mut(&mut self) -> &mut WorkspaceTab {
        let idx = self.active_tab.min(self.tabs.len() - 1);
        &mut self.tabs[idx]
    }

    // ─── Theme & Window Tabs ────────────────────────────────────────────────

    pub(crate) fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if cx.theme().is_dark() {
            ace_core::ThemeMode::Light
        } else {
            ace_core::ThemeMode::Dark
        };
        self.apply_theme_mode(mode, window, cx);
    }

    pub(crate) fn refresh_localized_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        refresh_all_localized_placeholders(self, window, cx);
        cx.notify();
    }

    pub(crate) fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Match Sequel Ace: don't open a new connection tab while a modal sheet is up.
        if self.modal.is_some() {
            return;
        }
        let draft = create_draft(window, cx);
        let tab = WorkspaceTab {
            id: Uuid::new_v4(),
            draft,
            session: None,
            sync: None,
        };
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        cx.notify();
    }

    pub(crate) fn switch_tab(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.tabs.len() {
            self.active_tab = idx;
            cx.notify();
        }
    }

    pub(crate) fn next_window_tab(&mut self, cx: &mut Context<Self>) {
        self.switch_tab(next_tab_index(self.tabs.len(), self.active_tab), cx);
    }

    pub(crate) fn prev_window_tab(&mut self, cx: &mut Context<Self>) {
        self.switch_tab(prev_tab_index(self.tabs.len(), self.active_tab), cx);
    }

    pub(crate) fn close_tab(&mut self, idx: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(new_active) = active_index_after_close(self.tabs.len(), self.active_tab, idx)
        else {
            return;
        };
        let removed = self.tabs.remove(idx);
        if let Some(session) = removed.session {
            if let Some(cancel) = &session.query_cancel {
                cancel.cancel();
            }
            self.save_session_query_draft(&session, cx);
            let conn = session.conn;
            tokio_rt().spawn(async move {
                let _ = conn.close().await;
            });
        }
        self.active_tab = new_active;
        cx.notify();
    }

    /// Duplicate the current connected tab into a new tab (Sequel Ace Cmd+Shift+T).
    ///
    /// The new tab gets a fresh connection to the same server (and current
    /// database), plus the selected table, main view, and query editor text.
    /// Disabled when the current tab is not connected.
    pub(crate) fn duplicate_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            return;
        }
        let Some(session) = self.active_tab().session.as_ref() else {
            return;
        };
        let query_sql = session.query_editor.read(cx).value().to_string();
        let selected_schema = {
            let sch = session.object_schema();
            if sch.is_empty() {
                None
            } else {
                Some(sch.to_string())
            }
        };
        let selected_kind = session
            .selected_table
            .as_deref()
            .and_then(|t| session.resolved_object_kind(session.object_schema(), t))
            .or(session.selected_kind);
        let snapshot = snapshot_for_duplicate(
            &session.info,
            &session.current_db,
            selected_schema,
            session.selected_table.clone(),
            selected_kind,
            session.main_tab,
            query_sql,
        );
        self.new_tab(window, cx);
        let tab_id = self.active_tab().id;
        self.load_favorite(&snapshot.info, window, cx);
        self.connect_tab(tab_id, snapshot.info.clone(), Some(snapshot), window, cx);
    }
}

impl Render for AceApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_app(cx);
        let is_sync = self.active_tab().sync.is_some();
        let is_connected = self.active_tab().session.is_some();

        let tab_bar = self.render_tab_bar(cx);
        let body: AnyElement = if is_sync {
            self.render_sync_workspace(window, cx)
        } else if is_connected {
            self.render_workspace_screen(cx)
        } else {
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.render_connection_toolbar(cx))
                .child(self.render_connection_screen(cx))
                .into_any_element()
        };
        let modal = self.render_modal_overlay(window, cx);

        v_flex()
            .id("ace-root")
            .key_context("AceApp")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .on_action(cx.listener(|this, _: &TabStructure, _, cx| {
                this.set_main_tab(MainViewTab::Structure, cx);
            }))
            .on_action(cx.listener(|this, _: &TabContent, _, cx| {
                this.set_main_tab(MainViewTab::Content, cx);
            }))
            .on_action(cx.listener(|this, _: &TabRelations, _, cx| {
                this.set_main_tab(MainViewTab::Relations, cx);
            }))
            .on_action(cx.listener(|this, _: &TabTriggers, _, cx| {
                this.set_main_tab(MainViewTab::Triggers, cx);
            }))
            .on_action(cx.listener(|this, _: &TabTableInfo, _, cx| {
                this.set_main_tab(MainViewTab::TableInfo, cx);
            }))
            .on_action(cx.listener(|this, _: &TabQuery, _, cx| {
                this.set_main_tab(MainViewTab::CustomQuery, cx);
            }))
            .on_action(cx.listener(|this, _: &RunQueryCurrent, window, cx| {
                if let Some(s) = this.active_tab().session.as_ref() {
                    if s.main_tab == MainViewTab::CustomQuery {
                        this.run_custom_query(true, window, cx);
                    } else {
                        this.reload_selected_table(window, cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &RunQueryAll, window, cx| {
                if let Some(s) = this.active_tab().session.as_ref() {
                    if s.main_tab == MainViewTab::CustomQuery {
                        this.run_custom_query(false, window, cx);
                    } else {
                        this.reload_selected_table(window, cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &NewWindowTab, window, cx| {
                this.new_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DuplicateConnectionTab, window, cx| {
                this.duplicate_active_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextWindowTab, _, cx| {
                this.next_window_tab(cx);
            }))
            .on_action(cx.listener(|this, _: &PrevWindowTab, _, cx| {
                this.prev_window_tab(cx);
            }))
            .on_action(cx.listener(|this, _: &CloseWindowTab, window, cx| {
                if this.tabs.len() <= 1 {
                    if this.request_close_window(cx) {
                        window.remove_window();
                    }
                } else {
                    let idx = this.active_tab;
                    this.close_tab(idx, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleConsole, _, cx| {
                this.toggle_console(cx);
            }))
            .on_action(cx.listener(|this, _: &DismissModal, _window, cx| {
                #[cfg(windows)]
                if super::window_tab_drag::cancel_drag(_window, cx) {
                    return;
                }
                if this.modal.is_some() {
                    this.close_modal(cx);
                } else if this
                    .active_tab()
                    .session
                    .as_ref()
                    .is_some_and(|s| s.query_edit.is_some())
                {
                    this.cancel_query_cell_edit(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &QueryResultSelectAll, window, cx| {
                let tab = this.active_tab().session.as_ref().map(|s| s.main_tab);
                match tab {
                    Some(MainViewTab::Content) => this.select_all_content_rows(window, cx),
                    _ => this.select_all_query_result_rows(window, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.open_settings(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenAbout, _, cx| {
                this.open_settings(cx);
            }))
            .child(tab_bar)
            .child(body)
            .when_some(modal, |el, m| el.child(m))
    }
}

gpui_kit::assets::icon_assets!(
    AceLucideAssets,
    [
        Activity,
        ArrowLeftRight,
        ArrowRight,
        ArrowUpRight,
        Binary,
        Bookmark,
        Braces,
        Check,
        ChevronDown,
        ChevronLeft,
        ChevronRight,
        ChevronsUpDown,
        CircleAlert,
        CircleCheck,
        CirclePlay,
        CircleStop,
        CircleX,
        Clock,
        Code,
        Columns3,
        Copy,
        Database,
        Download,
        EllipsisVertical,
        Eye,
        FileCode,
        Folder,
        FolderOpen,
        FolderPlus,
        Funnel,
        Image,
        Info,
        Link2,
        Loader,
        LoaderCircle,
        LogOut,
        MapPin,
        Maximize2,
        Minimize2,
        Minus,
        Moon,
        Pencil,
        Pin,
        PinOff,
        Play,
        Plus,
        RefreshCw,
        Repeat2,
        RotateCcw,
        Search,
        Settings,
        Server,
        SlidersHorizontal,
        Sparkles,
        SquareTerminal,
        Sun,
        Table,
        Table2,
        Terminal,
        Trash,
        TriangleAlert,
        Upload,
        Users,
        X,
        Zap,
    ]
);

struct AceAssets;

impl AssetSource for AceAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if path == "icons/ace-64.png" {
            return Ok(Some(std::borrow::Cow::Borrowed(include_bytes!(
                "../../../../assets/icons/ace-64.png"
            ))));
        }
        if let Some(data) = AceLucideAssets.load(path)? {
            return Ok(Some(data));
        }
        assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = AceLucideAssets.list(path)?;
        if let Ok(mut defaults) = assets::Assets.list(path) {
            items.append(&mut defaults);
        }
        if "icons/ace-64.png".starts_with(path) {
            items.push("icons/ace-64.png".into());
        }
        Ok(items)
    }
}

pub(crate) fn open_main_window(cx: &mut App) {
    let _ = open_window_with(workspace_window_options(cx), cx, None);
}

#[cfg(windows)]
pub(crate) fn open_empty_workspace_window(cx: &mut App) -> Option<Entity<AceApp>> {
    open_window_with(workspace_window_options(cx), cx, None)
}

fn workspace_window_options(cx: &App) -> WindowOptions {
    let mut opts = TitleBar::window_options();
    if let Some(tb) = opts.titlebar.as_mut() {
        tb.title = Some("Ace".into());
    }
    let window_size = size(px(1260.), px(800.));
    let mut bounds = Bounds::centered(None, window_size, cx);
    let existing = cx.windows().len();
    if existing > 0 {
        let (dx, dy) = cascade_offset(existing, 28.0);
        bounds.origin.x += px(dx);
        bounds.origin.y += px(dy);
    }
    opts.window_bounds = Some(WindowBounds::Windowed(bounds));
    opts.window_min_size = Some(size(px(860.), px(540.)));

    opts
}

/// Open a new Ace window already connected to `snapshot`, with its table selected.
pub(crate) fn open_connected_window(
    snapshot: crate::gui::window_tabs::DuplicateTabSnapshot,
    cx: &mut App,
) {
    let _ = open_window_with(workspace_window_options(cx), cx, Some(snapshot));
    cx.activate(true);
}

fn open_window_with(
    opts: WindowOptions,
    cx: &mut App,
    snapshot: Option<crate::gui::window_tabs::DuplicateTabSnapshot>,
) -> Option<Entity<AceApp>> {
    match open_window(opts, cx, |window, cx| {
        let view = cx.new(|cx| AceApp::new(window, cx));
        crate::gui::query_stash::register_instance(view.downgrade());
        crate::gui::updater_watch::watch(view.clone(), window, cx);
        window.on_window_should_close(cx, {
            let view = view.downgrade();
            move |window, cx| {
                view.update(cx, |app, cx| app.on_window_should_close(window, cx))
                    .unwrap_or(true)
            }
        });
        if let Some(snapshot) = snapshot {
            let tab_id = view.read(cx).active_tab().id;
            let info = snapshot.info.clone();
            view.update(cx, |app, cx| {
                app.load_favorite(&info, window, cx);
                app.connect_tab(tab_id, info, Some(snapshot), window, cx);
            });
        }
        view
    }) {
        Ok((_, view)) => Some(view),
        Err(err) => {
            tracing::error!("Failed to open Ace window: {err:?}");
            None
        }
    }
}

pub fn run_gui() {
    let app = application()
        .with_assets(AceAssets)
        .with_quit_mode(QuitMode::LastWindowClosed);

    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_main_window(cx);
        }
        cx.activate(true);
    });

    app.run(|cx| {
        init(cx);
        let settings = ace_store::load_settings().unwrap_or_default();
        init_from_setting(&settings.general.language);
        let updater = ace_update::Updater::new(ace_update::UpdaterConfig {
            auto_check: settings.general.check_for_updates,
            ..ace_update::UpdaterConfig::default()
        })
        .install_global();
        crate::gui::runtime::tokio_rt().spawn(async move {
            updater.run().await;
        });
        cx.on_action(|_: &Quit, cx| {
            AceApp::handle_global_quit(cx);
        });
        cx.on_action(|_: &NewWindow, cx| {
            open_main_window(cx);
            cx.activate(true);
        });
        cx.on_action(|_: &SetLanguageEnglish, cx| {
            apply_locale(Locale::English, cx);
        });
        cx.on_action(|_: &SetLanguageChinese, cx| {
            apply_locale(Locale::ChineseSimplified, cx);
        });
        cx.on_action(|_: &ToggleLanguage, cx| {
            let next = match current_locale() {
                Locale::English => Locale::ChineseSimplified,
                Locale::ChineseSimplified => Locale::English,
            };
            apply_locale(next, cx);
        });
        cx.on_action(|_: &OpenSettings, cx| {
            open_settings_on_windows(cx);
        });
        cx.on_action(|_: &OpenAbout, cx| {
            open_settings_on_windows(cx);
        });

        let bindings = vec![
            mod_binding("cmd-q", "ctrl-q", Quit, None),
            mod_binding("cmd-n", "ctrl-n", NewWindow, None),
            mod_binding("cmd-1", "ctrl-1", TabStructure, Some("AceApp")),
            mod_binding("cmd-2", "ctrl-2", TabContent, Some("AceApp")),
            mod_binding("cmd-3", "ctrl-3", TabRelations, Some("AceApp")),
            mod_binding("cmd-4", "ctrl-4", TabTriggers, Some("AceApp")),
            mod_binding("cmd-5", "ctrl-5", TabTableInfo, Some("AceApp")),
            mod_binding("cmd-6", "ctrl-6", TabQuery, Some("AceApp")),
            mod_binding("cmd-r", "ctrl-r", RunQueryCurrent, Some("AceApp")),
            mod_binding("cmd-shift-r", "ctrl-shift-r", RunQueryAll, Some("AceApp")),
            mod_binding("cmd-enter", "ctrl-enter", RunQueryCurrent, Some("AceApp")),
            mod_binding(
                "cmd-shift-enter",
                "ctrl-shift-enter",
                RunQueryAll,
                Some("AceApp"),
            ),
            KeyBinding::new("ctrl-space", ShowCompletions, Some("Input")),
            mod_binding("cmd-t", "ctrl-t", NewWindowTab, Some("AceApp")),
            mod_binding(
                "cmd-shift-t",
                "ctrl-shift-t",
                DuplicateConnectionTab,
                Some("AceApp"),
            ),
            mod_binding("cmd-w", "ctrl-w", CloseWindowTab, Some("AceApp")),
            mod_binding("cmd-shift-]", "ctrl-tab", NextWindowTab, Some("AceApp")),
            mod_binding(
                "cmd-shift-[",
                "ctrl-shift-tab",
                PrevWindowTab,
                Some("AceApp"),
            ),
            mod_binding("cmd-shift-c", "ctrl-shift-c", ToggleConsole, Some("AceApp")),
            KeyBinding::new("escape", DismissModal, Some("AceApp")),
            mod_binding("cmd-,", "ctrl-,", OpenSettings, Some("AceApp")),
            mod_binding("cmd-a", "ctrl-a", QueryResultSelectAll, Some("DataTable")),
        ];
        #[cfg(target_os = "macos")]
        let bindings = {
            let mut bindings = bindings;
            // Native macOS tab cycling, in addition to Cmd+Shift+[ / ].
            bindings.push(KeyBinding::new("ctrl-tab", NextWindowTab, Some("AceApp")));
            bindings.push(KeyBinding::new(
                "ctrl-shift-tab",
                PrevWindowTab,
                Some("AceApp"),
            ));
            bindings
        };
        #[cfg(not(target_os = "macos"))]
        let bindings = {
            let mut bindings = bindings;
            bindings.push(KeyBinding::new("f5", RunQueryCurrent, Some("AceApp")));
            bindings
        };
        cx.bind_keys(bindings);

        install_menus(cx);

        open_main_window(cx);
        cx.activate(true);
    });
}
