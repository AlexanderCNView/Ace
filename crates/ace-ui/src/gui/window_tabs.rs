//! Pure helpers for main-window connection tabs and window cascading.
//! Kept UI-free so tab-index and duplicate-snapshot rules can be unit-tested.

use crate::views::MainViewTab;
use ace_core::{ConnectionInfo, EngineKind};
use ace_driver::meta::ObjectKind;

/// Session bits copied when duplicating a connected connection tab.
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicateTabSnapshot {
    pub info: ConnectionInfo,
    pub oracle_schema: Option<String>,
    pub selected_schema: Option<String>,
    pub selected_table: Option<String>,
    pub selected_kind: Option<ObjectKind>,
    pub main_tab: MainViewTab,
    pub query_sql: String,
}

/// Build a duplicate snapshot for a connected session.
///
/// Pass Oracle service name and current schema separately so a new connection can restore the schema.
pub fn snapshot_for_duplicate(
    info: &ConnectionInfo,
    current_db: &str,
    selected_schema: Option<String>,
    selected_table: Option<String>,
    selected_kind: Option<ObjectKind>,
    main_tab: MainViewTab,
    query_sql: String,
) -> DuplicateTabSnapshot {
    let mut info = info.clone();
    let mut oracle_schema = None;
    if !current_db.is_empty() {
        if info.engine == EngineKind::Oracle {
            oracle_schema = Some(current_db.to_string());
        } else {
            info.database = Some(current_db.to_string());
        }
    }
    DuplicateTabSnapshot {
        info,
        oracle_schema,
        selected_schema,
        selected_table,
        selected_kind,
        main_tab,
        query_sql,
    }
}

/// Returns the new active index after closing `closed` in a list of `len` tabs,
/// or `None` if the last tab cannot be closed in-place (the window should close)
/// or the index is invalid.
pub fn active_index_after_close(len: usize, active: usize, closed: usize) -> Option<usize> {
    if len <= 1 || closed >= len {
        return None;
    }
    let new_len = len - 1;
    if active == closed {
        Some(active.min(new_len - 1))
    } else if active > closed {
        Some(active - 1)
    } else {
        Some(active)
    }
}

/// Whether a tab close control should be shown. The last tab is closed by
/// closing the window instead.
pub fn can_close_tab(len: usize) -> bool {
    len > 1
}

pub fn next_tab_index(len: usize, active: usize) -> usize {
    if len == 0 {
        0
    } else {
        (active + 1) % len
    }
}

pub fn prev_tab_index(len: usize, active: usize) -> usize {
    if len == 0 {
        0
    } else {
        (active + len - 1) % len
    }
}

/// Pixel offset applied to a new window so it cascades over existing ones.
pub fn cascade_offset(existing_windows: usize, step: f32) -> (f32, f32) {
    let n = existing_windows as f32;
    (step * n, step * n)
}

#[cfg(test)]
mod tests {
    use super::{
        active_index_after_close, can_close_tab, cascade_offset, next_tab_index, prev_tab_index,
        snapshot_for_duplicate,
    };
    use crate::views::MainViewTab;
    use ace_core::{ConnectionInfo, EngineKind};
    use ace_driver::meta::ObjectKind;

    #[test]
    fn close_last_tab_is_rejected() {
        assert_eq!(active_index_after_close(1, 0, 0), None);
        assert!(!can_close_tab(1));
        assert!(can_close_tab(2));
    }

    #[test]
    fn close_invalid_index_is_rejected() {
        assert_eq!(active_index_after_close(2, 0, 2), None);
    }

    #[test]
    fn closing_an_earlier_tab_keeps_the_same_session_selected() {
        // Tabs [A, B, C], B is active (1). Closing A must leave B active at index 0.
        assert_eq!(active_index_after_close(3, 1, 0), Some(0));
        // Closing C (after B) must leave B at the same index.
        assert_eq!(active_index_after_close(3, 1, 2), Some(1));
    }

    #[test]
    fn closing_the_active_tab_selects_a_neighbor() {
        assert_eq!(active_index_after_close(3, 2, 2), Some(1));
        assert_eq!(active_index_after_close(3, 0, 0), Some(0));
        assert_eq!(active_index_after_close(2, 1, 1), Some(0));
    }

    #[test]
    fn tab_cycle_wraps_around() {
        assert_eq!(next_tab_index(3, 2), 0);
        assert_eq!(prev_tab_index(3, 0), 2);
        assert_eq!(next_tab_index(1, 0), 0);
        assert_eq!(prev_tab_index(1, 0), 0);
        assert_eq!(next_tab_index(0, 0), 0);
        assert_eq!(prev_tab_index(0, 0), 0);
    }

    #[test]
    fn duplicate_snapshot_targets_the_current_database() {
        let mut info = ConnectionInfo::default();
        info.name = "Local MySQL".into();
        info.host = "127.0.0.1".into();
        info.database = Some("mysql".into());
        info.password = Some("secret".into());

        let snap = snapshot_for_duplicate(
            &info,
            "school",
            Some("school".into()),
            Some("tbl_student".into()),
            Some(ObjectKind::Table),
            MainViewTab::CustomQuery,
            "SELECT 1".into(),
        );
        assert_eq!(snap.info.database.as_deref(), Some("school"));
        assert_eq!(snap.info.host, "127.0.0.1");
        assert_eq!(snap.info.password.as_deref(), Some("secret"));
        assert_eq!(snap.selected_schema.as_deref(), Some("school"));
        assert_eq!(snap.selected_table.as_deref(), Some("tbl_student"));
        assert_eq!(snap.selected_kind, Some(ObjectKind::Table));
        assert_eq!(snap.main_tab, MainViewTab::CustomQuery);
        assert_eq!(snap.query_sql, "SELECT 1");
        // Source connection details must not be mutated.
        assert_eq!(info.database.as_deref(), Some("mysql"));
    }

    #[test]
    fn duplicate_oracle_snapshot_keeps_service_name_and_schema_separate() {
        let info = ConnectionInfo {
            engine: EngineKind::Oracle,
            database: Some("APP_SERVICE".into()),
            ..Default::default()
        };

        let snapshot = snapshot_for_duplicate(
            &info,
            "REPORTING",
            Some("REPORTING".into()),
            Some("ORDERS".into()),
            Some(ObjectKind::Table),
            MainViewTab::Content,
            String::new(),
        );

        assert_eq!(snapshot.info.database.as_deref(), Some("APP_SERVICE"));
        assert_eq!(snapshot.oracle_schema.as_deref(), Some("REPORTING"));
        assert_eq!(snapshot.selected_schema.as_deref(), Some("REPORTING"));
        assert_eq!(snapshot.selected_table.as_deref(), Some("ORDERS"));
    }

    #[test]
    fn duplicate_snapshot_keeps_original_database_when_none_selected() {
        let mut info = ConnectionInfo::default();
        info.database = Some("app".into());
        let snap = snapshot_for_duplicate(
            &info,
            "",
            None,
            None,
            None,
            MainViewTab::Content,
            String::new(),
        );
        assert_eq!(snap.info.database.as_deref(), Some("app"));
    }

    #[test]
    fn duplicate_snapshot_preserves_schema_and_routine_kind() {
        let info = ConnectionInfo::default();
        let snap = snapshot_for_duplicate(
            &info,
            "appdb",
            Some("pg_catalog".into()),
            Some("sys_stat_statements".into()),
            Some(ObjectKind::Function),
            MainViewTab::Content,
            String::new(),
        );
        assert_eq!(snap.selected_schema.as_deref(), Some("pg_catalog"));
        assert_eq!(snap.selected_table.as_deref(), Some("sys_stat_statements"));
        assert_eq!(snap.selected_kind, Some(ObjectKind::Function));
    }

    #[test]
    fn new_windows_cascade_by_existing_count() {
        assert_eq!(cascade_offset(0, 28.0), (0.0, 0.0));
        assert_eq!(cascade_offset(1, 28.0), (28.0, 28.0));
        assert_eq!(cascade_offset(3, 28.0), (84.0, 84.0));
    }
}
