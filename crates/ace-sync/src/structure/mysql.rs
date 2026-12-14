// Created by worker on 2026-12-05

use ace_driver::ColumnMeta;
use std::collections::BTreeMap;

pub(super) fn special_column(column: &ColumnMeta) -> bool {
    column.auto_increment
        || column.extra.as_deref().is_some_and(|extra| {
            let extra = extra.to_ascii_uppercase();
            extra.contains("VIRTUAL GENERATED")
                || extra.contains("STORED GENERATED")
                || extra.split_whitespace().any(|flag| flag == "INVISIBLE")
        })
}

pub(super) fn column_change_may_convert_rows(new: &ColumnMeta, old: &ColumnMeta) -> bool {
    !new.full_type.eq_ignore_ascii_case(&old.full_type)
        || old.nullable && !new.nullable
        || new.charset != old.charset
        || new.collation != old.collation
        || new.extra != old.extra
        || (new.nullable == old.nullable
            && new.default == old.default
            && new.comment == old.comment)
}

pub(super) struct CreateTable<'a> {
    pub columns: BTreeMap<String, &'a str>,
    pub indexes: BTreeMap<String, &'a str>,
    pub options: &'a str,
    pub has_other_constraints: bool,
    pub foreign_keys: usize,
}

pub(super) fn parse(sql: &str, escape_backslash: bool) -> Option<CreateTable<'_>> {
    let (clauses, options) = split_body(sql, escape_backslash)?;
    let mut parsed = CreateTable {
        columns: BTreeMap::new(),
        indexes: BTreeMap::new(),
        options,
        has_other_constraints: false,
        foreign_keys: 0,
    };

    for clause in clauses {
        if let Some((column, _)) = quoted_ident(clause) {
            parsed.columns.insert(column, clause);
        } else if clause.starts_with("PRIMARY KEY ") {
            parsed.indexes.insert("PRIMARY".into(), clause);
        } else if let Some((name, _)) = ["KEY ", "UNIQUE KEY ", "FULLTEXT KEY ", "SPATIAL KEY "]
            .iter()
            .find_map(|prefix| clause.strip_prefix(prefix).and_then(quoted_ident))
        {
            parsed.indexes.insert(name, clause);
        } else if clause.starts_with("CONSTRAINT ") && clause.contains(" FOREIGN KEY ") {
            parsed.foreign_keys += 1;
        } else {
            parsed.has_other_constraints = true;
        }
    }
    Some(parsed)
}

fn quoted_ident(input: &str) -> Option<(String, &str)> {
    let mut remaining = input.strip_prefix('\x60')?;
    let mut name = String::new();
    loop {
        let (part, rest) = remaining.split_once('\x60')?;
        name.push_str(part);
        let Some(next) = rest.strip_prefix('\x60') else {
            return Some((name, rest));
        };
        name.push('\x60');
        remaining = next;
    }
}

fn split_body(sql: &str, escape_backslash: bool) -> Option<(Vec<&str>, &str)> {
    let mut chars = sql.char_indices().peekable();
    let mut clauses = Vec::new();
    let mut quote = None;
    let mut start = None;
    let mut depth = 0;
    while let Some((position, ch)) = chars.next() {
        if let Some(previous) = quote {
            if ch == '\\' && previous != '\x60' && escape_backslash {
                chars.next();
            } else if ch == previous {
                if chars.peek().is_some_and(|(_, next)| *next == previous) {
                    chars.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match ch {
            '\'' | '"' | '\x60' => quote = Some(ch),
            '(' => {
                depth += 1;
                if depth == 1 {
                    start = Some(position + 1);
                }
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    clauses.push(sql.get(start?..position)?.trim());
                    return Some((clauses, sql.get(position + 1..)?.trim()));
                }
            }
            ',' if depth == 1 => {
                clauses.push(sql.get(start?..position)?.trim());
                start = Some(position + 1);
            }
            ';' => return None,
            _ => {}
        }
    }
    None
}

pub(super) fn ordinary_options(options: &str, escape_backslash: bool) -> Option<String> {
    let mut remaining = options;
    let mut parts = Vec::new();
    while !remaining.is_empty() {
        let (name, value) = remaining.split_once('=')?;
        let name = name.trim();
        let value = value.trim_start();
        let (value, rest) = if name == "COMMENT" {
            string_literal(value, escape_backslash)?
        } else {
            let end = value.find(char::is_whitespace).unwrap_or(value.len());
            value.split_at(end)
        };
        match name {
            "ENGINE" | "DEFAULT CHARSET" | "COLLATE" | "ROW_FORMAT"
                if !value.is_empty()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
            {
                parts.push(format!("{name}={value}"));
            }
            "COMMENT" => parts.push(format!("{name}={value}")),
            "AUTO_INCREMENT" if value.parse::<u64>().is_ok() => {}
            _ => return None,
        }
        remaining = rest.trim_start();
    }
    Some(parts.join(" "))
}

fn string_literal(value: &str, escape_backslash: bool) -> Option<(&str, &str)> {
    let mut chars = value.char_indices().peekable();
    if chars.next()?.1 != '\'' {
        return None;
    }
    while let Some((position, ch)) = chars.next() {
        if ch == '\\' && escape_backslash {
            chars.next()?;
        } else if ch == '\'' {
            if chars.peek().is_some_and(|(_, next)| *next == '\'') {
                chars.next();
            } else {
                return Some(value.split_at(position + 1));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_effective_column_and_index_definitions() {
        let sql = "CREATE TABLE \x60items (old)\x60 (\n  \x60na\x60\x60me\x60 varchar(30) DEFAULT 'a, )',\n  \x60price\x60 decimal(5,2) DEFAULT '1.00',\n  KEY \x60idx\x60 (\x60price\x60 DESC)\n) ENGINE=InnoDB AUTO_INCREMENT=9 DEFAULT CHARSET=utf8mb4 COMMENT='when x = 1'";
        let table = parse(sql, true).unwrap();
        assert_eq!(
            table.columns["na\x60me"],
            "\x60na\x60\x60me\x60 varchar(30) DEFAULT 'a, )'"
        );
        assert_eq!(table.indexes["idx"], "KEY \x60idx\x60 (\x60price\x60 DESC)");
        assert_eq!(
            ordinary_options(table.options, true).as_deref(),
            Some("ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='when x = 1'")
        );
    }
}
