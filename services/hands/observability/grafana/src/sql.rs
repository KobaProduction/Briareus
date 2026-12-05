//! SQL metadata and restricted SELECT adapters for Grafana's built-in SQL plugins.
//! This is deliberately not a generic raw SQL executor.
use crate::{
    cloud::{query, range},
    cloud_extra::rows,
    grafana::{GrafanaApi, invalid, uid},
};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SqlMetadata {
    #[serde(rename = "account_id")]
    pub account_id: String,
    datasource_uid: String,
    schema: Option<String>,
    database: Option<String>,
    table: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SqlQuery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    datasource_uid: String,
    query: String,
    limit: Option<u32>,
    start: Option<String>,
    end: Option<String>,
}
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
}
fn checked(s: &str) -> Result<&str, HandError> {
    if identifier(s) {
        Ok(s)
    } else {
        Err(invalid("expected simple SQL identifier"))
    }
}
fn quote(s: &str, kind: &str) -> Result<String, HandError> {
    checked(s)?;
    Ok(match kind {
        "mysql" => format!("`{s}`"),
        "mssql" => format!("[{s}]"),
        _ => format!("\"{s}\""),
    })
}
fn restricted(s: &str, kind: &str, limit: u32) -> Result<String, HandError> {
    if s.len() > 4096 {
        return Err(invalid("SQL query too long"));
    }
    let words = s.split_whitespace().collect::<Vec<_>>();
    if words.len() < 4 || !words[0].eq_ignore_ascii_case("select") {
        return Err(invalid(
            "supported grammar: SELECT columns FROM schema.table [LIMIT n]",
        ));
    }
    let from = words
        .iter()
        .position(|v| v.eq_ignore_ascii_case("from"))
        .ok_or_else(|| invalid("FROM required"))?;
    if from < 2 || from + 1 >= words.len() {
        return Err(invalid("invalid SELECT"));
    }
    let cols = words[1..from].join(" ");
    let selection = if cols == "*" {
        cols
    } else {
        cols.split(',')
            .map(|s| quote(s.trim(), kind))
            .collect::<Result<Vec<_>, _>>()?
            .join(", ")
    };
    let table = words[from + 1].split('.').collect::<Vec<_>>();
    if !(1..=2).contains(&table.len()) {
        return Err(invalid("table or schema.table required"));
    }
    let relation = table
        .iter()
        .map(|s| quote(s, kind))
        .collect::<Result<Vec<_>, _>>()?
        .join(".");
    let tail = &words[from + 2..];
    let limit = match tail {
        [] => limit,
        [k, n] if k.eq_ignore_ascii_case("limit") => n
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .map(|n| n.min(limit))
            .ok_or_else(|| invalid("invalid LIMIT"))?,
        _ => {
            return Err(invalid(
                "only projection, one table and optional LIMIT are supported",
            ));
        }
    };
    Ok(if kind == "mssql" {
        format!("SELECT TOP {limit} {selection} FROM {relation}")
    } else {
        format!("SELECT {selection} FROM {relation} LIMIT {limit}")
    })
}
fn metadata_sql(p: &SqlMetadata, kind: &str, op: &str) -> Result<String, HandError> {
    if p.schema.is_some() && kind == "mysql" {
        return Err(invalid("use database for MySQL"));
    }
    if p.database.is_some() && kind != "mysql" {
        return Err(invalid("cross-database overrides are not supported"));
    }
    let schema = p.schema.as_deref().or(p.database.as_deref());
    if let Some(s) = schema {
        checked(s)?;
    }
    let exclusions = match kind {
        "mysql" => "'information_schema','mysql','performance_schema','sys'",
        "mssql" => "'INFORMATION_SCHEMA','sys'",
        _ => "'information_schema','pg_catalog'",
    };
    let (select, from, filter, order) = match op {
        "databases" => (
            "schema_name AS schema_name",
            "information_schema.schemata",
            format!("schema_name NOT IN ({exclusions})"),
            "schema_name",
        ),
        "tables" => (
            "table_schema AS table_schema,table_name AS table_name,table_type AS table_type",
            "information_schema.tables",
            format!(
                "table_schema NOT IN ({exclusions}){}",
                schema
                    .map(|s| format!(" AND table_schema = '{s}'"))
                    .unwrap_or_default()
            ),
            "table_schema,table_name",
        ),
        "describe" => {
            let t = checked(
                p.table
                    .as_deref()
                    .ok_or_else(|| invalid("table required"))?,
            )?;
            let s = schema.or(match kind {
                "mssql" => Some("dbo"),
                "mysql" => None,
                _ => Some("public"),
            });
            let s = s.ok_or_else(|| invalid("database required for MySQL table description"))?;
            (
                "column_name AS column_name,data_type AS data_type,is_nullable AS is_nullable,column_default AS column_default",
                "information_schema.columns",
                format!("table_schema = '{s}' AND table_name = '{t}'"),
                "ordinal_position",
            )
        }
        _ => return Err(invalid("unknown metadata operation")),
    };
    Ok(if kind == "mssql" {
        format!("SELECT TOP 500 {select} FROM {from} WHERE {filter} ORDER BY {order}")
    } else {
        format!("SELECT {select} FROM {from} WHERE {filter} ORDER BY {order} LIMIT 500")
    })
}
async fn connection<D: AccountDirectory>(
    api: &GrafanaApi<D>,
    account: &str,
    ds: &str,
) -> Result<(Arc<JsonHttp>, String), HandError> {
    uid(ds)?;
    let c = api.client(account).await?;
    let v = c
        .json(Method::GET, &["api", "datasources", "uid", ds], &[], None)
        .await?;
    let kind = v["type"].as_str().ok_or(HandError::InvalidResponse)?;
    if !matches!(
        kind,
        "postgres" | "grafana-postgresql-datasource" | "mysql" | "mssql"
    ) {
        return Err(invalid(
            "supported SQL plugins: PostgreSQL, MySQL and MSSQL",
        ));
    }
    Ok((c, kind.to_owned()))
}
async fn execute(
    c: &JsonHttp,
    ds: &str,
    kind: &str,
    q: &str,
    t: (i64, i64),
    n: u32,
) -> Result<Value, HandError> {
    let v = query(
        c,
        ds,
        kind,
        t,
        json!({"rawSql":q,"format":"table","editorMode":"code","rawQuery":true}),
    )
    .await?;
    rows(&v, n)
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn sql_metadata(&self, p: &SqlMetadata, op: &str) -> Result<Value, HandError> {
        let (c, kind) = connection(self, &p.account_id, &p.datasource_uid).await?;
        let q = metadata_sql(p, &kind, op)?;
        let v = execute(&c, &p.datasource_uid, &kind, &q, range(None, None)?, 500).await?;
        let entries = v["rows"].as_array().ok_or(HandError::InvalidResponse)?;
        let mut out = Vec::new();
        for r in entries {
            let get = |k: &str| {
                r.get(k)
                    .or_else(|| r.get(k.to_uppercase()))
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            out.push(match op{
                "databases"=>if kind=="mysql"{json!({"database":get("schema_name")})}else{json!({"schema":get("schema_name")})},
                "tables"=>if kind=="mysql"{json!({"database":get("table_schema"),"name":get("table_name"),"type":get("table_type")})}else{json!({"schema":get("table_schema"),"name":get("table_name"),"type":get("table_type")})},
                _=>json!({"name":get("column_name"),"type":get("data_type"),"nullable":get("is_nullable"),"default":get("column_default")}),
            });
        }
        Ok(match op {
            "databases" => json!({"databases":out}),
            "tables" => json!({"tables":out}),
            _ => json!({"columns":out}),
        })
    }
    pub async fn sql_query(&self, p: &SqlQuery) -> Result<Value, HandError> {
        let n = p.limit.unwrap_or(100);
        if !(1..=1000).contains(&n) {
            return Err(invalid("limit must be 1..1000"));
        }
        let (c, kind) = connection(self, &p.account_id, &p.datasource_uid).await?;
        let sql = restricted(&p.query, &kind, n)?;
        let mut v = execute(
            &c,
            &p.datasource_uid,
            &kind,
            &sql,
            range(p.start.as_deref(), p.end.as_deref())?,
            n,
        )
        .await?;
        v["processedQuery"] = json!(sql);
        Ok(v)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restricted_sql() {
        assert_eq!(
            restricted("SELECT id, name FROM public.users LIMIT 20", "postgres", 10).unwrap(),
            "SELECT \"id\", \"name\" FROM \"public\".\"users\" LIMIT 10"
        );
        assert_eq!(
            restricted("SELECT * FROM dbo.metrics", "mssql", 10).unwrap(),
            "SELECT TOP 10 * FROM [dbo].[metrics]"
        );
        for q in [
            "SELECT pg_sleep(2) FROM x",
            "SELECT * FROM x; DROP TABLE y",
            "SELECT * FROM x FOR UPDATE",
            "SELECT a INTO b FROM x",
            "SELECT * FROM x UNION SELECT * FROM y",
            "SELECT * FROM x WHERE 1=1",
            "SELECT * FROM x -- comment",
        ] {
            assert!(restricted(q, "postgres", 10).is_err(), "{q}");
        }
    }
}
