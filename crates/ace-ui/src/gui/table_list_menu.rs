//! Pure helpers for the tables-sidebar context menu and pinned grouping.

use ace_driver::meta::{DatabaseObject, ObjectKind};

/// Sidebar sections after applying the name filter and pin grouping.
#[derive(Debug, Default)]
pub struct SidebarSections<'a> {
    pub pinned: Vec<&'a DatabaseObject>,
    pub tables: Vec<&'a DatabaseObject>,
    pub views: Vec<&'a DatabaseObject>,
    pub materialized_views: Vec<&'a DatabaseObject>,
    pub routines: Vec<&'a DatabaseObject>,
}

pub fn is_table_pinned(pinned: &[(String, String)], database: &str, table: &str) -> bool {
    pinned
        .iter()
        .any(|(db, name)| db == database && name == table)
}

/// Filter objects by name, keep pinned items at the top, and group the rest
/// into tables / views / routines (same order as the sidebar).
pub fn partition_sidebar_objects<'a>(
    objects: impl IntoIterator<Item = &'a DatabaseObject>,
    pinned: &[(String, String)],
    database: &str,
    filter: &str,
) -> SidebarSections<'a> {
    let filter = filter.trim().to_lowercase();
    let mut sections = SidebarSections::default();
    for obj in objects {
        if !filter.is_empty() && !obj.name.to_lowercase().contains(&filter) {
            continue;
        }
        if is_table_pinned(pinned, database, &obj.name) {
            sections.pinned.push(obj);
        }
        match obj.kind {
            ObjectKind::View => sections.views.push(obj),
            ObjectKind::MaterializedView => sections.materialized_views.push(obj),
            ObjectKind::Procedure | ObjectKind::Function => sections.routines.push(obj),
            _ => sections.tables.push(obj),
        }
    }
    sections
}

/// Sequel Ace copies `database.table` (unquoted) when a database is selected.
pub fn copy_table_name_text(database: &str, table: &str) -> String {
    if database.trim().is_empty() {
        table.to_string()
    } else {
        format!("{database}.{table}")
    }
}

pub fn default_duplicate_table_name(table: &str) -> String {
    format!("{table}_copy")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(name: &str, kind: ObjectKind) -> DatabaseObject {
        DatabaseObject {
            name: name.into(),
            kind,
            engine: None,
            rows_estimate: None,
            data_length: None,
            comment: None,
            pinned: false,
        }
    }

    #[test]
    fn pinned_tables_are_listed_first_and_remain_in_their_kind_group() {
        let objects = vec![
            obj("zeta", ObjectKind::Table),
            obj("alpha", ObjectKind::Table),
            obj("v_users", ObjectKind::View),
            obj("do_work", ObjectKind::Procedure),
        ];
        let pinned = vec![
            ("shop".into(), "zeta".into()),
            ("other".into(), "alpha".into()),
        ];
        let sections = partition_sidebar_objects(&objects, &pinned, "shop", "");
        assert_eq!(
            sections
                .pinned
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>(),
            ["zeta"]
        );
        assert_eq!(
            sections
                .tables
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>(),
            ["zeta", "alpha"]
        );
        assert_eq!(sections.views.len(), 1);
        assert_eq!(sections.routines.len(), 1);
    }

    #[test]
    fn filter_applies_to_pinned_and_unpinned_alike() {
        let objects = vec![
            obj("users", ObjectKind::Table),
            obj("user_logs", ObjectKind::Table),
            obj("orders", ObjectKind::Table),
        ];
        let pinned = vec![("shop".into(), "users".into())];
        let sections = partition_sidebar_objects(&objects, &pinned, "shop", "user");
        assert_eq!(
            sections
                .pinned
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>(),
            ["users"]
        );
        assert_eq!(
            sections
                .tables
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>(),
            ["users", "user_logs"]
        );
    }

    #[test]
    fn copy_table_name_uses_database_when_present() {
        assert_eq!(copy_table_name_text("shop", "items"), "shop.items");
        assert_eq!(copy_table_name_text("", "items"), "items");
        assert_eq!(copy_table_name_text("  ", "items"), "items");
    }

    #[test]
    fn default_duplicate_name_appends_copy() {
        assert_eq!(default_duplicate_table_name("items"), "items_copy");
    }
}
