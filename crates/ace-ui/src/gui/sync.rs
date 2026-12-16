//! Full-tab Database Sync workspace (schema diff, data comparison, and safe apply).

use super::{
    ddl_form::SelectOption,
    design::CONTROL_SIZE,
    modals::{kv_line, modal_shell},
    root::{create_draft, new_input, new_select, replace_select_items, AceApp},
    runtime::{default_export_dir, open_raw_connection, tokio_rt, LoggedConnection},
    state::{ModalState, WorkspaceSession, WorkspaceTab},
    theme::Palette,
};
use crate::i18n::{t, t_str, tf, Msg};
use ace_core::{AceError, AceResult, ConnectionInfo, EngineKind};
use ace_driver::{CancelToken, ObjectKind};
use ace_sync::{Commit, Endpoint, Error as SyncError, Mode, Note, Outcome, Pair, Plan, TablePlan};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::Selectable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Icon, IndexPath, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncScope {
    Structure,
    StructureAndData,
    Data,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataPolicy {
    InsertOnly,
    InsertAndUpdate,
}

impl DataPolicy {
    fn to_mode(self) -> Mode {
        match self {
            Self::InsertOnly => Mode::Insert,
            Self::InsertAndUpdate => Mode::Merge,
        }
    }
}

#[derive(Clone, Debug)]
struct Site {
    key: String,
    info: ConnectionInfo,
    schema: String,
    short_name: String,
    label: String,
}

impl Site {
    fn connection_for_database(mut info: ConnectionInfo, database: &str) -> ConnectionInfo {
        if !matches!(info.engine, EngineKind::Sqlite | EngineKind::Oracle) && !database.is_empty() {
            info.database = Some(database.to_owned());
        }
        info
    }

    fn from_session(s: &WorkspaceSession) -> Self {
        let info = Self::connection_for_database(s.info.clone(), &s.current_db);
        let schema = s.object_schema().to_owned();
        let conn_name = if s.info.name.trim().is_empty() {
            s.info.display_host().to_string()
        } else {
            s.info.name.clone()
        };
        let short_name = if info.engine == EngineKind::Sqlite || s.current_db.is_empty() {
            conn_name.clone()
        } else if info.engine.is_postgres_family() && !schema.is_empty() && schema != "public" {
            format!("{conn_name} / {}.{}", s.current_db, schema)
        } else {
            format!("{conn_name} / {}", s.current_db)
        };
        let label = if info.engine == EngineKind::Sqlite {
            format!("{conn_name} · {}", info.database.as_deref().unwrap_or(""))
        } else {
            format!(
                "{conn_name} · {}:{} / {}{}",
                s.info.host,
                s.info.port,
                s.current_db,
                if info.engine.is_postgres_family() {
                    format!(" / {schema}")
                } else {
                    String::new()
                }
            )
        };
        Self {
            key: format!("tab:{}", s.conn.id()),
            info,
            schema,
            short_name,
            label,
        }
    }

    fn from_same_server_db(s: &WorkspaceSession, db: &str) -> Self {
        let info = Self::connection_for_database(s.info.clone(), db);
        let schema = if info.engine.is_postgres_family() {
            if s.current_schema.is_empty() {
                "public".to_string()
            } else {
                s.current_schema.clone()
            }
        } else {
            db.to_string()
        };
        let conn_name = if s.info.name.trim().is_empty() {
            s.info.display_host().to_string()
        } else {
            s.info.name.clone()
        };
        let short_name =
            if info.engine.is_postgres_family() && !schema.is_empty() && schema != "public" {
                format!("{conn_name} / {db}.{schema}")
            } else {
                format!("{conn_name} / {db}")
            };
        let label = format!(
            "{conn_name} · {}:{} / {}{}  ({})",
            s.info.host,
            s.info.port,
            db,
            if info.engine.is_postgres_family() {
                format!(" / {schema}")
            } else {
                String::new()
            },
            t_str(Msg::SyncSameServerTag)
        );
        Self {
            key: format!("srv:{}:{db}:{schema}", s.conn.id()),
            info,
            schema,
            short_name,
            label,
        }
    }

    fn from_same_db_schema(s: &WorkspaceSession, schema: &str) -> Self {
        let db = s.current_db.as_str();
        let info = Self::connection_for_database(s.info.clone(), db);
        let conn_name = if s.info.name.trim().is_empty() {
            s.info.display_host().to_string()
        } else {
            s.info.name.clone()
        };
        let short_name = if !schema.is_empty() && schema != "public" {
            format!("{conn_name} / {db}.{schema}")
        } else {
            format!("{conn_name} / {db}")
        };
        let label = format!(
            "{conn_name} · {}:{} / {db} / {schema}  ({})",
            s.info.host,
            s.info.port,
            t_str(Msg::SyncSameServerTag)
        );
        Self {
            key: format!("sch:{}:{db}:{schema}", s.conn.id()),
            info,
            schema: schema.to_string(),
            short_name,
            label,
        }
    }

    async fn open(self) -> AceResult<Endpoint> {
        if self.info.engine == EngineKind::Sqlite {
            let path = self.info.database.as_deref().unwrap_or("");
            if !std::path::Path::new(path).is_file() {
                return Err(AceError::msg("Select an existing SQLite file"));
            }
        }
        let (conn, tunnel) = open_raw_connection(&self.info).await?;
        let conn = std::sync::Arc::new(LoggedConnection::new(
            conn,
            super::console::ConsoleLog::new(),
            self.schema.clone(),
            tunnel,
        ));
        Ok(Endpoint {
            connection: conn,
            namespace: self.schema,
        })
    }
}

fn same_endpoint(a: &Site, b: &Site) -> bool {
    if a.info.engine != b.info.engine {
        return false;
    }
    if a.info.engine == EngineKind::Sqlite {
        let canon = |p: &Option<String>| {
            p.as_ref()
                .and_then(|s| std::fs::canonicalize(s).ok())
                .or_else(|| p.as_ref().map(std::path::PathBuf::from))
        };
        canon(&a.info.database).is_some_and(|x| Some(x) == canon(&b.info.database))
    } else {
        a.info.host.eq_ignore_ascii_case(&b.info.host)
            && a.info.port == b.info.port
            && a.info.socket_path == b.info.socket_path
            && a.info.database == b.info.database
            && a.info.method == b.info.method
            && a.info.ssh == b.info.ssh
            && a.schema == b.schema
    }
}

fn is_system_database(engine: EngineKind, db: &str) -> bool {
    match engine {
        EngineKind::Mysql | EngineKind::MariaDb => matches!(
            db.to_ascii_lowercase().as_str(),
            "information_schema" | "mysql" | "performance_schema" | "sys"
        ),
        e if e.is_postgres_family() => {
            matches!(db.to_ascii_lowercase().as_str(), "template0" | "template1")
        }
        _ => false,
    }
}

#[derive(Clone, Debug)]
pub struct SyncConfirmState {
    pub tab_id: Uuid,
    pub engine_name: String,
    pub source_label: String,
    pub target_label: String,
    pub mode: Mode,
    pub table_count: usize,
    pub ddl_count: usize,
    pub insert_rows: u64,
    pub update_rows: u64,
    pub skipped_count: usize,
}

#[derive(Clone, PartialEq, Eq, Default)]
struct EndpointFingerprint {
    sources: Vec<(String, String)>,
    targets: Vec<(String, String)>,
    source_key: String,
    target_key: Option<String>,
}

pub struct SyncState {
    source: Site,
    target: Option<Site>,
    sources: Vec<Site>,
    targets: Vec<Site>,
    source_select: Entity<SelectState<SearchableVec<SelectOption>>>,
    target_select: Entity<SelectState<SearchableVec<SelectOption>>>,
    endpoint_fingerprint: EndpointFingerprint,

    scope: SyncScope,
    data_policy: DataPolicy,
    /// When set, each table is one write transaction and rolls back as a whole on error; otherwise commits per batch.
    use_transaction: bool,
    tables: Vec<(String, bool)>,
    loading_tables: bool,
    pub(crate) table_filter: Entity<InputState>,
    only_diffs: bool,
    active_table: Option<String>,

    plan: Option<Plan>,
    status: String,
    status_is_error: bool,
    pub(super) running: Option<CancelToken>,
    running_apply: bool,
    _subscriptions: Vec<Subscription>,
}

fn is_system_schema(schema: &str) -> bool {
    let lower = schema.to_ascii_lowercase();
    matches!(lower.as_str(), "pg_catalog" | "information_schema")
        || lower.starts_with("pg_toast")
        || lower.starts_with("pg_temp")
}

fn close_plan_in_background(plan: Option<Plan>) {
    if let Some(plan) = plan {
        let pair = plan.into_pair();
        tokio_rt().spawn(async move {
            pair.close().await;
        });
    }
}

impl Drop for SyncState {
    fn drop(&mut self) {
        if let Some(c) = &self.running {
            c.cancel();
        }
        close_plan_in_background(self.plan.take());
    }
}

impl SyncState {
    pub fn tab_title(&self) -> String {
        let prefix = t_str(Msg::SyncShortTitle);
        if let Some(target) = &self.target {
            format!(
                "{prefix} · {} → {}",
                self.source.short_name, target.short_name
            )
        } else {
            format!("{prefix} · {}", self.source.short_name)
        }
    }

    fn reset_plan(&mut self) {
        close_plan_in_background(self.plan.take());
        self.status.clear();
        self.status_is_error = false;
        self.active_table = None;
    }

    fn initial_compare_mode(&self) -> Mode {
        match self.scope {
            SyncScope::Structure | SyncScope::StructureAndData => Mode::Structure,
            SyncScope::Data => self.data_policy.to_mode(),
        }
    }

    fn current_display_mode(&self) -> Mode {
        self.plan
            .as_ref()
            .map(Plan::mode)
            .unwrap_or_else(|| self.initial_compare_mode())
    }
}

impl AceApp {
    fn collect_sync_sites(&self) -> Vec<Site> {
        let mut sites: Vec<Site> = Vec::new();
        for tab in &self.tabs {
            if let Some(session) = &tab.session {
                let site = Site::from_session(session);
                if !sites.iter().any(|existing| same_endpoint(existing, &site)) {
                    sites.push(site);
                }
            }
        }
        for tab in &self.tabs {
            let Some(session) = &tab.session else {
                continue;
            };
            if session.info.engine == EngineKind::Sqlite {
                continue;
            }
            if session.info.engine.is_postgres_family() && !session.current_db.is_empty() {
                for schema in &session.schemas {
                    if schema.is_empty() || is_system_schema(schema) {
                        continue;
                    }
                    let candidate = Site::from_same_db_schema(session, schema);
                    if !sites
                        .iter()
                        .any(|existing| same_endpoint(existing, &candidate))
                    {
                        sites.push(candidate);
                    }
                }
            }
            for db in &session.databases {
                if db.is_empty() || is_system_database(session.info.engine, db) {
                    continue;
                }
                let candidate = Site::from_same_server_db(session, db);
                if !sites
                    .iter()
                    .any(|existing| same_endpoint(existing, &candidate))
                {
                    sites.push(candidate);
                }
            }
        }
        sites
    }

    fn sync_by_tab(&self, tab_id: Uuid) -> Option<&SyncState> {
        self.tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.sync.as_deref())
    }

    fn sync_by_tab_mut(&mut self, tab_id: Uuid) -> Option<&mut SyncState> {
        self.tabs
            .iter_mut()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.sync.as_deref_mut())
    }

    pub(super) fn open_sync(
        &mut self,
        table: Option<String>,
        scope: SyncScope,
        data_policy: DataPolicy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.active_tab().session.as_ref() else {
            return;
        };
        let source = Site::from_session(s);
        let tables: Vec<(String, bool)> = s
            .current_objects()
            .iter()
            .filter(|o| o.kind == ObjectKind::Table)
            .map(|o| (o.name.clone(), table.as_ref() == Some(&o.name)))
            .collect();

        let all_sites = self.collect_sync_sites();
        let mut sources = all_sites.clone();
        if !sources.iter().any(|x| same_endpoint(x, &source)) {
            sources.insert(0, source.clone());
        }
        let targets: Vec<Site> = all_sites
            .into_iter()
            .filter(|x| x.info.engine == source.info.engine && !same_endpoint(x, &source))
            .collect();
        let initial_target = if targets.len() == 1 {
            Some(targets[0].clone())
        } else {
            None
        };

        let source_opts: Vec<SelectOption> = sources
            .iter()
            .map(|site| SelectOption::new(site.key.clone(), site.label.clone()))
            .collect();
        let target_opts: Vec<SelectOption> = targets
            .iter()
            .map(|site| SelectOption::new(site.key.clone(), site.label.clone()))
            .collect();

        let source_select = new_select(window, cx, source_opts, Some(&source.key), true);
        let target_select = cx.new(|cx| {
            let ix = initial_target.as_ref().and_then(|t_site| {
                targets
                    .iter()
                    .position(|x| x.key == t_site.key)
                    .map(IndexPath::new)
            });
            SelectState::new(SearchableVec::new(target_opts), ix, window, cx).searchable(true)
        });
        let table_filter = new_input(window, cx, "", t(Msg::FilterTables), false);

        let tab_id = Uuid::new_v4();
        let mut subs = Vec::new();
        subs.push(
            cx.subscribe_in(&table_filter, window, |_this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );
        subs.push(cx.subscribe_in(
            &source_select,
            window,
            move |this, _, ev: &SelectEvent<SearchableVec<SelectOption>>, window, cx| {
                if let SelectEvent::Confirm(Some(key)) = ev {
                    this.select_sync_source(tab_id, key.as_ref(), window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &target_select,
            window,
            move |this, _, ev: &SelectEvent<SearchableVec<SelectOption>>, _, cx| {
                if let SelectEvent::Confirm(Some(key)) = ev {
                    this.select_sync_target(tab_id, key.as_ref(), cx);
                }
            },
        ));

        let fingerprint = EndpointFingerprint {
            sources: sources
                .iter()
                .map(|x| (x.key.clone(), x.label.clone()))
                .collect(),
            targets: targets
                .iter()
                .map(|x| (x.key.clone(), x.label.clone()))
                .collect(),
            source_key: source.key.clone(),
            target_key: initial_target.as_ref().map(|x| x.key.clone()),
        };

        let sync_state = SyncState {
            source,
            target: initial_target,
            sources,
            targets,
            source_select,
            target_select,
            endpoint_fingerprint: fingerprint,
            scope,
            data_policy,
            use_transaction: false,
            tables,
            loading_tables: false,
            table_filter,
            only_diffs: false,
            active_table: None,
            plan: None,
            status: String::new(),
            status_is_error: false,
            running: None,
            running_apply: false,
            _subscriptions: subs,
        };

        let draft = create_draft(window, cx);
        self.tabs.push(WorkspaceTab {
            id: tab_id,
            draft,
            session: None,
            sync: Some(Box::new(sync_state)),
        });
        self.active_tab = self.tabs.len() - 1;
        cx.notify();
    }

    fn refresh_sync_endpoints_if_needed(
        &mut self,
        tab_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let all_sites = self.collect_sync_sites();
        let Some(sync) = self.sync_by_tab(tab_id) else {
            return;
        };
        if sync.running.is_some() {
            return;
        }
        let current_source = sync.source.clone();
        let current_target = sync.target.clone();

        let mut sources = all_sites.clone();
        let resolved_source = sources
            .iter()
            .find(|x| x.key == current_source.key || same_endpoint(x, &current_source))
            .cloned()
            .unwrap_or_else(|| {
                sources.insert(0, current_source.clone());
                current_source.clone()
            });

        let mut targets: Vec<Site> = all_sites
            .into_iter()
            .filter(|x| {
                x.info.engine == resolved_source.info.engine && !same_endpoint(x, &resolved_source)
            })
            .collect();

        let resolved_target = current_target.clone().and_then(|t_site| {
            if t_site.info.engine != resolved_source.info.engine
                || same_endpoint(&t_site, &resolved_source)
            {
                return None;
            }
            if let Some(found) = targets
                .iter()
                .find(|x| x.key == t_site.key || same_endpoint(x, &t_site))
            {
                Some(found.clone())
            } else {
                targets.insert(0, t_site.clone());
                Some(t_site)
            }
        });

        let next_fp = EndpointFingerprint {
            sources: sources
                .iter()
                .map(|x| (x.key.clone(), x.label.clone()))
                .collect(),
            targets: targets
                .iter()
                .map(|x| (x.key.clone(), x.label.clone()))
                .collect(),
            source_key: resolved_source.key.clone(),
            target_key: resolved_target.as_ref().map(|x| x.key.clone()),
        };

        let source_changed = !same_endpoint(&current_source, &resolved_source);
        let target_changed = match (&current_target, &resolved_target) {
            (Some(current), Some(resolved)) => !same_endpoint(current, resolved),
            (None, None) => false,
            _ => true,
        };
        if next_fp == sync.endpoint_fingerprint && !source_changed && !target_changed {
            return;
        }

        let source_select = sync.source_select.clone();
        let target_select = sync.target_select.clone();
        let source_opts: Vec<SelectOption> = sources
            .iter()
            .map(|x| SelectOption::new(x.key.clone(), x.label.clone()))
            .collect();
        let target_opts: Vec<SelectOption> = targets
            .iter()
            .map(|x| SelectOption::new(x.key.clone(), x.label.clone()))
            .collect();
        let target_ix = resolved_target.as_ref().and_then(|t_site| {
            targets
                .iter()
                .position(|x| x.key == t_site.key)
                .map(IndexPath::new)
        });

        if let Some(sync) = self.sync_by_tab_mut(tab_id) {
            sync.source = resolved_source.clone();
            sync.target = resolved_target;
            sync.sources = sources;
            sync.targets = targets;
            sync.endpoint_fingerprint = next_fp;
            if source_changed || target_changed {
                sync.reset_plan();
            }
        }

        replace_select_items(
            &source_select,
            source_opts,
            Some(&resolved_source.key),
            window,
            cx,
        );
        target_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(target_opts), window, cx);
            sel.set_selected_index(target_ix, window, cx);
        });
        if source_changed {
            self.load_tables_for_sync_source(tab_id, resolved_source, None, window, cx);
        }
    }

    fn select_sync_source(
        &mut self,
        tab_id: Uuid,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(new_source) = self.sync_by_tab(tab_id).and_then(|s| {
            if s.running.is_some() || s.source.key == key {
                return None;
            }
            s.sources.iter().find(|x| x.key == key).cloned()
        }) else {
            return;
        };
        if let Some(sync) = self.sync_by_tab_mut(tab_id) {
            sync.source = new_source.clone();
            if sync.target.as_ref().is_some_and(|t_site| {
                t_site.info.engine != new_source.info.engine || same_endpoint(t_site, &new_source)
            }) {
                sync.target = None;
            }
            sync.reset_plan();
        }
        self.load_tables_for_sync_source(tab_id, new_source, None, window, cx);
        self.refresh_sync_endpoints_if_needed(tab_id, window, cx);
        cx.notify();
    }

    fn select_sync_target(&mut self, tab_id: Uuid, key: &str, cx: &mut Context<Self>) {
        if let Some(sync) = self.sync_by_tab_mut(tab_id) {
            if sync.running.is_some() {
                return;
            }
            if let Some(found) = sync.targets.iter().find(|x| x.key == key).cloned() {
                if sync.target.as_ref().is_some_and(|cur| cur.key == found.key) {
                    return;
                }
                sync.target = Some(found);
                sync.endpoint_fingerprint.target_key = sync.target.as_ref().map(|x| x.key.clone());
                sync.reset_plan();
                cx.notify();
            }
        }
    }

    fn swap_sync_endpoints(&mut self, tab_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some((old_source, old_target, checked)) = self.sync_by_tab(tab_id).and_then(|s| {
            if s.running.is_some() {
                return None;
            }
            let target = s.target.clone()?;
            let checked: std::collections::HashSet<String> = s
                .tables
                .iter()
                .filter(|(_, on)| *on)
                .map(|(n, _)| n.clone())
                .collect();
            Some((s.source.clone(), target, checked))
        }) else {
            return;
        };
        if let Some(sync) = self.sync_by_tab_mut(tab_id) {
            sync.source = old_target.clone();
            sync.target = Some(old_source);
            sync.reset_plan();
        }
        self.load_tables_for_sync_source(tab_id, old_target, Some(checked), window, cx);
        self.refresh_sync_endpoints_if_needed(tab_id, window, cx);
        cx.notify();
    }

    fn load_tables_for_sync_source(
        &mut self,
        tab_id: Uuid,
        source: Site,
        preserve_checked: Option<std::collections::HashSet<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Fast path: reuse table list from an open tab pointing at the exact same endpoint
        // when that schema's object list is already cached.
        let open_tables: Option<Vec<String>> = self.tabs.iter().find_map(|tab| {
            let s = tab.session.as_ref()?;
            let site = Site::from_session(s);
            if same_endpoint(&site, &source) && s.has_schema_objects_loaded(&source.schema) {
                Some(
                    s.objects_in_schema(&source.schema)
                        .iter()
                        .filter(|o| o.kind == ObjectKind::Table)
                        .map(|o| o.name.clone())
                        .collect(),
                )
            } else {
                None
            }
        });
        if let Some(names) = open_tables {
            if let Some(sync) = self.sync_by_tab_mut(tab_id) {
                sync.loading_tables = false;
                sync.tables = names
                    .into_iter()
                    .map(|n| {
                        let on = preserve_checked
                            .as_ref()
                            .is_some_and(|set| set.contains(&n));
                        (n, on)
                    })
                    .collect();
                cx.notify();
            }
            return;
        }

        // Fallback: fetch table list asynchronously from the same-server database.
        if let Some(sync) = self.sync_by_tab_mut(tab_id) {
            sync.loading_tables = true;
            sync.tables.clear();
            cx.notify();
        }
        let expected_key = source.key.clone();
        let task = tokio_rt().spawn(async move {
            let end = source.open().await?;
            let objects = end.connection.list_objects(&end.namespace).await?;
            let _ = end.connection.close().await;
            Ok::<_, AceError>(
                objects
                    .into_iter()
                    .filter(|o| o.kind == ObjectKind::Table)
                    .map(|o| o.name)
                    .collect::<Vec<_>>(),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task
                .await
                .unwrap_or_else(|e| Err(AceError::msg(e.to_string())));
            this.update_in(cx, |app, _, cx| {
                if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                    if sync.source.key != expected_key {
                        return;
                    }
                    sync.loading_tables = false;
                    match result {
                        Ok(names) => {
                            sync.tables = names
                                .into_iter()
                                .map(|n| {
                                    let on = preserve_checked
                                        .as_ref()
                                        .is_some_and(|set| set.contains(&n));
                                    (n, on)
                                })
                                .collect();
                        }
                        Err(e) => {
                            sync.status = e.to_string();
                            sync.status_is_error = true;
                        }
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn request_sync_apply_confirm(&mut self, tab_id: Uuid, cx: &mut Context<Self>) {
        let Some(sync) = self.sync_by_tab(tab_id) else {
            return;
        };
        if sync.running.is_some() {
            return;
        }
        let Some(target) = sync.target.as_ref() else {
            return;
        };
        let Some(plan) = sync.plan.as_ref() else {
            return;
        };
        if !plan.pending() {
            return;
        }
        let mode = plan.mode();
        let mut table_count = 0usize;
        let mut ddl_count = 0usize;
        let mut insert_rows = 0u64;
        let mut update_rows = 0u64;
        let mut skipped_count = 0usize;

        for t in plan.tables() {
            if t.blocked.is_some() {
                skipped_count += 1;
                continue;
            }
            if t.pending(mode) {
                table_count += 1;
                ddl_count += t.selected_count();
                if let Some(c) = &t.counts {
                    insert_rows += c.insert;
                    if mode == Mode::Merge {
                        update_rows += c.update;
                    }
                }
            }
        }

        self.modal = Some(ModalState::ConfirmSyncApply(Box::new(SyncConfirmState {
            tab_id,
            engine_name: sync.source.info.engine.display_name().to_string(),
            source_label: sync.source.label.clone(),
            target_label: target.label.clone(),
            mode,
            table_count,
            ddl_count,
            insert_rows,
            update_rows,
            skipped_count,
        })));
        cx.notify();
    }

    pub(crate) fn start_sync(
        &mut self,
        tab_id: Uuid,
        apply: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_sync_endpoints_if_needed(tab_id, window, cx);
        let Some(sync) = self.sync_by_tab_mut(tab_id) else {
            return;
        };
        if sync.running.is_some() {
            return;
        }
        let Some(target) = sync.target.clone() else {
            return;
        };
        let source = sync.source.clone();
        let names: Vec<_> = sync
            .tables
            .iter()
            .filter(|(_, b)| *b)
            .map(|(n, _)| n.clone())
            .collect();
        if names.is_empty() {
            return;
        }

        let plan = if apply {
            let taken = sync.plan.take();
            if taken.is_none() {
                return;
            }
            taken
        } else {
            close_plan_in_background(sync.plan.take());
            None
        };

        let mode = if apply {
            plan.as_ref()
                .map(Plan::mode)
                .unwrap_or_else(|| sync.initial_compare_mode())
        } else {
            sync.initial_compare_mode()
        };
        let combined = sync.scope == SyncScope::StructureAndData;
        let data_mode = sync.data_policy.to_mode();
        let commit = if sync.use_transaction {
            Commit::Table
        } else {
            Commit::Batch
        };

        let cancel = CancelToken::new();
        sync.running = Some(cancel.clone());
        sync.running_apply = apply;
        sync.status = t_str(Msg::SyncConnecting).to_string();
        sync.status_is_error = false;
        let target_for_refresh = target.clone();
        let target_schema = target.schema.clone();
        cx.notify();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio_rt().spawn(async move {
            let report = |msg| {
                let _ = tx.send(msg);
            };
            let pair = if let Some(plan) = plan {
                let pair = plan.pair();
                if apply {
                    if let Err(err) = plan.apply(commit, &cancel, report).await {
                        pair.close().await;
                        return Err(err);
                    }
                }
                pair
            } else {
                let src = source.open().await?;
                let dst = match target.open().await {
                    Ok(dst) => dst,
                    Err(err) => {
                        let _ = src.connection.close().await;
                        return Err(err.into());
                    }
                };
                match Pair::new(src.clone(), dst.clone()).await {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = tokio::join!(src.connection.close(), dst.connection.close());
                        return Err(err);
                    }
                }
            };
            let mut next = match pair.compare(&names, mode, &cancel, report).await {
                Ok(plan) => plan,
                Err(err) => {
                    pair.close().await;
                    return Err(err);
                }
            };
            if combined
                && mode == Mode::Structure
                && !next.pending()
                && next.tables().iter().all(|t| t.blocked.is_none())
            {
                next = match pair.compare(&names, data_mode, &cancel, report).await {
                    Ok(plan) => plan,
                    Err(err) => {
                        pair.close().await;
                        return Err(err);
                    }
                };
            }
            let objects = if apply {
                pair.target_objects().await.ok()
            } else {
                None
            };
            Ok::<_, SyncError>((next, objects))
        });

        cx.spawn_in(window, async move |this, cx| {
            while let Some(line) = rx.recv().await {
                this.update_in(cx, |app, _, cx| {
                    if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                        sync.status = line;
                        cx.notify();
                    }
                })
                .ok();
            }
            let result = task
                .await
                .unwrap_or_else(|e| Err(AceError::msg(e.to_string()).into()));
            this.update_in(cx, |app, _, cx| {
                let Some(sync) = app.sync_by_tab_mut(tab_id) else {
                    return;
                };
                sync.running = None;
                sync.running_apply = false;
                match result {
                    Ok((plan, objects)) => {
                        sync.status = if plan.mode() != mode {
                            t_str(Msg::SyncReviewDataComparison)
                        } else if apply {
                            t_str(Msg::SyncRechecked)
                        } else {
                            t_str(Msg::SyncComparedNoWrites)
                        }
                        .to_string();
                        sync.status_is_error = false;
                        // Keep currently inspected table if still present; otherwise auto-open first table with diffs when only 1 table was compared.
                        let keep_active = sync
                            .active_table
                            .as_ref()
                            .is_some_and(|name| plan.tables().iter().any(|t| &t.name == name));
                        if !keep_active {
                            if plan.tables().len() == 1 {
                                sync.active_table = Some(plan.tables()[0].name.clone());
                            } else {
                                sync.active_table = None;
                            }
                        }
                        sync.plan = Some(plan);
                        if let Some(objects) = objects {
                            for dst in app.tabs.iter_mut().filter_map(|t| t.session.as_mut()) {
                                let dst_site = Site::from_session(dst);
                                let matches_endpoint = same_endpoint(&dst_site, &target_for_refresh)
                                    || (dst.info.engine.is_postgres_family()
                                        && dst.info.engine == target_for_refresh.info.engine
                                        && dst.info.host.eq_ignore_ascii_case(&target_for_refresh.info.host)
                                        && dst.info.port == target_for_refresh.info.port
                                        && dst.current_db
                                            == target_for_refresh
                                                .info
                                                .database
                                                .as_deref()
                                                .unwrap_or(""));
                                if matches_endpoint {
                                    dst.replace_schema_objects(&target_schema, objects.clone());
                                    dst.schema_catalog
                                        .set_schema_tables(&target_schema, &objects);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        sync.status_is_error = true;
                        let stopped = if apply {
                            t_str(Msg::SyncApplyStopped)
                        } else {
                            t_str(Msg::SyncCompareStopped)
                        };
                        sync.status = if e.is_cancelled() {
                            stopped.to_string()
                        } else {
                            format!("{stopped} · {}", sync_error(&e))
                        };
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn stop_sync(&mut self, tab_id: Uuid, cx: &mut Context<Self>) {
        if let Some(sync) = self.sync_by_tab(tab_id) {
            if let Some(cancel) = &sync.running {
                cancel.cancel();
                cx.notify();
            }
        }
    }

    fn save_sync_ddl(&mut self, tab_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self
            .sync_by_tab(tab_id)
            .and_then(|s| s.plan.as_ref())
            .map(Plan::sql)
            .filter(|sql| !sql.is_empty())
        else {
            return;
        };
        let pick = cx.prompt_for_new_path(&default_export_dir(), Some("sync.sql"));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = pick.await else {
                return;
            };
            let result = tokio_rt()
                .spawn(async move { tokio::fs::write(path, sql).await })
                .await;
            this.update_in(cx, |app, _, cx| {
                if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                    match result {
                        Ok(Ok(())) => {
                            sync.status = t_str(Msg::SyncSqlExported).to_string();
                            sync.status_is_error = false;
                        }
                        Ok(Err(e)) => {
                            sync.status = e.to_string();
                            sync.status_is_error = true;
                        }
                        Err(e) => {
                            sync.status = e.to_string();
                            sync.status_is_error = true;
                        }
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn copy_table_sync_sql(&mut self, tab_id: Uuid, table_name: &str, cx: &mut Context<Self>) {
        let Some(sql) = self.sync_by_tab(tab_id).and_then(|s| {
            let plan = s.plan.as_ref()?;
            let tp = plan.tables().iter().find(|t| t.name == table_name)?;
            let lines: Vec<String> = tp
                .ddl
                .iter()
                .enumerate()
                .filter(|(i, _)| tp.selected(*i))
                .map(|(_, line)| format!("{line};"))
                .collect();
            if lines.is_empty() {
                None
            } else {
                Some(lines.join("\n"))
            }
        }) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
        if let Some(sync) = self.sync_by_tab_mut(tab_id) {
            sync.status = t_str(Msg::SyncSqlCopied).to_string();
            sync.status_is_error = false;
            cx.notify();
        }
    }

    // ─── Confirmation Modal ─────────────────────────────────────────────────

    pub(crate) fn render_sync_confirm_modal(
        &self,
        modal: &ModalState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ModalState::ConfirmSyncApply(cfg) = modal else {
            return None;
        };
        let tab_id = cfg.tab_id;
        let mode_label = match cfg.mode {
            Mode::Structure => t_str(Msg::SyncScopeStructure),
            Mode::Insert => t_str(Msg::SyncPolicyInsertOnly),
            Mode::Merge => t_str(Msg::SyncPolicyInsertAndUpdate),
        };
        let safety_hint = if cfg.mode == Mode::Structure {
            t(Msg::SyncSafetyHintDdl)
        } else {
            t(Msg::SyncSafetyHintData)
        };

        let mut summary =
            v_flex()
                .w_full()
                .gap(px(12.))
                // Source → Target card
                .child(
                    v_flex()
                        .w_full()
                        .p(px(12.))
                        .gap(px(8.))
                        .rounded(px(8.))
                        .bg(p.surface_subtle)
                        .border_1()
                        .border_color(p.border)
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(
                                    div()
                                        .w(px(82.))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(t(Msg::SyncConfirmSource)),
                                )
                                .child(
                                    div().flex_1().min_w_0().text_xs().text_color(p.text).child(
                                        format!("{} · {}", cfg.engine_name, cfg.source_label),
                                    ),
                                ),
                        )
                        .child(div().w_full().h(px(1.)).bg(p.hairline))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(
                                    div()
                                        .w(px(82.))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.danger)
                                        .child(t(Msg::SyncConfirmTarget)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px(px(8.))
                                        .py(px(4.))
                                        .rounded(px(5.))
                                        .bg(p.danger_subtle)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.danger)
                                        .child(cfg.target_label.clone()),
                                ),
                        ),
                )
                // Operation counts
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(6.))
                        .px(px(4.))
                        .child(kv_line(t(Msg::SyncConfirmMode), mode_label, p))
                        .child(kv_line(
                            t(Msg::SyncConfirmTables),
                            &cfg.table_count.to_string(),
                            p,
                        ))
                        .when(cfg.mode == Mode::Structure, |el| {
                            el.child(kv_line(
                                t(Msg::SyncConfirmDdlCount),
                                &cfg.ddl_count.to_string(),
                                p,
                            ))
                        })
                        .when(cfg.mode != Mode::Structure, |el| {
                            let rows_text = tf(
                                Msg::SyncConfirmRowsDetail,
                                &[
                                    ("insert", &cfg.insert_rows.to_string()),
                                    ("update", &cfg.update_rows.to_string()),
                                ],
                            );
                            el.child(kv_line(t(Msg::SyncConfirmRowChanges), &rows_text, p))
                        })
                        .when(cfg.skipped_count > 0, |el| {
                            el.child(kv_line(
                                t(Msg::SyncConfirmSkipped),
                                &cfg.skipped_count.to_string(),
                                p,
                            ))
                        }),
                );

        summary = summary.child(
            h_flex()
                .w_full()
                .p(px(10.))
                .gap(px(8.))
                .items_start()
                .rounded(px(6.))
                .bg(p.danger_subtle)
                .border_1()
                .border_color(p.danger)
                .child(
                    Icon::new(Lucide::TriangleAlert)
                        .size(px(14.))
                        .text_color(p.danger),
                )
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(p.text)
                        .child(safety_hint),
                ),
        );

        let footer = h_flex()
            .w_full()
            .justify_end()
            .gap(px(8.))
            .child(
                Button::new("sync-cfm-cancel")
                    .outline()
                    .small()
                    .label(t(Msg::Cancel))
                    .on_click(cx.listener(|app, _, _, cx| app.close_modal(cx))),
            )
            .child(
                Button::new("sync-cfm-go")
                    .danger()
                    .small()
                    .label(t(Msg::SyncConfirmAction))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.close_modal(cx);
                        app.start_sync(tab_id, true, window, cx);
                    })),
            );

        Some(modal_shell(
            t(Msg::SyncConfirmTitle),
            px(520.),
            p,
            cx,
            summary.into_any_element(),
            footer.into_any_element(),
        ))
    }

    // ─── Full-Tab Sync Workspace ────────────────────────────────────────────

    pub(crate) fn render_sync_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab_id = self.active_tab().id;
        self.refresh_sync_endpoints_if_needed(tab_id, window, cx);

        let p = Palette::for_app(cx);
        let Some(s) = self.sync_by_tab(tab_id) else {
            return div().flex_1().bg(p.window_bg).into_any_element();
        };

        let header = self.render_sync_header(tab_id, s, p, cx);
        let control_bar = self.render_sync_controls(tab_id, s, p, cx);
        let left_pane = self.render_sync_table_list(tab_id, s, p, cx);
        let right_pane = self.render_sync_detail_pane(tab_id, s, p, cx);
        let footer = self.render_sync_footer(tab_id, s, p, cx);

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(p.window_bg)
            .child(header)
            .child(control_bar)
            .child(
                div().flex_1().min_h_0().w_full().child(
                    h_resizable("sync-workspace-split")
                        .child(
                            resizable_panel()
                                .size(px(276.))
                                .size_range(px(210.)..px(440.))
                                .child(left_pane),
                        )
                        .child(resizable_panel().child(right_pane)),
                ),
            )
            .child(footer)
            .into_any_element()
    }

    fn render_sync_header(
        &self,
        tab_id: Uuid,
        s: &SyncState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = s.running.is_some();
        let can_swap = !busy && s.target.is_some();
        let engine_badge = s.source.info.engine.display_name();

        h_flex()
            .w_full()
            .px(px(16.))
            .py(px(12.))
            .gap(px(12.))
            .items_center()
            .bg(p.toolbar_bg)
            .border_b_1()
            .border_color(p.border)
            // Source card
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(5.))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                Icon::new(Lucide::Database)
                                    .size(px(12.))
                                    .text_color(p.accent),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_secondary)
                                    .child(t(Msg::SyncSourceReadOnly)),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(p.surface_subtle)
                                    .text_size(px(10.))
                                    .text_color(p.text_muted)
                                    .child(engine_badge),
                            ),
                    )
                    .child(
                        Select::new(&s.source_select)
                            .with_size(CONTROL_SIZE)
                            .disabled(busy)
                            .placeholder(t(Msg::SyncChooseSource)),
                    ),
            )
            // Swap direction button
            .child(
                v_flex().pt(px(18.)).items_center().child(
                    Button::new("sync-swap")
                        .outline()
                        .small()
                        .disabled(!can_swap)
                        .icon(Icon::new(Lucide::ArrowLeftRight).size(px(13.)))
                        .tooltip(t(Msg::SyncSwapTooltip))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.swap_sync_endpoints(tab_id, window, cx);
                        })),
                ),
            )
            // Target card
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(5.))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                Icon::new(Lucide::ArrowRight)
                                    .size(px(12.))
                                    .text_color(p.danger),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if s.target.is_some() {
                                        p.danger
                                    } else {
                                        p.text_secondary
                                    })
                                    .child(t(Msg::SyncTargetWrite)),
                            ),
                    )
                    .child(
                        Select::new(&s.target_select)
                            .with_size(CONTROL_SIZE)
                            .disabled(busy || s.targets.is_empty())
                            .placeholder(t(Msg::SyncChooseTarget)),
                    ),
            )
            .into_any_element()
    }

    fn render_sync_controls(
        &self,
        tab_id: Uuid,
        s: &SyncState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = s.running.is_some();
        let selected_count = s.tables.iter().filter(|(_, v)| *v).count();
        let show_policy = s.scope != SyncScope::Structure;
        let in_data_phase = s.scope == SyncScope::StructureAndData
            && s.plan
                .as_ref()
                .is_some_and(|plan| plan.mode() != Mode::Structure);

        let scope_buttons = [
            (SyncScope::Structure, t(Msg::SyncScopeStructure)),
            (
                SyncScope::StructureAndData,
                t(Msg::SyncScopeStructureAndData),
            ),
            (SyncScope::Data, t(Msg::SyncScopeData)),
        ];
        let policy_buttons = [
            (DataPolicy::InsertOnly, t(Msg::SyncPolicyInsertOnly)),
            (
                DataPolicy::InsertAndUpdate,
                t(Msg::SyncPolicyInsertAndUpdate),
            ),
        ];

        h_flex()
            .w_full()
            .px(px(16.))
            .py(px(8.))
            .gap(px(16.))
            .items_center()
            .bg(p.window_bg)
            .border_b_1()
            .border_color(p.border)
            // Scope segmented group
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(t(Msg::SyncScopeLabel)),
                    )
                    .child(
                        h_flex()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(6.))
                            .bg(p.surface_subtle)
                            .children(scope_buttons.into_iter().enumerate().map(
                                |(idx, (scope, label))| {
                                    let active = s.scope == scope;
                                    let btn = Button::new(("sync-scope", idx))
                                        .xsmall()
                                        .disabled(busy)
                                        .selected(active)
                                        .label(label)
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                                if sync.scope != scope {
                                                    sync.scope = scope;
                                                    sync.reset_plan();
                                                    cx.notify();
                                                }
                                            }
                                        }));
                                    if active {
                                        btn.primary()
                                    } else {
                                        btn.ghost()
                                    }
                                },
                            )),
                    ),
            )
            // Data write policy (when data sync is involved)
            .when(show_policy, |el| {
                el.child(div().w(px(1.)).h(px(18.)).bg(p.hairline)).child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(t(Msg::SyncPolicyLabel)),
                        )
                        .child(
                            h_flex()
                                .gap(px(2.))
                                .p(px(2.))
                                .rounded(px(6.))
                                .bg(p.surface_subtle)
                                .children(policy_buttons.into_iter().enumerate().map(
                                    |(idx, (policy, label))| {
                                        let active = s.data_policy == policy;
                                        let btn = Button::new(("sync-policy", idx))
                                            .xsmall()
                                            .disabled(busy)
                                            .selected(active)
                                            .label(label)
                                            .on_click(cx.listener(move |app, _, _, cx| {
                                                if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                                    if sync.data_policy != policy {
                                                        sync.data_policy = policy;
                                                        sync.reset_plan();
                                                        cx.notify();
                                                    }
                                                }
                                            }));
                                        if active {
                                            btn.primary()
                                        } else {
                                            btn.ghost()
                                        }
                                    },
                                )),
                        )
                        .child(
                            Checkbox::new("sync-use-transaction")
                                .xsmall()
                                .label(t(Msg::SyncUseTransaction))
                                .checked(s.use_transaction)
                                .disabled(busy)
                                .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                                    if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                        sync.use_transaction = *checked;
                                        cx.notify();
                                    }
                                })),
                        ),
                )
            })
            // Combined-mode 2-step indicator
            .when(s.scope == SyncScope::StructureAndData, |el| {
                el.child(div().w(px(1.)).h(px(18.)).bg(p.hairline)).child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(
                            div()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .text_size(px(11.))
                                .when(!in_data_phase, |d| {
                                    d.bg(p.accent_subtle)
                                        .text_color(p.accent)
                                        .font_weight(FontWeight::MEDIUM)
                                })
                                .when(in_data_phase, |d| d.text_color(p.success))
                                .child(t(Msg::SyncStepStructure)),
                        )
                        .child(
                            Icon::new(Lucide::ChevronRight)
                                .size(px(11.))
                                .text_color(p.text_disabled),
                        )
                        .child(
                            div()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .text_size(px(11.))
                                .when(in_data_phase, |d| {
                                    d.bg(p.accent_subtle)
                                        .text_color(p.accent)
                                        .font_weight(FontWeight::MEDIUM)
                                })
                                .when(!in_data_phase, |d| d.text_color(p.text_muted))
                                .child(t(Msg::SyncStepData)),
                        ),
                )
            })
            .child(div().flex_1())
            // Quick Compare trigger
            .child(
                Button::new("sync-top-compare")
                    .outline()
                    .small()
                    .loading(busy && !s.running_apply)
                    .disabled(busy || s.target.is_none() || selected_count == 0)
                    .icon(Icon::new(Lucide::RefreshCw).size(px(12.)))
                    .label(if s.plan.is_some() {
                        t(Msg::SyncRecompare)
                    } else {
                        t(Msg::SyncCompare)
                    })
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.start_sync(tab_id, false, window, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_sync_table_list(
        &self,
        tab_id: Uuid,
        s: &SyncState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = s.running.is_some();
        let filter = s
            .table_filter
            .read(cx)
            .value()
            .to_string()
            .to_ascii_lowercase();
        let total = s.tables.len();
        let checked_count = s.tables.iter().filter(|(_, on)| *on).count();
        let all_checked = total > 0 && checked_count == total;
        let has_plan = s.plan.is_some();
        let mode = s.current_display_mode();

        let mut rows: Vec<AnyElement> = Vec::new();

        if has_plan {
            let overview_active = s.active_table.is_none();
            rows.push(
                h_flex()
                    .id("sync-overview-row")
                    .h(px(28.))
                    .w_full()
                    .px(px(10.))
                    .mb(px(4.))
                    .gap(px(7.))
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(overview_active, |el| el.bg(p.selected_bg))
                    .when(!overview_active, |el| el.hover(|h| h.bg(p.hover_bg)))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                            sync.active_table = None;
                            cx.notify();
                        }
                    }))
                    .child(Icon::new(Lucide::Columns3).size(px(12.)).text_color(
                        if overview_active {
                            p.accent
                        } else {
                            p.text_muted
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .when(overview_active, |el| {
                                el.font_weight(FontWeight::SEMIBOLD).text_color(p.text)
                            })
                            .when(!overview_active, |el| el.text_color(p.text_secondary))
                            .child(t(Msg::SyncOverview)),
                    )
                    .into_any_element(),
            );
            rows.push(
                div()
                    .w_full()
                    .h(px(1.))
                    .mb(px(4.))
                    .bg(p.hairline)
                    .into_any_element(),
            );
        }

        for (idx, (name, checked)) in s.tables.iter().enumerate() {
            if !filter.is_empty() && !name.to_ascii_lowercase().contains(&filter) {
                continue;
            }
            let table_plan = s
                .plan
                .as_ref()
                .and_then(|plan| plan.tables().iter().find(|tp| &tp.name == name));
            if s.only_diffs && has_plan {
                let keep = table_plan.is_some_and(|tp| {
                    tp.pending(mode) || tp.blocked.is_some() || !tp.notes.is_empty()
                });
                if !keep {
                    continue;
                }
            }

            let is_active = s.active_table.as_deref() == Some(name.as_str());
            let row_name = name.clone();
            let badge = table_plan.map(|tp| table_status_badge(tp, mode, p));

            rows.push(
                h_flex()
                    .id(SharedString::from(format!("sync-tbl-row-{idx}")))
                    .h(px(28.))
                    .w_full()
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(5.))
                    .when(is_active, |el| el.bg(p.selected_bg))
                    .when(!is_active, |el| el.hover(|h| h.bg(p.hover_bg)))
                    .child(
                        div()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Checkbox::new(SharedString::from(format!("sync-tbl-chk-{idx}")))
                                    .with_size(CONTROL_SIZE)
                                    .checked(*checked)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |app, val: &bool, _, cx| {
                                        if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                            if let Some(entry) = sync.tables.get_mut(idx) {
                                                entry.1 = *val;
                                                sync.reset_plan();
                                                cx.notify();
                                            }
                                        }
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("sync-tbl-open-{idx}")))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .gap(px(6.))
                            .items_center()
                            .cursor_pointer()
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                    if sync.plan.is_some() {
                                        sync.active_table = Some(row_name.clone());
                                    } else if !busy {
                                        if let Some(entry) = sync.tables.get_mut(idx) {
                                            entry.1 = !entry.1;
                                        }
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(
                                Icon::new(Lucide::Table2)
                                    .size(px(12.))
                                    .text_color(if is_active { p.accent } else { p.text_muted }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .when(is_active, |el| {
                                        el.font_weight(FontWeight::MEDIUM).text_color(p.text)
                                    })
                                    .when(!is_active, |el| {
                                        el.text_color(if *checked {
                                            p.text
                                        } else {
                                            p.text_secondary
                                        })
                                    })
                                    .child(name.clone()),
                            )
                            .when_some(badge, |el, b| el.child(b)),
                    )
                    .into_any_element(),
            );
        }

        if rows.is_empty() {
            rows.push(
                div()
                    .px(px(12.))
                    .py(px(20.))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(if s.loading_tables {
                        t(Msg::SyncLoadingTables)
                    } else if s.tables.is_empty() {
                        t(Msg::NoTablesInDatabase)
                    } else {
                        t(Msg::SyncNoMatchingTables)
                    })
                    .into_any_element(),
            );
        }

        v_flex()
            .size_full()
            .bg(p.sidebar_bg)
            // Search box
            .child(
                div().px(px(10.)).pt(px(10.)).pb(px(6.)).child(
                    Input::new(&s.table_filter)
                        .with_size(CONTROL_SIZE)
                        .cleanable(true)
                        .prefix(
                            Icon::new(Lucide::Search)
                                .size(px(12.))
                                .text_color(p.text_muted),
                        ),
                ),
            )
            // Bulk selection & filter actions
            .child(
                h_flex()
                    .px(px(10.))
                    .pb(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .border_b_1()
                    .border_color(p.hairline)
                    .child(
                        Button::new("sync-toggle-all")
                            .ghost()
                            .xsmall()
                            .disabled(busy || total == 0)
                            .label(if all_checked {
                                t(Msg::SyncClearAll)
                            } else {
                                t(Msg::SyncSelectAll)
                            })
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                    let target_val = !all_checked;
                                    for (_, v) in &mut sync.tables {
                                        *v = target_val;
                                    }
                                    sync.reset_plan();
                                    cx.notify();
                                }
                            })),
                    )
                    .when(has_plan, |el| {
                        el.child(
                            Button::new("sync-only-diffs")
                                .ghost()
                                .xsmall()
                                .toggled(s.only_diffs)
                                .label(t(Msg::SyncOnlyDiffs))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                        sync.only_diffs = !sync.only_diffs;
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(p.text_muted)
                            .child(format!("{checked_count}/{total}")),
                    ),
            )
            // Scrollable table list
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(v_flex().w_full().p(px(6.)).gap(px(2.)).children(rows)),
            )
            .into_any_element()
    }

    fn render_sync_detail_pane(
        &self,
        tab_id: Uuid,
        s: &SyncState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(plan) = &s.plan else {
            return self.render_sync_empty_guide(tab_id, s, p, cx);
        };

        if let Some(active_name) = s.active_table.as_deref() {
            if let Some((table_idx, tp)) = plan
                .tables()
                .iter()
                .enumerate()
                .find(|(_, tp)| tp.name == active_name)
            {
                return self.render_sync_table_detail(tab_id, s, plan.mode(), table_idx, tp, p, cx);
            }
        }

        self.render_sync_overview(tab_id, plan, p, cx)
    }

    fn render_sync_empty_guide(
        &self,
        tab_id: Uuid,
        s: &SyncState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = s.running.is_some();
        let selected_count = s.tables.iter().filter(|(_, on)| *on).count();
        let no_targets = s.targets.is_empty();
        let ready = !busy && s.target.is_some() && selected_count > 0;

        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p(px(32.))
            .child(
                v_flex()
                    .w(px(480.))
                    .max_w_full()
                    .p(px(24.))
                    .gap(px(14.))
                    .rounded(px(10.))
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .items_center()
                            .child(
                                div()
                                    .size(px(32.))
                                    .rounded(px(8.))
                                    .bg(p.accent_subtle)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(Lucide::ArrowLeftRight)
                                            .size(px(16.))
                                            .text_color(p.accent),
                                    ),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(t(Msg::SyncEmptyGuideTitle)),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(t(Msg::SyncEmptyGuideBody)),
                    )
                    .when(no_targets, |el| {
                        el.child(
                            v_flex()
                                .p(px(12.))
                                .gap(px(8.))
                                .rounded(px(8.))
                                .bg(p.surface_subtle)
                                .border_1()
                                .border_color(p.border)
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.warning)
                                        .child(t(Msg::SyncNoTargetsHint)),
                                )
                                .child(
                                    h_flex().child(
                                        Button::new("sync-open-new-tab")
                                            .outline()
                                            .small()
                                            .icon(Icon::new(Lucide::Plus).size(px(12.)))
                                            .label(t(Msg::NewConnectionTab))
                                            .on_click(cx.listener(|app, _, window, cx| {
                                                app.new_tab(window, cx);
                                            })),
                                    ),
                                ),
                        )
                    })
                    .when(ready, |el| {
                        el.child(
                            h_flex().pt(px(4.)).child(
                                Button::new("sync-empty-compare")
                                    .primary()
                                    .small()
                                    .icon(Icon::new(Lucide::Play).size(px(12.)))
                                    .label(t(Msg::SyncCompare))
                                    .on_click(cx.listener(move |app, _, window, cx| {
                                        app.start_sync(tab_id, false, window, cx);
                                    })),
                            ),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_sync_overview(
        &self,
        tab_id: Uuid,
        plan: &Plan,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mode = plan.mode();
        let mut pending_tables = 0usize;
        let mut skipped_tables = 0usize;
        let mut clean_tables = 0usize;
        let mut total_ddl = 0usize;
        let mut total_insert = 0u64;
        let mut total_update = 0u64;

        for tp in plan.tables() {
            if tp.blocked.is_some() {
                skipped_tables += 1;
            } else if tp.pending(mode) {
                pending_tables += 1;
                total_ddl += tp.selected_count();
                if let Some(c) = &tp.counts {
                    total_insert += c.insert;
                    if mode == Mode::Merge {
                        total_update += c.update;
                    }
                }
            } else {
                clean_tables += 1;
            }
        }

        let summary_line = tf(
            Msg::SyncTablesSummary,
            &[
                ("pending", &pending_tables.to_string()),
                ("skipped", &skipped_tables.to_string()),
                ("clean", &clean_tables.to_string()),
            ],
        );

        let mut cards = v_flex().w_full().p(px(20.)).gap(px(14.));

        // Top KPI cards
        cards = cards
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(t(Msg::SyncOverview)),
                    )
                    .child(div().text_xs().text_color(p.text_muted).child(summary_line)),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .child(stat_card(
                        t(Msg::SyncConfirmTables),
                        pending_tables.to_string(),
                        if pending_tables > 0 {
                            p.accent
                        } else {
                            p.text_muted
                        },
                        p,
                    ))
                    .when(mode == Mode::Structure, |el| {
                        el.child(stat_card(
                            t(Msg::SyncConfirmDdlCount),
                            total_ddl.to_string(),
                            if total_ddl > 0 {
                                p.accent
                            } else {
                                p.text_muted
                            },
                            p,
                        ))
                    })
                    .when(mode != Mode::Structure, |el| {
                        el.child(stat_card(
                            t(Msg::SyncDataStatsInsert),
                            total_insert.to_string(),
                            if total_insert > 0 {
                                p.accent
                            } else {
                                p.text_muted
                            },
                            p,
                        ))
                        .child(stat_card(
                            if mode == Mode::Merge {
                                t(Msg::SyncDataStatsUpdate)
                            } else {
                                t(Msg::SyncDataStatsDiffKeep)
                            },
                            total_update.to_string(),
                            if total_update > 0 && mode == Mode::Merge {
                                p.warning
                            } else {
                                p.text_muted
                            },
                            p,
                        ))
                    })
                    .child(stat_card(
                        t(Msg::SyncConfirmSkipped),
                        skipped_tables.to_string(),
                        if skipped_tables > 0 {
                            p.danger
                        } else {
                            p.text_muted
                        },
                        p,
                    )),
            );

        // Per-table clickable rows
        let mut table_cards = v_flex().w_full().gap(px(8.));
        for (idx, tp) in plan.tables().iter().enumerate() {
            let name = tp.name.clone();
            let click_name = name.clone();
            let detail_text = if let Some(reason) = &tp.blocked {
                format!("{} · {}", t_str(Msg::SyncSkipped), sync_note(reason))
            } else if let Some(c) = &tp.counts {
                format!(
                    "{} {}  ·  {} {}  ·  {} {}  ·  {} {}",
                    t_str(Msg::SyncDataStatsInsert),
                    c.insert,
                    if mode == Mode::Merge {
                        t_str(Msg::SyncDataStatsUpdate)
                    } else {
                        t_str(Msg::SyncDataStatsDiffKeep)
                    },
                    c.update,
                    t_str(Msg::SyncDataStatsTargetOnly),
                    c.keep,
                    t_str(Msg::SyncDataStatsEqual),
                    c.equal
                )
            } else if !tp.ddl.is_empty() {
                let sel = tp.selected_count();
                format!(
                    "{} ({sel}/{})",
                    t_str(Msg::SyncDdlSectionTitle),
                    tp.ddl.len()
                )
            } else if !tp.notes.is_empty() {
                sync_note(&tp.notes[0])
            } else {
                t_str(Msg::SyncNoDifferences).to_string()
            };

            table_cards = table_cards.child(
                h_flex()
                    .id(SharedString::from(format!("sync-ov-card-{idx}")))
                    .w_full()
                    .px(px(14.))
                    .py(px(10.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(if tp.blocked.is_some() {
                        p.danger
                    } else {
                        p.border
                    })
                    .cursor_pointer()
                    .hover(|h| h.bg(p.hover_bg))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                            sync.active_table = Some(click_name.clone());
                            cx.notify();
                        }
                    }))
                    .child(Icon::new(Lucide::Table2).size(px(14.)).text_color(
                        if tp.blocked.is_some() {
                            p.danger
                        } else if tp.pending(mode) {
                            p.accent
                        } else {
                            p.text_muted
                        },
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if tp.blocked.is_some() {
                                        p.danger
                                    } else {
                                        p.text_muted
                                    })
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(detail_text),
                            ),
                    )
                    .child(table_status_badge(tp, mode, p))
                    .child(
                        Icon::new(Lucide::ChevronRight)
                            .size(px(13.))
                            .text_color(p.text_disabled),
                    ),
            );
        }

        cards = cards.child(table_cards);

        div()
            .size_full()
            .overflow_y_scrollbar()
            .child(cards)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sync_table_detail(
        &self,
        tab_id: Uuid,
        s: &SyncState,
        mode: Mode,
        table_idx: usize,
        tp: &TablePlan,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = s.running.is_some();
        let has_selected_ddl = tp.selected_count() > 0;
        let copy_table_name = tp.name.clone();

        let mut content = v_flex().w_full().p(px(20.)).gap(px(16.));

        // Detail Header
        content = content.child(
            h_flex()
                .w_full()
                .gap(px(10.))
                .items_center()
                .child(
                    Button::new("sync-back-overview")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(Lucide::ChevronLeft).size(px(13.)))
                        .label(t(Msg::SyncBackToOverview))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                sync.active_table = None;
                                cx.notify();
                            }
                        })),
                )
                .child(div().w(px(1.)).h(px(16.)).bg(p.hairline))
                .child(Icon::new(Lucide::Table2).size(px(15.)).text_color(p.accent))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(tp.name.clone()),
                )
                .child(table_status_badge(tp, mode, p))
                .child(div().flex_1())
                .when(has_selected_ddl, |el| {
                    el.child(
                        Button::new("sync-copy-table-sql")
                            .outline()
                            .xsmall()
                            .icon(Icon::new(Lucide::Copy).size(px(12.)))
                            .label(t(Msg::SyncCopySql))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.copy_table_sync_sql(tab_id, &copy_table_name, cx);
                            })),
                    )
                }),
        );

        // Blocked banner
        if let Some(reason) = &tp.blocked {
            content = content.child(
                h_flex()
                    .w_full()
                    .p(px(12.))
                    .gap(px(10.))
                    .items_start()
                    .rounded(px(8.))
                    .bg(p.danger_subtle)
                    .border_1()
                    .border_color(p.danger)
                    .child(
                        Icon::new(Lucide::TriangleAlert)
                            .size(px(15.))
                            .text_color(p.danger),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.danger)
                                    .child(t(Msg::SyncSkipped)),
                            )
                            .child(div().text_xs().text_color(p.text).child(sync_note(reason))),
                    ),
            );
        }

        // Data comparison counts & samples
        if let Some(c) = &tp.counts {
            content = content.child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .child(stat_card(
                        t(Msg::SyncDataStatsInsert),
                        c.insert.to_string(),
                        if c.insert > 0 { p.accent } else { p.text_muted },
                        p,
                    ))
                    .child(stat_card(
                        if mode == Mode::Merge {
                            t(Msg::SyncDataStatsUpdate)
                        } else {
                            t(Msg::SyncDataStatsDiffKeep)
                        },
                        c.update.to_string(),
                        if c.update > 0 && mode == Mode::Merge {
                            p.warning
                        } else {
                            p.text_muted
                        },
                        p,
                    ))
                    .child(stat_card(
                        t(Msg::SyncDataStatsTargetOnly),
                        c.keep.to_string(),
                        p.text_secondary,
                        p,
                    ))
                    .child(stat_card(
                        t(Msg::SyncDataStatsEqual),
                        c.equal.to_string(),
                        p.success,
                        p,
                    )),
            );

            if !c.examples.is_empty() {
                content = content.child(
                    v_flex()
                        .w_full()
                        .p(px(12.))
                        .gap(px(8.))
                        .rounded(px(8.))
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_secondary)
                                .child(t(Msg::SyncDataSamplesTitle)),
                        )
                        .child(v_flex().gap(px(4.)).children(c.examples.iter().map(|ex| {
                            div()
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(4.))
                                .bg(p.surface_subtle)
                                .font_family("Menlo")
                                .text_xs()
                                .text_color(p.text)
                                .child(ex.clone())
                        }))),
                );
            }

            let sql_templates: Vec<&String> = c
                .insert_sql
                .iter()
                .chain(c.update_sql.iter().filter(|_| mode == Mode::Merge))
                .collect();
            if !sql_templates.is_empty() {
                content = content.child(
                    v_flex()
                        .w_full()
                        .p(px(12.))
                        .gap(px(8.))
                        .rounded(px(8.))
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .items_center()
                                .child(
                                    Icon::new(Lucide::FileCode)
                                        .size(px(13.))
                                        .text_color(p.accent),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_secondary)
                                        .child(t(Msg::SyncSqlTemplatesTitle)),
                                ),
                        )
                        .children(sql_templates.into_iter().map(|sql| {
                            div()
                                .w_full()
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(p.code_bg)
                                .border_1()
                                .border_color(p.hairline)
                                .font_family("Menlo")
                                .text_xs()
                                .text_color(p.text)
                                .child(sql.clone())
                        })),
                );
            }
        }

        // DDL statements section
        if !tp.ddl.is_empty() {
            let mut ddl_box = v_flex().w_full().gap(px(8.)).child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(
                        Icon::new(Lucide::FileCode)
                            .size(px(13.))
                            .text_color(p.accent),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_secondary)
                            .child(t(Msg::SyncDdlSectionTitle)),
                    ),
            );

            for (stmt_idx, line) in tp.ddl.iter().enumerate() {
                let selected = tp.selected(stmt_idx);
                ddl_box =
                    ddl_box.child(
                        h_flex()
                            .id(SharedString::from(format!(
                                "sync-ddl-card-{table_idx}-{stmt_idx}"
                            )))
                            .w_full()
                            .p(px(10.))
                            .gap(px(10.))
                            .items_start()
                            .rounded(px(7.))
                            .bg(if selected {
                                p.code_bg
                            } else {
                                p.surface_subtle
                            })
                            .border_1()
                            .border_color(if selected { p.border } else { p.hairline })
                            .child(
                                div().pt(px(1.)).child(
                                    Checkbox::new(SharedString::from(format!(
                                        "sync-ddl-chk-{table_idx}-{stmt_idx}"
                                    )))
                                    .with_size(CONTROL_SIZE)
                                    .checked(selected)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        if let Some(sync) = app.sync_by_tab_mut(tab_id) {
                                            if let Some(plan) = &mut sync.plan {
                                                plan.toggle(table_idx, stmt_idx);
                                                cx.notify();
                                            }
                                        }
                                    })),
                                ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family("Menlo")
                                    .text_xs()
                                    .text_color(if selected { p.text } else { p.text_muted })
                                    .child(format!("{line};")),
                            ),
                    );
            }
            content = content.child(ddl_box);
        }

        // Notes / warnings
        if !tp.notes.is_empty() {
            content = content.child(
                v_flex()
                    .w_full()
                    .p(px(12.))
                    .gap(px(6.))
                    .rounded(px(8.))
                    .bg(p.surface_subtle)
                    .border_1()
                    .border_color(p.border)
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(Icon::new(Lucide::Info).size(px(13.)).text_color(p.warning))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.warning)
                                    .child(t(Msg::SyncNotesTitle)),
                            ),
                    )
                    .children(tp.notes.iter().map(|note| {
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(format!("• {}", sync_note(note)))
                    })),
            );
        }

        // Clean state when no differences
        if tp.blocked.is_none() && tp.counts.is_none() && tp.ddl.is_empty() && tp.notes.is_empty() {
            content = content.child(
                h_flex()
                    .w_full()
                    .p(px(16.))
                    .gap(px(10.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .child(
                        Icon::new(Lucide::CircleCheck)
                            .size(px(16.))
                            .text_color(p.success),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(t(Msg::SyncNoDifferences)),
                    ),
            );
        }

        div()
            .size_full()
            .overflow_y_scrollbar()
            .child(content)
            .into_any_element()
    }

    fn render_sync_footer(
        &self,
        tab_id: Uuid,
        s: &SyncState,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = s.running.is_some();
        let selected_count = s.tables.iter().filter(|(_, v)| *v).count();
        let mode = s.current_display_mode();
        let pending_tables = s
            .plan
            .as_ref()
            .map(|plan| plan.tables().iter().filter(|t| t.pending(mode)).count())
            .unwrap_or(0);
        let can_export = s.plan.as_ref().is_some_and(Plan::has_sql);
        let can_apply = s.plan.as_ref().is_some_and(Plan::pending);

        let safety_hint = if mode == Mode::Structure {
            t(Msg::SyncSafetyHintDdl)
        } else {
            t(Msg::SyncSafetyHintData)
        };

        let status_text = if !s.status.is_empty() {
            s.status.clone()
        } else {
            safety_hint.to_string()
        };

        h_flex()
            .h(px(46.))
            .w_full()
            .px(px(16.))
            .gap(px(12.))
            .items_center()
            .bg(p.toolbar_bg)
            .border_t_1()
            .border_color(p.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(8.))
                    .items_center()
                    .when(busy, |el| {
                        el.child(
                            Icon::new(Lucide::LoaderCircle)
                                .size(px(13.))
                                .text_color(p.accent),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(if s.status_is_error {
                                p.danger
                            } else if !s.status.is_empty() {
                                p.accent
                            } else {
                                p.text_muted
                            })
                            .child(status_text),
                    ),
            )
            .when(busy, |el| {
                let stopping = s.running.as_ref().is_some_and(CancelToken::is_cancelled);
                el.child(
                    Button::new("sync-stop")
                        .danger()
                        .small()
                        .disabled(stopping)
                        .icon(Icon::new(Lucide::CircleStop).size(px(13.)))
                        .label(if stopping {
                            t(Msg::SyncStopping)
                        } else {
                            t(Msg::StopQuery)
                        })
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.stop_sync(tab_id, cx);
                        })),
                )
            })
            .when(!busy, |el| {
                el.when(can_export, |el| {
                    el.child(
                        Button::new("sync-export-sql")
                            .outline()
                            .small()
                            .icon(Icon::new(Lucide::Download).size(px(13.)))
                            .label(t(Msg::SyncExportSql))
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.save_sync_ddl(tab_id, window, cx);
                            })),
                    )
                })
                .child(
                    Button::new("sync-compare-btn")
                        .outline()
                        .small()
                        .disabled(s.target.is_none() || selected_count == 0)
                        .label(if s.plan.is_some() {
                            t(Msg::SyncRecompare)
                        } else {
                            t(Msg::SyncCompare)
                        })
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.start_sync(tab_id, false, window, cx);
                        })),
                )
                .child(
                    Button::new("sync-apply-btn")
                        .primary()
                        .small()
                        .disabled(!can_apply)
                        .label(if pending_tables > 0 {
                            SharedString::from(tf(
                                Msg::SyncApplyCount,
                                &[("count", &pending_tables.to_string())],
                            ))
                        } else {
                            t(Msg::SyncApply)
                        })
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.request_sync_apply_confirm(tab_id, cx);
                        })),
                )
            })
            .into_any_element()
    }
}

fn stat_card(
    label: impl Into<SharedString>,
    value: String,
    value_color: Rgba,
    p: Palette,
) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w(px(110.))
        .px(px(12.))
        .py(px(10.))
        .gap(px(4.))
        .rounded(px(8.))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .text_size(px(11.))
                .text_color(p.text_muted)
                .child(label.into()),
        )
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(value_color)
                .child(value),
        )
        .into_any_element()
}

fn table_status_badge(tp: &TablePlan, mode: Mode, p: Palette) -> AnyElement {
    if tp.blocked.is_some() {
        return div()
            .px(px(6.))
            .py(px(1.))
            .rounded(px(4.))
            .bg(p.danger_subtle)
            .text_size(px(10.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.danger)
            .flex_shrink_0()
            .child(t(Msg::SyncSkipped))
            .into_any_element();
    }
    if let Some(c) = &tp.counts {
        if c.insert > 0 || (mode == Mode::Merge && c.update > 0) {
            let text = if mode == Mode::Merge && c.update > 0 {
                format!("+{} ~{}", c.insert, c.update)
            } else {
                format!("+{}", c.insert)
            };
            return div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(p.accent_subtle)
                .text_size(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.accent)
                .flex_shrink_0()
                .child(text)
                .into_any_element();
        }
        return Icon::new(Lucide::Check)
            .size(px(12.))
            .text_color(p.success)
            .into_any_element();
    }
    let selected_ddl = tp.selected_count();
    if selected_ddl > 0 {
        return div()
            .px(px(6.))
            .py(px(1.))
            .rounded(px(4.))
            .bg(p.accent_subtle)
            .text_size(px(10.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.accent)
            .flex_shrink_0()
            .child(tf(
                Msg::SyncDdlCountBadge,
                &[("count", &selected_ddl.to_string())],
            ))
            .into_any_element();
    }
    if !tp.notes.is_empty() {
        return Icon::new(Lucide::Info)
            .size(px(12.))
            .text_color(p.warning)
            .into_any_element();
    }
    Icon::new(Lucide::Check)
        .size(px(12.))
        .text_color(p.success)
        .into_any_element()
}

fn sync_note(note: &Note) -> String {
    let message = match note {
        Note::ColumnMissing(column) => {
            return tf(Msg::SyncNoteColumnMissing, &[("column", column)])
        }
        Note::ColumnDefinition(column) => {
            return tf(Msg::SyncNoteColumnDefinition, &[("column", column)])
        }
        Note::ColumnType { column, definition } => {
            return tf(
                Msg::SyncNoteColumnType,
                &[("column", column), ("definition", definition)],
            )
        }
        Note::ColumnValue(column) => return tf(Msg::SyncNoteColumnValue, &[("column", column)]),
        Note::TargetTableChanged(table) => {
            return tf(Msg::SyncNoteTargetTableChanged, &[("table", table)])
        }
        Note::SelectRequiredChanges(object) => {
            return tf(Msg::SyncNoteSelectRequired, &[("object", object)])
        }
        Note::Other(text) => return text.clone(),
        Note::TableMissing => Msg::SyncNoteTableMissing,
        Note::InnoDbRequired => Msg::SyncNoteInnoDb,
        Note::SqliteOnConflict => Msg::SyncNoteSqliteOnConflict,
        Note::ColumnsDiffer => Msg::SyncNoteColumnsDiffer,
        Note::OracleColumnOptions => Msg::SyncNoteOracleColumnOptions,
        Note::NoUniqueKey => Msg::SyncNoteUniqueKey,
        Note::MysqlCharacterKeys => Msg::SyncNoteMySqlCharacterKeys,
        Note::OracleCharacterKeys => Msg::SyncNoteOracleCharacterKeys,
        Note::OracleCollation => Msg::SyncNoteOracleCollation,
        Note::PostgresCollation => Msg::SyncNotePostgresCollation,
        Note::KeyMissingRows => Msg::SyncNoteKeyMissingRows,
        Note::KeyOrder => Msg::SyncNoteKeyOrder,
        Note::KeyNull => Msg::SyncNoteKeyNull,
        Note::KeyValue => Msg::SyncNoteKeyValue,
        Note::CircularForeignKeys => Msg::SyncNoteCircularForeignKeys,
        Note::InsertTrigger => Msg::SyncNoteInsertTrigger,
        Note::UpdateTrigger => Msg::SyncNoteUpdateTrigger,
        Note::IdentityInsert => Msg::SyncNoteIdentityInsert,
        Note::IdentityUpdate => Msg::SyncNoteIdentityUpdate,
        Note::NoWritableColumns => Msg::SyncNoteNoWritableColumns,
        Note::CascadingUpdate => Msg::SyncNoteCascadingUpdate,
        Note::GeneratedOnly => Msg::SyncNoteGeneratedOnly,
        Note::BaseTable => Msg::SyncNoteBaseTable,
        Note::TableFeatures => Msg::SyncNoteTableFeatures,
        Note::TableOrQuoting => Msg::SyncNoteTableOrQuoting,
        Note::TableOptions => Msg::SyncNoteTableOptions,
        Note::SourceDefinition => Msg::SyncNoteSourceDefinition,
        Note::SourceIndex => Msg::SyncNoteSourceIndex,
        Note::TableDefaults => Msg::SyncNoteTableDefaults,
        Note::IncompleteColumn => Msg::SyncNoteIncompleteColumn,
        Note::ColumnChange => Msg::SyncNoteColumnChange,
        Note::SqliteNotNullColumn => Msg::SyncNoteSqliteNotNullColumn,
        Note::SpecialColumn => Msg::SyncNoteSpecialColumn,
        Note::IndexDefinition => Msg::SyncNoteIndexDefinition,
        Note::SqliteConstraints => Msg::SyncNoteSqliteConstraints,
        Note::ForeignKey => Msg::SyncNoteForeignKey,
        Note::TargetForeignKey => Msg::SyncNoteTargetForeignKey,
        Note::SameEngineRequired => Msg::SyncNoteSameEngine,
        Note::SameEndpoint => Msg::SyncNoteSameEndpoint,
        Note::TargetChanged => Msg::SyncNoteTargetChanged,
        Note::TargetSqlModeChanged => Msg::SyncNoteTargetSqlModeChanged,
        Note::TableJustChanged => Msg::SyncNoteTableJustChanged,
    };
    t_str(message).to_string()
}

fn sync_error(error: &SyncError) -> String {
    let failure = match error {
        SyncError::Note(note) => return sync_note(note),
        SyncError::Database(AceError::Cancelled) => return t_str(Msg::SyncCancelled).to_string(),
        SyncError::Database(error) => return error.to_string(),
        SyncError::Apply(failure) => failure,
    };
    let outcome = match &failure.outcome {
        Outcome::Stopped => None,
        Outcome::RolledBack(Commit::Batch) => {
            Some(t_str(Msg::SyncOutcomeBatchRolledBack).to_string())
        }
        Outcome::RolledBack(Commit::Table) => {
            Some(t_str(Msg::SyncOutcomeTableRolledBack).to_string())
        }
        Outcome::NotApplied(Commit::Batch) => {
            Some(t_str(Msg::SyncOutcomeBatchNotApplied).to_string())
        }
        Outcome::NotApplied(Commit::Table) => {
            Some(t_str(Msg::SyncOutcomeTableNotApplied).to_string())
        }
        Outcome::Unknown => Some(t_str(Msg::SyncOutcomeUnknown).to_string()),
        Outcome::RollbackFailed(error) => Some(tf(
            Msg::SyncOutcomeRollbackFailed,
            &[("error", &error.to_string())],
        )),
    };
    let outcome = match (&failure.key, outcome) {
        (Some(key), Some(outcome)) => format!(" ({key}; {outcome})"),
        (None, Some(outcome)) => format!(" ({outcome})"),
        _ => String::new(),
    };
    tf(
        Msg::SyncApplyFailure,
        &[
            ("applied", &failure.applied.to_string()),
            ("outcome", &outcome),
            ("table", &failure.table),
            ("cause", &sync_error(&failure.cause)),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::Site;
    use ace_core::{ConnectionInfo, EngineKind};

    #[test]
    fn retargeting_sync_schema_keeps_oracle_service() {
        let info = ConnectionInfo {
            engine: EngineKind::Oracle,
            database: Some("FREEPDB1".into()),
            ..ConnectionInfo::default()
        };
        let connection = Site::connection_for_database(info, "REPORTING");
        assert_eq!(connection.database.as_deref(), Some("FREEPDB1"));
    }
}
