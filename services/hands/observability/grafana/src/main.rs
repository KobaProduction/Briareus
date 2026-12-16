mod consent;
mod grafana;
mod mcp;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    mcp::run().await
}

mod upstream;

mod queries;

mod dashboard;

mod datasources;

mod alerting;

mod admin;
mod navigation;

mod datasource_config;

mod dashboard_native;

mod graphite;

mod cloud;
mod profiling;

mod dbo11y;
mod special;

mod notebooks;

mod cloud_extra;

mod agento11y;

mod helpers;

mod loki_analysis;

mod plugin_catalog;
mod search_backends;

mod cloudwatch_logs;

mod incident;

mod docs;

mod tempo_extra;

mod render;

mod sql;

mod api_request;
mod assistant;

mod oncall;

mod app;
mod approval;

mod policy;

mod policy_store;
mod policy_upgrade;

mod notifications;
