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
fn select_projection(columns: &str, kind: &str) -> Result<String, HandError> {
    if columns == "*" {
        return Ok(columns.to_owned());
    }
    columns
        .split(',')
        .map(|column| quote(column.trim(), kind))
        .collect::<Result<Vec<_>, _>>()
        .map(|columns| columns.join(", "))
}

fn select_relation(table: &[&str], kind: &str) -> Result<String, HandError> {
    if !(1..=2).contains(&table.len()) {
        return Err(invalid("table or schema.table required"));
    }
    table
        .iter()
        .map(|part| quote(part, kind))
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join("."))
}

fn select_limit(tail: &[&str], maximum: u32) -> Result<u32, HandError> {
    match tail {
        [] => Ok(maximum),
        [keyword, value] if keyword.eq_ignore_ascii_case("limit") => value
            .parse::<u32>()
            .ok()
            .filter(|value| *value > 0)
            .map(|value| value.min(maximum))
            .ok_or_else(|| invalid("invalid LIMIT")),
        _ => Err(invalid(
            "only projection, one table and optional LIMIT are supported",
        )),
    }
}

fn select_from_clause(words: &[&str]) -> Result<usize, HandError> {
    if words.len() < 4 || !words[0].eq_ignore_ascii_case("select") {
        return Err(invalid(
            "supported grammar: SELECT columns FROM schema.table [LIMIT n]",
        ));
    }
    words
        .iter()
        .position(|word| word.eq_ignore_ascii_case("from"))
        .filter(|index| *index >= 2 && *index + 1 < words.len())
        .ok_or_else(|| invalid("invalid SELECT"))
}

fn restricted(input: &str, kind: &str, maximum: u32) -> Result<String, HandError> {
    if input.len() > 4096 {
        return Err(invalid("SQL query too long"));
    }
    let words = input.split_whitespace().collect::<Vec<_>>();
    let from = select_from_clause(&words)?;
    let projection = select_projection(&words[1..from].join(" "), kind)?;
    let table = select_relation(&words[from + 1].split('.').collect::<Vec<_>>(), kind)?;
    let limit = select_limit(&words[from + 2..], maximum)?;
    Ok(if kind == "mssql" {
        format!("SELECT TOP {limit} {projection} FROM {table}")
    } else {
        format!("SELECT {projection} FROM {table} LIMIT {limit}")
    })
}
struct MetadataSql {
    select: &'static str,
    from: &'static str,
    filter: String,
    order: &'static str,
}

fn validate_metadata_scope(input: &SqlMetadata, kind: &str) -> Result<Option<String>, HandError> {
    if input.schema.is_some() && kind == "mysql" {
        return Err(invalid("use database for MySQL"));
    }
    if input.database.is_some() && kind != "mysql" {
        return Err(invalid("cross-database overrides are not supported"));
    }
    let schema = input.schema.as_deref().or(input.database.as_deref());
    if let Some(schema) = schema {
        checked(schema)?;
    }
    Ok(schema.map(str::to_owned))
}

fn database_metadata_sql(kind: &str) -> MetadataSql {
    let exclusions = metadata_exclusions(kind);
    MetadataSql {
        select: "schema_name AS schema_name",
        from: "information_schema.schemata",
        filter: format!("schema_name NOT IN ({exclusions})"),
        order: "schema_name",
    }
}

fn table_metadata_sql(kind: &str, schema: Option<&str>) -> MetadataSql {
    let exclusions = metadata_exclusions(kind);
    MetadataSql {
        select: "table_schema AS table_schema,table_name AS table_name,table_type AS table_type",
        from: "information_schema.tables",
        filter: format!(
            "table_schema NOT IN ({exclusions}){}",
            schema
                .map(|schema| format!(" AND table_schema = '{schema}'"))
                .unwrap_or_default(),
        ),
        order: "table_schema,table_name",
    }
}

fn metadata_schema<'a>(schema: Option<&'a str>, kind: &str) -> Result<&'a str, HandError> {
    schema
        .or(match kind {
            "mssql" => Some("dbo"),
            "mysql" => None,
            _ => Some("public"),
        })
        .ok_or_else(|| invalid("database required for MySQL table description"))
}

fn describe_metadata_sql(
    input: &SqlMetadata,
    kind: &str,
    schema: Option<&str>,
) -> Result<MetadataSql, HandError> {
    let table = checked(
        input
            .table
            .as_deref()
            .ok_or_else(|| invalid("table required"))?,
    )?;
    let schema = metadata_schema(schema, kind)?;
    Ok(MetadataSql {
        select: "column_name AS column_name,data_type AS data_type,is_nullable AS is_nullable,column_default AS column_default",
        from: "information_schema.columns",
        filter: format!("table_schema = '{schema}' AND table_name = '{table}'"),
        order: "ordinal_position",
    })
}

fn metadata_exclusions(kind: &str) -> &'static str {
    match kind {
        "mysql" => "'information_schema','mysql','performance_schema','sys'",
        "mssql" => "'INFORMATION_SCHEMA','sys'",
        _ => "'information_schema','pg_catalog'",
    }
}

fn format_metadata_sql(query: MetadataSql, kind: &str) -> String {
    if kind == "mssql" {
        format!(
            "SELECT TOP 500 {} FROM {} WHERE {} ORDER BY {}",
            query.select, query.from, query.filter, query.order
        )
    } else {
        format!(
            "SELECT {} FROM {} WHERE {} ORDER BY {} LIMIT 500",
            query.select, query.from, query.filter, query.order
        )
    }
}

fn metadata_sql(input: &SqlMetadata, kind: &str, operation: &str) -> Result<String, HandError> {
    let schema = validate_metadata_scope(input, kind)?;
    let query = match operation {
        "databases" => database_metadata_sql(kind),
        "tables" => table_metadata_sql(kind, schema.as_deref()),
        "describe" => describe_metadata_sql(input, kind, schema.as_deref())?,
        _ => return Err(invalid("unknown metadata operation")),
    };
    Ok(format_metadata_sql(query, kind))
}
fn validate_sql_datasource_kind(kind: &str) -> Result<(), HandError> {
    if matches!(
        kind,
        "postgres" | "grafana-postgresql-datasource" | "mysql" | "mssql"
    ) {
        Ok(())
    } else {
        Err(invalid(
            "supported SQL plugins: PostgreSQL, MySQL and MSSQL",
        ))
    }
}

async fn connection<D: AccountDirectory>(
    api: &GrafanaApi<D>,
    account: &str,
    ds: &str,
) -> Result<(Arc<JsonHttp>, String), HandError> {
    uid(ds)?;
    let client = api.client(account).await?;
    let metadata = client
        .json(Method::GET, &["api", "datasources", "uid", ds], &[], None)
        .await?;
    let kind = metadata["type"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    validate_sql_datasource_kind(kind)?;
    Ok((client, kind.to_owned()))
}
struct SqlExecution<'a> {
    datasource_uid: &'a str,
    kind: &'a str,
    query: &'a str,
    time: (i64, i64),
    limit: u32,
}

fn metadata_value(row: &Value, key: &str) -> Value {
    row.get(key)
        .or_else(|| row.get(key.to_uppercase()))
        .cloned()
        .unwrap_or(Value::Null)
}

fn database_metadata_row(row: &Value, kind: &str) -> Value {
    if kind == "mysql" {
        json!({"database":metadata_value(row, "schema_name")})
    } else {
        json!({"schema":metadata_value(row, "schema_name")})
    }
}

fn table_metadata_row(row: &Value, kind: &str) -> Value {
    let schema = metadata_value(row, "table_schema");
    let name = metadata_value(row, "table_name");
    let table_type = metadata_value(row, "table_type");
    if kind == "mysql" {
        json!({"database":schema,"name":name,"type":table_type})
    } else {
        json!({"schema":schema,"name":name,"type":table_type})
    }
}

fn column_metadata_row(row: &Value) -> Value {
    json!({
        "name":metadata_value(row, "column_name"),
        "type":metadata_value(row, "data_type"),
        "nullable":metadata_value(row, "is_nullable"),
        "default":metadata_value(row, "column_default"),
    })
}

fn metadata_row(row: &Value, kind: &str, operation: &str) -> Value {
    match operation {
        "databases" => database_metadata_row(row, kind),
        "tables" => table_metadata_row(row, kind),
        _ => column_metadata_row(row),
    }
}

fn metadata_rows(response: &Value, kind: &str, operation: &str) -> Result<Value, HandError> {
    let rows = response["rows"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let output = rows
        .iter()
        .map(|row| metadata_row(row, kind, operation))
        .collect::<Vec<_>>();
    Ok(match operation {
        "databases" => json!({"databases":output}),
        "tables" => json!({"tables":output}),
        _ => json!({"columns":output}),
    })
}

async fn execute(client: &JsonHttp, request: SqlExecution<'_>) -> Result<Value, HandError> {
    let result = query(
        client,
        request.datasource_uid,
        request.kind,
        request.time,
        json!({
            "rawSql":request.query, "format":"table",
            "editorMode":"code", "rawQuery":true,
        }),
    )
    .await?;
    rows(&result, request.limit)
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn sql_metadata(
        &self,
        input: &SqlMetadata,
        operation: &str,
    ) -> Result<Value, HandError> {
        let (client, kind) = connection(self, &input.account_id, &input.datasource_uid).await?;
        let statement = metadata_sql(input, &kind, operation)?;
        let request = SqlExecution {
            datasource_uid: &input.datasource_uid,
            kind: &kind,
            query: &statement,
            time: range(None, None)?,
            limit: 500,
        };
        let response = execute(&client, request).await?;
        metadata_rows(&response, &kind, operation)
    }
    fn sql_query_limit(input: &SqlQuery) -> Result<u32, HandError> {
        let limit = input.limit.unwrap_or(100);
        if !(1..=1000).contains(&limit) {
            return Err(invalid("limit must be 1..1000"));
        }
        Ok(limit)
    }

    fn sql_query_statement(
        input: &SqlQuery,
        kind: &str,
        limit: u32,
    ) -> Result<(String, (i64, i64)), HandError> {
        let statement = restricted(&input.query, kind, limit)?;
        let time = range(input.start.as_deref(), input.end.as_deref())?;
        Ok((statement, time))
    }

    pub async fn sql_query(&self, input: &SqlQuery) -> Result<Value, HandError> {
        let limit = Self::sql_query_limit(input)?;
        let (client, kind) = connection(self, &input.account_id, &input.datasource_uid).await?;
        let (statement, time) = Self::sql_query_statement(input, &kind, limit)?;
        let request = SqlExecution {
            datasource_uid: &input.datasource_uid,
            kind: &kind,
            query: &statement,
            time,
            limit,
        };
        let mut response = execute(&client, request).await?;
        response["processedQuery"] = json!(statement);
        Ok(response)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn assert_rejected_sql(queries: &[&str]) {
        for query in queries {
            assert!(restricted(query, "postgres", 10).is_err(), "{query}");
        }
    }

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
        assert_rejected_sql(&[
            "SELECT pg_sleep(2) FROM x",
            "SELECT * FROM x; DROP TABLE y",
            "SELECT * FROM x FOR UPDATE",
            "SELECT a INTO b FROM x",
            "SELECT * FROM x UNION SELECT * FROM y",
            "SELECT * FROM x WHERE 1=1",
            "SELECT * FROM x -- comment",
        ]);
    }

    fn metadata_input() -> SqlMetadata {
        SqlMetadata {
            account_id: "grafana".into(),
            datasource_uid: "sql".into(),
            schema: None,
            database: None,
            table: Some("users".into()),
        }
    }

    #[test]
    fn metadata_description_uses_backend_schema_defaults() {
        let input = metadata_input();
        let postgres = metadata_sql(&input, "postgres", "describe").unwrap();
        let mssql = metadata_sql(&input, "mssql", "describe").unwrap();
        assert!(postgres.contains("table_schema = 'public'"));
        assert!(mssql.contains("table_schema = 'dbo'"));
        assert!(metadata_sql(&input, "mysql", "describe").is_err());
    }

    #[test]
    fn metadata_rows_normalize_provider_column_case() {
        let response = json!({"rows":[{"SCHEMA_NAME":"public"}]});
        let projected = metadata_rows(&response, "postgres", "databases").unwrap();
        assert_eq!(projected["databases"][0]["schema"], "public");

        let mysql = metadata_rows(
            &json!({"rows":[{"TABLE_SCHEMA":"metrics","TABLE_NAME":"cpu","TABLE_TYPE":"BASE TABLE"}]}),
            "mysql",
            "tables",
        )
        .unwrap();
        assert_eq!(mysql["tables"][0]["database"], "metrics");
        assert_eq!(mysql["tables"][0]["name"], "cpu");
    }

    #[test]
    fn metadata_scope_rejects_cross_database_overrides() {
        let mut input = metadata_input();
        input.schema = Some("public".into());
        assert!(validate_metadata_scope(&input, "mysql").is_err());
        input.schema = None;
        input.database = Some("other".into());
        assert!(validate_metadata_scope(&input, "postgres").is_err());
    }
}
