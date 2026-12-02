//! Schema introspection: per-dialect catalog queries with a fixed row layout, and a
//! builder that turns the rows into a [`SchemaInfo`]. Drivers run the queries over their
//! own connection, so no driver-specific code is needed beyond the SQL.
//!
//! Column rows: `schema, table, kind('table'|'view'), column, type, nullable, default, primary_key`.
//! Index rows: `schema, table, index, unique, primary, columns(comma separated)`.
//! Booleans are `true`/`false`/`YES`/`NO`/`1`/`0`.

use indexmap::IndexMap;

use crate::classify::Dialect;
use crate::core::{ColumnInfo, DbValue, IndexInfo, SchemaInfo, SchemaNode, TableInfo, TableKind};

/// The three catalog queries for a dialect.
pub struct SchemaQueries {
    /// One column: database names.
    pub databases: &'static str,
    /// Column rows.
    pub columns: &'static str,
    /// Index rows.
    pub indexes: &'static str,
}

/// Catalog queries for `dialect` (`Generic` has none).
pub fn queries(dialect: Dialect) -> Option<SchemaQueries> {
    Some(match dialect {
        Dialect::Postgres => SchemaQueries {
            databases: "SELECT datname::text FROM pg_database WHERE NOT datistemplate ORDER BY 1",
            columns: "SELECT n.nspname::text, c.relname::text, \
                CASE WHEN c.relkind IN ('v','m') THEN 'view' ELSE 'table' END, \
                a.attname::text, format_type(a.atttypid, a.atttypmod), \
                (NOT a.attnotnull)::text, pg_get_expr(d.adbin, d.adrelid), \
                COALESCE(bool_or(i.indisprimary), false)::text \
                FROM pg_attribute a \
                JOIN pg_class c ON c.oid = a.attrelid \
                JOIN pg_namespace n ON n.oid = c.relnamespace \
                LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary \
                  AND a.attnum = ANY(i.indkey::int2[]) \
                WHERE a.attnum > 0 AND NOT a.attisdropped \
                AND c.relkind IN ('r','p','v','m','f') \
                AND n.nspname NOT IN ('pg_catalog','information_schema') \
                AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%' \
                GROUP BY n.nspname, c.relname, c.relkind, a.attnum, a.attname, a.atttypid, \
                  a.atttypmod, a.attnotnull, d.adbin, d.adrelid \
                ORDER BY n.nspname, c.relname, a.attnum",
            indexes: "SELECT n.nspname::text, t.relname::text, i.relname::text, \
                ix.indisunique::text, ix.indisprimary::text, \
                array_to_string(ARRAY(SELECT a.attname::text \
                  FROM unnest(ix.indkey::int2[]) WITH ORDINALITY k(attnum, ord) \
                  JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum \
                  ORDER BY k.ord), ',') \
                FROM pg_index ix \
                JOIN pg_class t ON t.oid = ix.indrelid \
                JOIN pg_class i ON i.oid = ix.indexrelid \
                JOIN pg_namespace n ON n.oid = t.relnamespace \
                WHERE n.nspname NOT IN ('pg_catalog','information_schema') \
                AND n.nspname NOT LIKE 'pg_toast%' \
                ORDER BY 1, 2, 3",
        },
        Dialect::MySql => SchemaQueries {
            databases: "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY 1",
            columns: "SELECT c.TABLE_SCHEMA, c.TABLE_NAME, \
                CASE WHEN t.TABLE_TYPE = 'VIEW' THEN 'view' ELSE 'table' END, \
                c.COLUMN_NAME, c.COLUMN_TYPE, c.IS_NULLABLE, c.COLUMN_DEFAULT, \
                CASE WHEN c.COLUMN_KEY = 'PRI' THEN 'true' ELSE 'false' END \
                FROM information_schema.COLUMNS c \
                JOIN information_schema.TABLES t \
                  ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
                WHERE c.TABLE_SCHEMA = COALESCE(DATABASE(), c.TABLE_SCHEMA) \
                AND c.TABLE_SCHEMA NOT IN ('mysql','sys','information_schema','performance_schema') \
                ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION",
            indexes: "SELECT TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, \
                CASE WHEN NON_UNIQUE = 0 THEN 'true' ELSE 'false' END, \
                CASE WHEN INDEX_NAME = 'PRIMARY' THEN 'true' ELSE 'false' END, \
                GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX SEPARATOR ',') \
                FROM information_schema.STATISTICS \
                WHERE TABLE_SCHEMA = COALESCE(DATABASE(), TABLE_SCHEMA) \
                AND TABLE_SCHEMA NOT IN ('mysql','sys','information_schema','performance_schema') \
                GROUP BY TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, NON_UNIQUE \
                ORDER BY 1, 2, 3",
        },
        Dialect::Sqlite => SchemaQueries {
            databases: "SELECT name FROM pragma_database_list ORDER BY seq",
            columns: "SELECT 'main', m.name, CASE m.type WHEN 'view' THEN 'view' ELSE 'table' END, \
                p.name, p.type, CASE WHEN p.\"notnull\" = 0 THEN 'true' ELSE 'false' END, \
                p.dflt_value, CASE WHEN p.pk > 0 THEN 'true' ELSE 'false' END \
                FROM sqlite_master m JOIN pragma_table_info(m.name) p \
                WHERE m.type IN ('table','view') AND m.name NOT LIKE 'sqlite_%' \
                ORDER BY m.name, p.cid",
            indexes: "SELECT 'main', m.name, il.name, \
                CASE WHEN il.\"unique\" = 1 THEN 'true' ELSE 'false' END, \
                CASE WHEN il.origin = 'pk' THEN 'true' ELSE 'false' END, \
                (SELECT group_concat(name, ',') FROM \
                   (SELECT name FROM pragma_index_info(il.name) ORDER BY seqno)) \
                FROM sqlite_master m JOIN pragma_index_list(m.name) il \
                WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%' \
                ORDER BY m.name, il.seq",
        },
        Dialect::MsSql => SchemaQueries {
            databases: "SELECT name FROM sys.databases ORDER BY name",
            columns: "SELECT c.TABLE_SCHEMA, c.TABLE_NAME, \
                CASE WHEN t.TABLE_TYPE = 'VIEW' THEN 'view' ELSE 'table' END, c.COLUMN_NAME, \
                c.DATA_TYPE + CASE WHEN c.CHARACTER_MAXIMUM_LENGTH IS NOT NULL THEN '(' + \
                  CASE WHEN c.CHARACTER_MAXIMUM_LENGTH = -1 THEN 'max' \
                  ELSE CAST(c.CHARACTER_MAXIMUM_LENGTH AS varchar(10)) END + ')' ELSE '' END, \
                c.IS_NULLABLE, c.COLUMN_DEFAULT, \
                CASE WHEN EXISTS (SELECT 1 FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc \
                  JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE k \
                    ON k.CONSTRAINT_NAME = tc.CONSTRAINT_NAME AND k.TABLE_SCHEMA = tc.TABLE_SCHEMA \
                  WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY' AND k.TABLE_SCHEMA = c.TABLE_SCHEMA \
                  AND k.TABLE_NAME = c.TABLE_NAME AND k.COLUMN_NAME = c.COLUMN_NAME) \
                  THEN 'true' ELSE 'false' END \
                FROM INFORMATION_SCHEMA.COLUMNS c \
                JOIN INFORMATION_SCHEMA.TABLES t \
                  ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
                ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION",
            indexes: "SELECT s.name, t.name, i.name, \
                CASE WHEN i.is_unique = 1 THEN 'true' ELSE 'false' END, \
                CASE WHEN i.is_primary_key = 1 THEN 'true' ELSE 'false' END, \
                STUFF((SELECT ',' + c.name FROM sys.index_columns ic \
                  JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                  WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id \
                  AND ic.is_included_column = 0 ORDER BY ic.key_ordinal \
                  FOR XML PATH('')), 1, 1, '') \
                FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id \
                JOIN sys.schemas s ON s.schema_id = t.schema_id \
                WHERE i.name IS NOT NULL ORDER BY 1, 2, 3",
        },
        Dialect::Generic => return None,
    })
}

fn txt(v: Option<&DbValue>) -> String {
    v.and_then(DbValue::as_text).unwrap_or_default()
}

fn flag(v: Option<&DbValue>) -> bool {
    match v {
        Some(DbValue::Bool(b)) => *b,
        Some(DbValue::Int(i)) => *i != 0,
        Some(other) => other.as_text().is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "true" | "yes" | "1" | "t" | "y"
            )
        }),
        None => false,
    }
}

/// Assemble a [`SchemaInfo`] from the three query results.
pub fn build(
    databases: &[Vec<DbValue>],
    columns: &[Vec<DbValue>],
    indexes: &[Vec<DbValue>],
) -> SchemaInfo {
    let mut schemas: IndexMap<String, IndexMap<String, TableInfo>> = IndexMap::new();
    for r in columns {
        let schema = txt(r.first());
        let table = txt(r.get(1));
        let kind = if txt(r.get(2)) == "view" {
            TableKind::View
        } else {
            TableKind::Table
        };
        let t = schemas
            .entry(schema)
            .or_default()
            .entry(table.clone())
            .or_insert_with(|| TableInfo {
                name: table,
                kind,
                columns: Vec::new(),
                indexes: Vec::new(),
            });
        t.columns.push(ColumnInfo {
            name: txt(r.get(3)),
            data_type: txt(r.get(4)),
            nullable: flag(r.get(5)),
            default: r.get(6).and_then(DbValue::as_text),
            primary_key: flag(r.get(7)),
        });
    }
    for r in indexes {
        let schema = txt(r.first());
        let table = txt(r.get(1));
        if let Some(t) = schemas.get_mut(&schema).and_then(|s| s.get_mut(&table)) {
            t.indexes.push(IndexInfo {
                name: txt(r.get(2)),
                unique: flag(r.get(3)),
                primary: flag(r.get(4)),
                columns: txt(r.get(5))
                    .split(',')
                    .filter(|c| !c.is_empty())
                    .map(str::to_owned)
                    .collect(),
            });
        }
    }
    SchemaInfo {
        databases: databases.iter().map(|r| txt(r.first())).collect(),
        schemas: schemas
            .into_iter()
            .map(|(name, tables)| SchemaNode {
                name,
                tables: tables.into_values().collect(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> DbValue {
        DbValue::Text(s.into())
    }

    #[test]
    fn builds_tree_from_rows() {
        let cols = vec![
            vec![
                t("public"),
                t("users"),
                t("table"),
                t("id"),
                t("integer"),
                t("false"),
                DbValue::Null,
                t("true"),
            ],
            vec![
                t("public"),
                t("users"),
                t("table"),
                t("name"),
                t("text"),
                t("YES"),
                t("'x'"),
                t("false"),
            ],
            vec![
                t("public"),
                t("v"),
                t("view"),
                t("a"),
                t("int"),
                t("true"),
                DbValue::Null,
                t("false"),
            ],
        ];
        let idx = vec![vec![
            t("public"),
            t("users"),
            t("users_pkey"),
            t("true"),
            t("true"),
            t("id"),
        ]];
        let s = build(&[vec![t("app")]], &cols, &idx);
        assert_eq!(s.databases, ["app"]);
        let tables = &s.schemas[0].tables;
        assert_eq!(tables.len(), 2);
        assert_eq!(tables[0].columns.len(), 2);
        assert!(tables[0].columns[0].primary_key && !tables[0].columns[0].nullable);
        assert!(tables[0].columns[1].nullable);
        assert_eq!(tables[0].columns[1].default.as_deref(), Some("'x'"));
        assert_eq!(tables[0].indexes[0].columns, ["id"]);
        assert_eq!(tables[1].kind, TableKind::View);
    }

    #[test]
    fn every_dialect_has_queries_with_the_fixed_layout() {
        for d in [
            Dialect::Postgres,
            Dialect::MySql,
            Dialect::Sqlite,
            Dialect::MsSql,
        ] {
            let q = queries(d).unwrap();
            assert!(q.columns.starts_with("SELECT") && q.indexes.starts_with("SELECT"));
        }
        assert!(queries(Dialect::Generic).is_none());
    }
}
