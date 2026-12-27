//! Complete native Grafana MCP wire acceptance using the actual Rust Hand.
//! All provider, Panel, collector and policy storage are disposable local fixtures.
//! This replaces Python-only FastMCP contract harnesses without weakening owner security.
#![cfg(unix)]
#[path = "../../../../../shared/provider-accounts/tests/support/ephemeral.rs"]
mod owner_pg;
use briareus_provider_accounts::ProviderHand;

use axum::{
    Router,
    body::Bytes,
    extract::{OriginalUri, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::{Value, json};
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
use std::{
    collections::BTreeSet,
    net::TcpListener as StdListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, task::JoinHandle, time::sleep};

const PROVIDER_KEY: &str = "fixture-grafana-token";
const PANEL_KEY: &str = "fixture-panel-token";
const COLLECTOR_KEY: &str = "Bearer fixture-otel-token";
const RULE_GROUP: &str = "/api/v1/provisioning/folder/ops/rule-groups/ops";
const POLICIES: &str = "/api/v1/provisioning/policies";
const NAMESPACE: &str = "stacks-42";
const RULE: &str = "rule";

#[derive(Clone, Debug)]
struct Captured {
    method: String,
    path: String,
    body: Value,
}
#[derive(Clone)]
struct CollectorEnvelope {
    path: String,
    body: Vec<u8>,
}
#[derive(Clone, Copy)]
struct ProviderFixtureOptions {
    native: bool,
    external_oncall: bool,
}

impl ProviderFixtureOptions {
    const CLASSIC: Self = Self {
        native: false,
        external_oncall: false,
    };
    const NATIVE: Self = Self {
        native: true,
        ..Self::CLASSIC
    };
    const EXTERNAL_ONCALL: Self = Self {
        external_oncall: true,
        ..Self::CLASSIC
    };
}

struct FixtureState {
    base: String,
    native: bool,
    external_oncall: bool,
    routing_policy: Value,
    rule_group: Value,
    requests: Vec<Captured>,
    telemetry: Vec<CollectorEnvelope>,
}
impl FixtureState {
    fn new(options: ProviderFixtureOptions) -> Self {
        Self {
            base: String::new(),
            native: options.native,
            external_oncall: options.external_oncall,
            routing_policy: json!({"receiver":"ops"}),
            rule_group: json!({
                "folderUid":"ops", "title":"ops", "interval":60,
                "rules":[{"uid":"rule","title":"CPU"}]
            }),
            requests: Vec::new(),
            telemetry: Vec::new(),
        }
    }
}
fn classic_dashboard() -> Value {
    json!({
        "uid":"cpu","id":7,"version":4,"title":"CPU",
        "panels":[{"id":1,"type":"timeseries","title":"CPU load",
            "targets":[{"refId":"A","expr":"up",
                "datasource":{"uid":"prom","type":"prometheus"}}]}]
    })
}
fn native_metadata() -> Value {
    json!({
        "name":"cpu","namespace":NAMESPACE,"resourceVersion":"123",
        "generation":4,"annotations":{"grafana.app/folder":"ops"}
    })
}
fn native_v2() -> Value {
    json!({
        "apiVersion":"dashboard.grafana.app/v2beta1",
        "metadata":native_metadata(),
        "spec":{
            "title":"CPU native","layout":{"kind":"AutoGridLayout"},
            "elements":{"p1":{"kind":"Panel","spec":{
                "id":1,"title":"CPU load","vizConfig":{"group":"timeseries"},
                "data":{"spec":{"queries":[{"spec":{"refId":"A","query":{
                    "group":"prometheus","datasource":{"name":"prom"},
                    "spec":{"expr":"up"}
                }}}]}}
            }}},
            "variables":[{"kind":"QueryVariable","spec":{"name":"job","label":"Job"}}],
            "timeSettings":{"from":"now-6h","to":"now"}
        }
    })
}
fn notebook() -> Value {
    json!({
        "apiVersion":"dashboard.grafana.app/v2beta1", "kind":"Notebook",
        "metadata":{"name":"nb","namespace":NAMESPACE,"resourceVersion":"7"},
        "spec":{"title":"Notebook","elements":{},
            "layout":{"kind":"NotebookLayout","spec":{"cells":[]}}}
    })
}
fn datasource_kind(uid: &str) -> Option<&'static str> {
    match uid {
        "prom" => Some("prometheus"),
        "loki" => Some("loki"),
        "tempo" => Some("tempo"),
        "graphite" => Some("graphite"),
        "cw" => Some("cloudwatch"),
        "gcl" => Some("googlecloud-logging-datasource"),
        "pyro" => Some("grafana-pyroscope-datasource"),
        "azure" => Some("grafana-azure-monitor-datasource"),
        "xray" => Some("grafana-x-ray-datasource"),
        "qw" => Some("quickwit-quickwit-datasource"),
        "es" => Some("elasticsearch"),
        "influx" => Some("influxdb"),
        "pg" => Some("grafana-postgresql-datasource"),
        _ => None,
    }
}

fn datasource_has_provider_settings(uid: &str) -> bool {
    [
        "cw", "gcl", "pyro", "azure", "xray", "qw", "es", "influx", "pg",
    ]
    .contains(&uid)
}

fn datasource_value(uid: &str, kind: &str) -> Value {
    if uid == "prom" {
        return json!({
            "uid":"prom","name":"Prometheus","type":"prometheus",
            "secureJsonData":{"secret":PROVIDER_KEY},
            "secureJsonFields":{"basicAuthPassword":true},
            "version":4,"url":"http://prometheus:9090","access":"proxy",
            "jsonData":{"httpMethod":"GET"}
        });
    }
    if datasource_has_provider_settings(uid) {
        return json!({"uid":uid,"type":kind,"jsonData":{"index":"logs"}});
    }
    json!({"uid":uid,"name":match uid {"loki"=>"Loki","tempo"=>"Tempo",_=>"Graphite"},"type":kind})
}

fn datasource(uid: &str) -> Value {
    datasource_kind(uid).map_or(Value::Null, |kind| datasource_value(uid, kind))
}
fn response(status: StatusCode, body: Value) -> Response {
    (status, axum::Json(body)).into_response()
}
fn png_pdf(is_pdf: bool) -> Response {
    let (mime, content) = if is_pdf {
        ("application/pdf", b"%PDF-1.7\nfixture".as_slice())
    } else {
        ("image/png", b"\x89PNG\r\n\x1a\nfixture".as_slice())
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, mime)],
        Bytes::copy_from_slice(content),
    )
        .into_response()
}
fn get_dashboard_document_route(path: &str, dashboard: &Value) -> Option<Value> {
    match path {
        "/api/dashboards/uid/cpu" => {
            Some(json!({"dashboard":dashboard,"meta":{"folderUid":"ops"}}))
        }
        "/api/dashboards/uid/cpu/versions" => Some(json!([{"version":4,"createdBy":"fixture"}])),
        "/api/dashboards/uid/cpu/versions/3" => {
            let mut older = dashboard.clone();
            older["version"] = json!(3);
            Some(json!({"data":older,"version":3}))
        }
        _ => None,
    }
}

fn get_annotation_route(path: &str, dashboard: &Value) -> Option<Value> {
    match path {
        "/api/annotations" => Some(json!([{"id":12,"text":"deploy"}])),
        "/api/annotations/tags" => Some(json!({"tags":[{"tag":"deploy"}]})),
        "/api/dashboard/snapshots" => Some(json!([{"key":"snap","name":"CPU"}])),
        "/api/snapshots/snap" => Some(json!({"dashboard":dashboard})),
        _ => None,
    }
}

fn get_dashboard_route(path: &str, dashboard: &Value) -> Option<Value> {
    if path == "/api/search" {
        return Some(json!([{"uid":"cpu","title":"CPU"}]));
    }
    if path == "/api/org" {
        return Some(json!({"id":42,"name":"Fixture"}));
    }
    get_dashboard_document_route(path, dashboard).or_else(|| get_annotation_route(path, dashboard))
}

fn get_graphite_route(path: &str) -> Option<Value> {
    match path {
        "/api/datasources/proxy/uid/graphite/metrics/find" => {
            Some(json!([{"id":"cpu","text":"cpu","leaf":1,"expandable":0}]))
        }
        "/api/datasources/uid/graphite/resources/tags" => Some(json!([{"tag":"env"}])),
        _ => None,
    }
}

fn get_prometheus_route(path: &str) -> Option<Value> {
    match path {
        "/api/datasources/uid/prom/resources/api/v1/labels" => {
            Some(json!({"status":"success","data":["job"]}))
        }
        "/api/datasources/proxy/uid/prom/api/v1/label/job/values" => {
            Some(json!({"status":"success","data":["api"]}))
        }
        "/api/datasources/uid/prom/resources/api/v1/label/__name__/values" => {
            Some(json!({"status":"success","data":["up"]}))
        }
        "/api/datasources/uid/prom/resources/api/v1/metadata" => {
            Some(json!({"status":"success","data":{"up":[{"type":"gauge"}]}}))
        }
        _ => None,
    }
}

fn get_loki_route(path: &str) -> Option<Value> {
    match path {
        "/api/datasources/proxy/uid/loki/loki/api/v1/labels" => {
            Some(json!({"status":"success","data":["app"]}))
        }
        "/api/datasources/uid/loki/resources/label/app/values" => {
            Some(json!({"status":"success","data":["api"]}))
        }
        "/api/datasources/proxy/uid/loki/loki/api/v1/index/stats" => {
            Some(json!({"streams":1,"bytes":100}))
        }
        "/api/datasources/proxy/uid/loki/loki/api/v1/patterns" => {
            Some(json!({"data":[{"pattern":"log <_>"}]}))
        }
        _ => None,
    }
}

fn get_tempo_route(path: &str) -> Option<Value> {
    match path {
        "/api/datasources/proxy/uid/tempo/api/search" => {
            Some(json!({"traces":[{"traceID":"a".repeat(32)}]}))
        }
        "/api/datasources/proxy/uid/tempo/api/v2/search/tags" => {
            Some(json!({"scopes":[{"name":"resource","tags":["service.name"]}]}))
        }
        "/api/datasources/proxy/uid/tempo/api/v2/search/tag/resource.service.name/values" => {
            Some(json!({"tagValues":[]}))
        }
        "/api/datasources/proxy/uid/tempo/api/metrics/query_range" => Some(json!({"series":[]})),
        _ => None,
    }
}

fn get_datasource_route(path: &str, prometheus: &Value) -> Option<Value> {
    if path == "/api/datasources" {
        return Some(json!([prometheus, datasource("loki"), datasource("tempo")]));
    }
    if path == "/api/datasources/uid/prom/health" {
        return Some(json!({"status":"OK","message":PROVIDER_KEY}));
    }
    get_graphite_route(path)
        .or_else(|| get_prometheus_route(path))
        .or_else(|| get_loki_route(path))
        .or_else(|| get_tempo_route(path))
        .or_else(|| {
            if path.starts_with("/api/datasources/uid/") && !path.contains("/resources/") {
                let uid = path.trim_start_matches("/api/datasources/uid/");
                let value = datasource(uid);
                return (!value.is_null()).then_some(value);
            }
            None
        })
}

fn get_provisioning_alert_route(fixture: &FixtureState, path: &str) -> Option<Value> {
    match path {
        "/api/v1/provisioning/alert-rules" => Some(json!([])),
        "/api/v1/provisioning/alert-rules/rule" => {
            Some(json!({"uid":"rule","title":"CPU","folderUID":"ops","ruleGroup":"ops"}))
        }
        RULE_GROUP => Some(fixture.rule_group.clone()),
        POLICIES => Some(fixture.routing_policy.clone()),
        "/api/v1/provisioning/contact-points" => Some(
            json!([{"uid":"receiver","name":"ops","type":"webhook","settings":{"url":PROVIDER_KEY}}]),
        ),
        "/api/v1/provisioning/mute-timings" => Some(json!([{"name":"weekend"}])),
        "/api/v1/provisioning/mute-timings/weekend" => Some(json!({"name":"weekend"})),
        _ => None,
    }
}

fn get_alertmanager_route(path: &str) -> Option<Value> {
    match path {
        "/api/alertmanager/grafana/api/v2/silences" => Some(json!([{"id":"silence"}])),
        "/api/alertmanager/grafana/api/v2/silence/silence" => Some(json!({"id":"silence"})),
        _ => None,
    }
}

fn get_prometheus_rules_route(path: &str) -> Option<Value> {
    if path == "/api/prometheus/grafana/api/v1/rules" {
        return Some(
            json!({"status":"success","data":{"groups":[{"name":"ops","folderUid":"ops","rules":[{"uid":"rule","name":"CPU","state":"firing","health":"ok"}]}]}}),
        );
    }
    if path == "/api/ruler/grafana/api/v1/rule/rule/versions" {
        return Some(json!([{"version":1}]));
    }
    None
}

fn get_alerting_route(fixture: &FixtureState, path: &str) -> Option<Value> {
    get_provisioning_alert_route(fixture, path)
        .or_else(|| get_alertmanager_route(path))
        .or_else(|| get_prometheus_rules_route(path))
}

fn get_plugin_settings_route(fixture: &FixtureState, path: &str) -> Option<Value> {
    match path {
        "/api/plugins/prometheus/settings" => Some(
            json!({"id":"prometheus","name":"Prometheus","type":"datasource","enabled":true,"info":{"version":"1"},"jsonData":{"secret":PROVIDER_KEY}}),
        ),
        "/api/plugins/grafana-irm-app/settings" => Some(
            json!({"jsonData":{"onCallApiUrl":if fixture.external_oncall {"http://127.0.0.1:1/oncall".to_owned()} else {format!("{}/oncall",fixture.base)}}}),
        ),
        "/api/frontend/settings" => Some(json!({"namespace":NAMESPACE})),
        _ => None,
    }
}

fn get_access_route(fixture: &FixtureState, path: &str) -> Option<Value> {
    let value = match path {
        "/api/teams/search" => Some(json!({"teams":[{"id":1,"name":"ops"}],"totalCount":1})),
        "/api/org/users/search" => {
            Some(json!({"orgUsers":[{"userId":2,"login":"fixture"}],"totalCount":1}))
        }
        "/api/access-control/roles" => Some(json!([{"uid":"role"}])),
        "/api/access-control/roles/role" => Some(json!({"uid":"role","permissions":[]})),
        "/api/access-control/roles/role/assignments" => Some(json!({"users":[2]})),
        "/api/access-control/dashboards/cpu" => Some(json!([{"permission":"View"}])),
        "/api/access-control/dashboards/description" => Some(json!({"permissions":["View"]})),
        "/api/user" => Some(
            json!({"login":"fixture","orgId":1,"isGrafanaAdmin":false,"authToken":PROVIDER_KEY}),
        ),
        "/api/user/orgs" => Some(json!([{"orgId":1,"name":"ops","role":"Viewer"}])),
        _ => None,
    };
    value.or_else(|| get_plugin_settings_route(fixture, path))
}

fn get_native_dashboard_route(
    fixture: &FixtureState,
    path: &str,
    version: &Value,
    dashboard: &Value,
) -> Option<Value> {
    if !fixture.native {
        return None;
    }
    match path {
        "/apis/dashboard.grafana.app" => {
            Some(json!({"versions":[{"version":"v1beta1"},{"version":"v2beta1"}]}))
        }
        "/apis/dashboard.grafana.app/v1beta1/namespaces/stacks-42/dashboards/cpu" => Some(
            json!({"apiVersion":"dashboard.grafana.app/v1beta1","metadata":version,"spec":dashboard,"status":{"conversion":{"storedVersion":"v1"}}}),
        ),
        "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/dashboards/cpu" => {
            Some(native_v2())
        }
        _ => None,
    }
}

fn get_notebook_route(path: &str) -> Option<Value> {
    match path {
        "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/notebooks" => {
            Some(json!({"items":[notebook()]}))
        }
        "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/notebooks/nb" => Some(notebook()),
        _ => None,
    }
}

fn get_repository_route(path: &str) -> Option<Value> {
    match path {
        "/apis/provisioning.grafana.app/v0alpha1/namespaces/stacks-42/repositories" => Some(
            json!({"items":[{"metadata":{"name":"repo"},"spec":{"type":"github","github":{"url":"https://example.test/repo","token":PROVIDER_KEY}}}]}),
        ),
        "/apis/provisioning.grafana.app/v0alpha1/namespaces/stacks-42/repositories/repo/files/folder/dashboard.json" => {
            Some(json!({"resource":{"action":"create","type":{"kind":"Dashboard"}},"errors":[]}))
        }
        _ => None,
    }
}

const NOTIFICATION_API: &str =
    "/apis/notifications.alerting.grafana.app/v1beta1/namespaces/default";

fn template_fixture(content: &str, version: &str) -> Value {
    json!({
        "apiVersion":"notifications.alerting.grafana.app/v1beta1",
        "kind":"TemplateGroup",
        "metadata":{"name":"ru-alerts","namespace":"default","resourceVersion":version},
        "spec":{"title":"ru-alerts","kind":"grafana","content":content}
    })
}

fn receiver_fixture() -> Value {
    json!({
        "metadata":{"name":"ops","namespace":"default","resourceVersion":"3"},
        "spec":{"title":"Ops","integrations":[
            {"uid":"telegram1","type":"telegram","version":"1",
                "settings":{"bottoken":"fixture-telegram-private","chatid":"private"}}
        ]}
    })
}

const FIXTURE_TEMPLATE_CONTENT: &str = "{{ define \"ru.alert\" }}Готово{{ end }}";

fn get_notification_route(path: &str) -> Option<Value> {
    let templates = format!("{NOTIFICATION_API}/templategroups");
    let receivers = format!("{NOTIFICATION_API}/receivers");
    if path == templates {
        return Some(json!({"items":[template_fixture(FIXTURE_TEMPLATE_CONTENT,"1")]}));
    }
    if path == format!("{templates}/ru-alerts") {
        return Some(template_fixture(FIXTURE_TEMPLATE_CONTENT, "1"));
    }
    if path == receivers {
        return Some(json!({"items":[receiver_fixture()]}));
    }
    if path == format!("{receivers}/ops") {
        return Some(receiver_fixture());
    }
    None
}

fn notification_preview_response(body: &Value) -> Response {
    let outcome = if body["template"]
        .as_str()
        .is_some_and(|text| text.contains("broken"))
    {
        json!({"errors":[{"name":"ru.alert","kind":"invalid_template","message":"private-template-error"}]})
    } else {
        json!({"results":[{"name":"ru.alert","text":"Тревога: Ghidra test","scope":"."}],"errors":[]})
    };
    response(StatusCode::OK, outcome)
}

fn receiver_test_response(body: &Value) -> Response {
    let status = if body["integration"]["uid"] == "telegram1"
        && body["integration"].get("settings").is_none()
    {
        "success"
    } else {
        "failure"
    };
    response(StatusCode::OK, json!({"status":status,"duration":"2ms"}))
}

fn updated_template_response(body: &Value) -> Response {
    if body["metadata"]["resourceVersion"] != "1" {
        return response(StatusCode::CONFLICT, json!({"message":"private-conflict"}));
    }
    response(
        StatusCode::OK,
        template_fixture(body["spec"]["content"].as_str().unwrap_or(""), "2"),
    )
}

fn template_group_mutation(method: &Method, path: &str, body: &Value) -> Option<Response> {
    let templates = format!("{NOTIFICATION_API}/templategroups");
    if path == templates && *method == Method::POST {
        return Some(response(
            StatusCode::CREATED,
            template_fixture(body["spec"]["content"].as_str().unwrap_or(""), "2"),
        ));
    }
    if path == format!("{templates}/ru-alerts") && *method == Method::PUT {
        return Some(updated_template_response(body));
    }
    if path == format!("{templates}/ru-alerts") && *method == Method::DELETE {
        return Some(response(StatusCode::OK, json!({"status":"Success"})));
    }
    None
}

fn notification_mutation(method: &Method, path: &str, body: &Value) -> Option<Response> {
    let receivers = format!("{NOTIFICATION_API}/receivers");
    if path == "/api/alertmanager/grafana/config/api/v1/templates/test" && *method == Method::POST {
        return Some(notification_preview_response(body));
    }
    if path == format!("{receivers}/ops/test") && *method == Method::POST {
        return Some(receiver_test_response(body));
    }
    template_group_mutation(method, path, body)
}

fn get_route(fixture: &FixtureState, path: &str) -> Option<Value> {
    let prometheus = datasource("prom");
    let dashboard = classic_dashboard();
    let version = native_metadata();
    get_dashboard_route(path, &dashboard)
        .or_else(|| get_datasource_route(path, &prometheus))
        .or_else(|| get_alerting_route(fixture, path))
        .or_else(|| get_access_route(fixture, path))
        .or_else(|| get_native_dashboard_route(fixture, path, &version, &dashboard))
        .or_else(|| get_notebook_route(path))
        .or_else(|| get_repository_route(path))
        .or_else(|| get_notification_route(path))
        .or_else(|| extra_get(path))
}

const AGENT_OBSERVABILITY_ROUTES: &[&str] = &[
    "query/conversations",
    "query/conversations/c",
    "query/generations/g",
    "query/generations/g/scores",
    "query/agents",
    "query/agents/lookup",
    "query/agents/versions",
    "query/agents/version-scores",
    "eval/evaluators",
    "eval/evaluators/e",
    "eval/templates",
    "eval/templates/t",
    "eval/templates/t/versions",
    "eval/judge/providers",
    "eval/judge/models",
    "eval/rules",
    "eval/rules/r",
    "eval/hook-rules",
    "eval/hook-rules/r",
    "eval/saved-conversations",
    "eval/saved-conversations/s",
    "eval/saved-conversations/s/collections",
    "eval/collections",
    "eval/collections/c",
    "eval/collections/c/members",
    "eval/experiments",
    "eval/experiment-facets",
    "eval/experiments/e",
    "eval/experiments/e/report",
    "eval/experiments/e/trials",
    "eval/experiments/e/scores",
    "eval/test-case-trials/t",
    "eval/test-case-trials/t/scores",
    "eval/test-case-trials/t/artifacts",
    "eval/test-suites",
    "eval/test-suites/s",
    "eval/test-suites/s/versions/v/test-cases",
    "eval/test-suites/s/versions/v/test-cases/c",
];

fn cloudwatch_extra_get(path: &str) -> Option<Value> {
    let route = path.strip_prefix("/api/datasources/uid/cw/resources/")?;
    match route {
        "namespaces" | "dimension-keys" | "dimension-values" => Some(json!([{"value":"fixture"}])),
        "metrics" | "log-groups" | "log-group-fields" => {
            Some(json!([{"value":{"name":"fixture","arn":"arn:fixture"}}]))
        }
        _ => None,
    }
}

fn google_cloud_logging_extra_get(path: &str) -> Option<Value> {
    let route = path.strip_prefix("/api/datasources/uid/gcl/resources/")?;
    ["projects", "logbuckets", "logviews"]
        .contains(&route)
        .then(|| json!(["fixture"]))
}

fn database_observability_instance_route(route: &str) -> Option<Value> {
    match route {
        "instances" => Some(json!({"data":[{"server_id":"db"}]})),
        "instances/db" => Some(json!({"data":{"server_id":"db"}})),
        "instances/db/sessions" => Some(json!({"data":{"sessions":2}})),
        "instances/db/wait-events" => Some(json!({"data":{"events":[]}})),
        "instances/db/queries" => Some(json!({"data":{"queries":[]}})),
        "recommendations" => Some(json!({"data":{"recommendations":[]}})),
        _ => None,
    }
}

fn database_observability_query_route(route: &str) -> Option<Value> {
    let query = route.strip_prefix("instances/db/queries/q/")?;
    [
        "samples",
        "explain-plan",
        "wait-events",
        "schema",
        "timeline",
    ]
    .contains(&query)
    .then(|| json!({"data":{"rows":[]}}))
}

fn database_observability_extra_get(path: &str) -> Option<Value> {
    let route = path.strip_prefix("/api/plugins/grafana-dbo11y-app/resources/api/v1/")?;
    database_observability_instance_route(route)
        .or_else(|| database_observability_query_route(route))
}

fn agent_observability_extra_get(path: &str) -> Option<Value> {
    let route = path.strip_prefix("/api/plugins/grafana-agento11y-app/resources/")?;
    AGENT_OBSERVABILITY_ROUTES
        .contains(&route)
        .then(|| json!({"items":[],"rows":[]}))
}

fn extra_get(path: &str) -> Option<Value> {
    cloudwatch_extra_get(path)
        .or_else(|| google_cloud_logging_extra_get(path))
        .or_else(|| database_observability_extra_get(path))
        .or_else(|| agent_observability_extra_get(path))
}
fn oncall_get(path: &str) -> Option<Value> {
    let schedule = json!({"id":"s","name":"Schedule","on_call_now":["u"],"shifts":["shift"]});
    let user = json!({"id":"u","username":"fixture"});
    let group = json!({"id":"a","state":"acknowledged","title":"Alert"});
    match path.strip_prefix("/oncall/api/v1/")? {
        "schedules/" => Some(json!({"results":[schedule]})),
        "schedules/s/" => Some(schedule),
        "on_call_shifts/shift/" => Some(json!({"id":"shift","name":"Shift"})),
        "users/" => Some(json!({"results":[user]})),
        "users/u/" => Some(user),
        "teams/" => Some(json!({"results":[{"id":"team","name":"Team"}]})),
        "alert_groups/" => Some(json!({"results":[group]})),
        "alert_groups/a/" => Some(group),
        _ => None,
    }
}
fn incident_field_route(method: &str, field: &Value) -> Option<Value> {
    match method {
        "FieldsService.GetFields" => Some(json!({"fields":[field]})),
        "FieldsService.GetFieldValues" => {
            Some(json!({"fieldValues":[{"field":field,"value":"option-ok"}]}))
        }
        "FieldsService.RecordFieldValue" => Some(json!({})),
        _ => None,
    }
}

fn incident_state_route(method: &str, incident: &Value) -> Option<Value> {
    match method {
        "IncidentsService.GetIncident"
        | "IncidentsService.CreateIncident"
        | "IncidentsService.UpdateStatus"
        | "IncidentsService.UpdateTitle"
        | "IncidentsService.UpdateSeverity" => Some(json!({"incident":incident})),
        "IncidentsService.QueryIncidentPreviews" => Some(json!({
            "incidentPreviews":[{"incidentID":"i","title":"test","status":"active","severityLabel":"minor",
                "fieldValues":[{"fieldUUID":"f","value":"option-ok"}]}], "cursor":{"hasMore":false}
        })),
        _ => None,
    }
}

fn incident_activity_route(method: &str, body: &Value) -> Option<Value> {
    (method == "ActivityService.AddActivity").then(|| json!({"activityItem":{"body":body["body"]}}))
}

fn incident_rpc(path: &str, body: &Value) -> Option<Value> {
    let method = path.strip_prefix("/api/plugins/grafana-irm-app/resources/api/v1/")?;
    let field = json!({"uuid":"f","name":"Status","type":"single-select",
        "selectoptions":[{"uuid":"option-ok","label":"OK","value":"ok"}]});
    let incident = json!({"incidentID":"i","title":"test","status":"active"});
    incident_field_route(method, &field)
        .or_else(|| incident_state_route(method, &incident))
        .or_else(|| incident_activity_route(method, body))
}
fn assistant_updates(body: &Value) -> Vec<Value> {
    let mut updates = vec![
        json!({"kind":"artifact-update","taskId":"t","contextId":"c",
            "artifact":{"name":"step.message","parts":[{"kind":"text","text":"answer"}]}}),
        json!({"kind":"status-update","taskId":"t","contextId":"c","status":{"state":"completed"}}),
    ];
    if body["params"]["message"]["parts"][0]["text"] == "incomplete" {
        updates.pop();
    }
    updates
}

fn encode_assistant_updates(body: &Value, updates: Vec<Value>) -> Vec<u8> {
    let mut output = Vec::new();
    for result in updates {
        output.extend(
            format!(
                "data: {}\r\n\r\n",
                json!({
                    "jsonrpc":"2.0","id":body["id"],"result":result
                })
            )
            .as_bytes(),
        );
    }
    output
}

fn assistant_sse(body: &Value) -> Vec<u8> {
    encode_assistant_updates(body, assistant_updates(body))
}
fn cloudwatch_log_query_result(query: &Value, headers: &HeaderMap) -> Option<Response> {
    if query["type"] != "logAction" {
        return None;
    }
    if headers
        .get("X-Cache-Skip")
        .and_then(|value| value.to_str().ok())
        != Some("true")
    {
        return Some(response(StatusCode::BAD_REQUEST, json!({})));
    }
    let frames = cloudwatch_query_frame(query)
        .into_iter()
        .collect::<Vec<_>>();
    Some(response(
        StatusCode::OK,
        json!({"results":{"A":{"status":200,"frames":frames}}}),
    ))
}

fn cloudwatch_query_frame(query: &Value) -> Option<Value> {
    match query["subtype"].as_str().unwrap_or("") {
        "StartQuery" => {
            Some(json!({"schema":{"fields":[{"name":"queryId"}]},"data":{"values":[["q"]]}}))
        }
        "GetQueryResults" => Some(
            json!({"schema":{"fields":[{"name":"@message"},{"name":"@ptr"}],
            "meta":{"custom":{"Status":"Complete"}}},"data":{"values":[["hello"],["internal"]]}}),
        ),
        _ => None,
    }
}

fn provider_query_error(query: &Value) -> Option<Response> {
    (query["expr"] == "fixture-error").then(|| {
        response(
            StatusCode::OK,
            json!({"results":{"A":{"status":400,"error":PROVIDER_KEY}}}),
        )
    })
}

fn graphite_query_result(query: &Value) -> Option<Response> {
    if query["datasource"]["type"] != "graphite" {
        return None;
    }
    Some(response(
        StatusCode::OK,
        json!({"results":{"A":{
        "status":200,"frames":[{"schema":{"fields":[{"type":"time"},{"type":"number","name":"cpu"}]},
            "data":{"values":[[1000,2000,3000,4000],[1,null,null,2]]}}]}}}),
    ))
}

fn query_result(body: &Value, headers: &HeaderMap) -> Response {
    let query = &body["queries"][0];
    cloudwatch_log_query_result(query, headers)
        .or_else(|| provider_query_error(query))
        .or_else(|| graphite_query_result(query))
        .unwrap_or_else(|| {
            response(
                StatusCode::OK,
                json!({"results":{"A":{"status":200,"frames":[]}}}),
            )
        })
}

fn handle_policy_mutation(
    fixture: &mut FixtureState,
    method: &Method,
    path: &str,
    body: &Value,
) -> Option<Response> {
    if path == RULE_GROUP && *method == Method::PUT {
        fixture.rule_group = body.clone();
        return Some(response(StatusCode::OK, json!({})));
    }
    if path == POLICIES && [Method::PUT, Method::DELETE].contains(method) {
        fixture.routing_policy = if *method == Method::PUT {
            body.clone()
        } else {
            json!({"receiver":"default"})
        };
        return Some(response(StatusCode::OK, json!({})));
    }
    None
}

fn handle_assistant_mutation(
    method: &Method,
    path: &str,
    body: &Value,
    headers: &HeaderMap,
) -> Option<Response> {
    if !path.ends_with("/a2a/agents/grafana_assistant_api") || *method != Method::POST {
        return None;
    }
    if headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        != Some("text/event-stream")
    {
        return Some(response(StatusCode::BAD_REQUEST, json!({})));
    }
    Some(
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            assistant_sse(body),
        )
            .into_response(),
    )
}

fn handle_incident_mutation(path: &str, body: &Value) -> Option<Response> {
    incident_rpc(path, body).map(|result| response(StatusCode::OK, result))
}

fn handle_plugin_mutation(method: &Method, path: &str) -> Option<Response> {
    if path == "/api/plugins/fixture-plugin/install" && *method == Method::POST {
        return Some(response(StatusCode::OK, json!({})));
    }
    let plugin_resources = [
        "/api/plugins/grafana-agento11y-app/resources/query/conversations/search",
        "/api/plugins/grafana-asserts-app/resources/asserts/api-server/v1/assertions/llm-summary",
    ];
    plugin_resources
        .contains(&path)
        .then(|| response(StatusCode::OK, json!({"items":[]})))
}

fn handle_pyroscope_mutation(path: &str) -> Option<Response> {
    let prefix = "/api/datasources/proxy/uid/pyro/querier.v1.QuerierService/";
    if !path.starts_with(prefix) {
        return None;
    }
    let value = if path.ends_with("/ProfileTypes") {
        json!({"profileTypes":[{"name":"process_cpu","sampleType":"cpu","sampleUnit":"nanoseconds","periodType":"cpu","periodUnit":"nanoseconds"}]})
    } else {
        json!({"names":["fixture"]})
    };
    Some(response(StatusCode::OK, value))
}

fn handle_notebook_search(method: &Method, path: &str) -> Option<Response> {
    let notebooks = "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/notebooks";
    if path == format!("{notebooks}/search") && *method == Method::POST {
        return Some(response(
            StatusCode::OK,
            json!({"items":[{"resource":{"name":"nb"},"fields":{"title":"Notebook","tags":[]}}]}),
        ));
    }
    None
}

fn handle_notebook_create(method: &Method, path: &str, body: &Value) -> Option<Response> {
    let notebooks = "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/notebooks";
    if path != notebooks || *method != Method::POST {
        return None;
    }
    let mut created = body.clone();
    created["metadata"] = json!({"name":"nb","namespace":NAMESPACE,"resourceVersion":"7"});
    Some(response(StatusCode::CREATED, created))
}

fn handle_notebook_update(method: &Method, path: &str, body: &Value) -> Option<Response> {
    let notebooks = "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/notebooks";
    if path != format!("{notebooks}/nb") {
        return None;
    }
    match *method {
        Method::PUT => {
            let mut updated = body.clone();
            updated["metadata"]["resourceVersion"] = json!("8");
            Some(response(StatusCode::OK, updated))
        }
        Method::DELETE => Some(response(StatusCode::OK, json!({"status":"Success"}))),
        _ => None,
    }
}

fn handle_notebook_mutation(method: &Method, path: &str, body: &Value) -> Option<Response> {
    handle_notebook_search(method, path)
        .or_else(|| handle_notebook_create(method, path, body))
        .or_else(|| handle_notebook_update(method, path, body))
}

fn handle_tempo_mutation(method: &Method, path: &str, body: &Value) -> Option<Response> {
    if path == "/api/datasources/proxy/uid/tempo/api/v2/traces/diff" && *method == Method::POST {
        return Some(response(
            StatusCode::OK,
            json!({"format":body["format"],"summary":{}}),
        ));
    }
    None
}

fn handle_query_mutation(
    method: &Method,
    path: &str,
    body: &Value,
    headers: &HeaderMap,
) -> Option<Response> {
    (path == "/api/ds/query" && *method == Method::POST).then(|| query_result(body, headers))
}

fn handle_snapshot_mutation(method: &Method, path: &str) -> Option<Response> {
    if path == "/api/snapshots" && *method == Method::POST {
        return Some(response(
            StatusCode::OK,
            json!({
                "key":"snap","id":4,"deleteKey":PROVIDER_KEY,"url":"/dashboard/snapshot/snap"
            }),
        ));
    }
    None
}

fn create_native_dashboard(body: &Value) -> Response {
    if body["metadata"]["name"] == "cpu" {
        return response(StatusCode::CONFLICT, json!({}));
    }
    let mut created = body.clone();
    let name = created["metadata"]["name"]
        .as_str()
        .unwrap_or("generated")
        .to_owned();
    created["metadata"]["name"] = json!(name);
    created["metadata"]["generation"] = json!(1);
    created["metadata"]["resourceVersion"] = json!("124");
    response(StatusCode::CREATED, created)
}

fn update_native_dashboard(body: &Value) -> Response {
    if body["metadata"]["resourceVersion"] != "123" || body["spec"]["title"] == "conflict" {
        return response(StatusCode::CONFLICT, json!({}));
    }
    let mut updated = body.clone();
    updated["metadata"]["generation"] = json!(5);
    updated["metadata"]["resourceVersion"] = json!("125");
    response(StatusCode::OK, updated)
}

fn handle_native_dashboard_mutation(
    fixture: &FixtureState,
    method: &Method,
    path: &str,
    body: &Value,
) -> Option<Response> {
    let root = "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/dashboards";
    if !fixture.native || !path.starts_with(root) {
        return None;
    }
    if *method == Method::POST && path == root {
        return Some(create_native_dashboard(body));
    }
    if *method != Method::PUT || path != format!("{root}/cpu") {
        return Some(response(StatusCode::NOT_FOUND, json!({})));
    }
    Some(update_native_dashboard(body))
}

fn create_datasource(body: &Value) -> Response {
    response(
        StatusCode::OK,
        json!({
            "id":8,"name":body["name"],
            "datasource":{"uid":"created","secureJsonData":{"secret":PROVIDER_KEY}}
        }),
    )
}

fn update_datasource(body: &Value) -> Response {
    if body["version"] != 4
        || body.get("secureJsonData").is_some()
        || body.get("secureJsonFields").is_some()
    {
        return response(StatusCode::BAD_REQUEST, json!({}));
    }
    response(
        StatusCode::OK,
        json!({"datasource":{
            "uid":"prom","name":body["name"],"secureJsonData":{"secret":PROVIDER_KEY}
        }}),
    )
}

fn handle_datasource_mutation(method: &Method, path: &str, body: &Value) -> Option<Response> {
    if path == "/api/datasources" && *method == Method::POST {
        return Some(create_datasource(body));
    }
    if path == "/api/datasources/uid/prom" && *method == Method::PUT {
        return Some(update_datasource(body));
    }
    None
}

fn handle_access_control_mutation(path: &str) -> Option<Response> {
    let role_search = [
        "/api/access-control/users/roles/search",
        "/api/access-control/teams/roles/search",
    ];
    role_search
        .contains(&path)
        .then(|| response(StatusCode::OK, json!({"2":[{"uid":"role"}]})))
}

fn handle_contact_point_mutation(method: &Method, path: &str) -> Option<Response> {
    if path == "/api/v1/provisioning/contact-points/receiver"
        && [Method::PUT, Method::DELETE].contains(method)
    {
        return Some(response(StatusCode::OK, json!({"uid":"receiver"})));
    }
    None
}

fn handle_mute_timing_mutation(method: &Method, path: &str) -> Option<Response> {
    if path.starts_with("/api/v1/provisioning/mute-timings")
        && [Method::POST, Method::PUT, Method::DELETE].contains(method)
    {
        return Some(response(StatusCode::OK, json!({})));
    }
    None
}

fn handle_provisioning_contact_point(
    method: &Method,
    path: &str,
    body: &Value,
    headers: &HeaderMap,
) -> Option<Response> {
    if path != "/api/v1/provisioning/contact-points" || *method != Method::POST {
        return None;
    }
    let provenance_disabled = headers
        .get("X-Disable-Provenance")
        .and_then(|value| value.to_str().ok())
        == Some("true");
    if !provenance_disabled {
        return Some(response(StatusCode::BAD_REQUEST, json!({})));
    }
    Some(response(
        StatusCode::OK,
        json!({
            "uid":"receiver","name":body["name"],"type":body["type"],"settings":body["settings"]
        }),
    ))
}

fn handle_provisioning_alert_rule(
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Option<Response> {
    let alert_rule_paths = [
        "/api/v1/provisioning/alert-rules",
        "/api/v1/provisioning/alert-rules/rule",
    ];
    if !alert_rule_paths.contains(&path) {
        return None;
    }
    let writes = [Method::POST, Method::PUT].contains(method);
    let provenance_disabled = headers
        .get("X-Disable-Provenance")
        .and_then(|value| value.to_str().ok())
        == Some("true");
    if writes && !provenance_disabled {
        return Some(response(StatusCode::BAD_REQUEST, json!({})));
    }
    Some(response(StatusCode::OK, json!({"uid":RULE})))
}

fn handle_provisioning_mutation(
    method: &Method,
    path: &str,
    body: &Value,
    headers: &HeaderMap,
) -> Option<Response> {
    handle_contact_point_mutation(method, path)
        .or_else(|| handle_mute_timing_mutation(method, path))
        .or_else(|| handle_provisioning_contact_point(method, path, body, headers))
        .or_else(|| handle_provisioning_alert_rule(method, path, headers))
}

fn handle_silence_mutation(path: &str) -> Option<Response> {
    let silence_paths = [
        "/api/alertmanager/grafana/api/v2/silences",
        "/api/alertmanager/grafana/api/v2/silence/silence",
    ];
    silence_paths
        .contains(&path)
        .then(|| response(StatusCode::OK, json!({"silenceID":"silence"})))
}

fn handle_classic_dashboard_mutation(path: &str, body: &Value) -> Option<Response> {
    let classic_paths = [
        "/api/dashboards/db",
        "/api/folders",
        "/api/annotations",
        "/api/annotations/12",
        "/api/snapshots/snap",
    ];
    classic_paths
        .contains(&path)
        .then(|| response(StatusCode::OK, json!({"request":body})))
}

fn handle_dashboard_mutation(
    fixture: &FixtureState,
    method: &Method,
    path: &str,
    body: &Value,
) -> Option<Response> {
    handle_native_dashboard_mutation(fixture, method, path, body)
        .or_else(|| handle_classic_dashboard_mutation(path, body))
}

fn handle_alerting_mutation(
    method: &Method,
    path: &str,
    body: &Value,
    headers: &HeaderMap,
) -> Option<Response> {
    handle_provisioning_mutation(method, path, body, headers)
        .or_else(|| handle_silence_mutation(path))
}

fn handle_mutation(
    fixture: &mut FixtureState,
    method: &Method,
    path: &str,
    body: &Value,
    headers: &HeaderMap,
) -> Response {
    handle_policy_mutation(fixture, method, path, body)
        .or_else(|| handle_assistant_mutation(method, path, body, headers))
        .or_else(|| handle_incident_mutation(path, body))
        .or_else(|| handle_plugin_mutation(method, path))
        .or_else(|| handle_pyroscope_mutation(path))
        .or_else(|| handle_notebook_mutation(method, path, body))
        .or_else(|| handle_tempo_mutation(method, path, body))
        .or_else(|| handle_query_mutation(method, path, body, headers))
        .or_else(|| handle_snapshot_mutation(method, path))
        .or_else(|| handle_dashboard_mutation(fixture, method, path, body))
        .or_else(|| handle_datasource_mutation(method, path, body))
        .or_else(|| handle_access_control_mutation(path))
        .or_else(|| handle_alerting_mutation(method, path, body, headers))
        .or_else(|| notification_mutation(method, path, body))
        .unwrap_or_else(|| response(StatusCode::NOT_FOUND, json!({})))
}

#[derive(Clone)]
struct HttpState(Arc<Mutex<FixtureState>>);
fn is_telemetry_path(path: &str) -> bool {
    ["/v1/traces", "/v1/logs", "/v1/metrics"].contains(&path)
}

fn collector_authorized(method: &Method, headers: &HeaderMap) -> bool {
    *method == Method::POST
        && headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            == Some(COLLECTOR_KEY)
}

fn record_telemetry(shared: &Arc<Mutex<FixtureState>>, path: &str, body: &Bytes) -> Response {
    shared.lock().unwrap().telemetry.push(CollectorEnvelope {
        path: path.to_owned(),
        body: body.to_vec(),
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/x-protobuf")],
        Bytes::new(),
    )
        .into_response()
}

fn handle_telemetry_ingress(
    shared: &Arc<Mutex<FixtureState>>,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    body: &Bytes,
) -> Option<Response> {
    if !is_telemetry_path(path) {
        return None;
    }
    if !collector_authorized(method, headers) {
        return Some(response(StatusCode::UNAUTHORIZED, json!({})));
    }
    Some(record_telemetry(shared, path, body))
}

fn handle_internal_owner_path(path: &str) -> Option<Response> {
    path.starts_with("/internal/")
        .then(|| response(StatusCode::SERVICE_UNAVAILABLE, json!({"unavailable":true})))
}

fn oncall_authorized(fixture: &FixtureState, headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some(PROVIDER_KEY)
        && headers
            .get("X-Grafana-URL")
            .and_then(|value| value.to_str().ok())
            == Some(fixture.base.as_str())
}

fn record_oncall_request(fixture: &mut FixtureState, method: &Method, uri: &Uri) {
    fixture.requests.push(Captured {
        method: method.to_string(),
        path: uri.to_string(),
        body: Value::Null,
    });
}

fn handle_oncall_authorized(
    fixture: &mut FixtureState,
    method: &Method,
    path: &str,
    uri: &Uri,
) -> Response {
    if *method == Method::POST && path == "/oncall/api/v1/alert_groups/a/acknowledge" {
        record_oncall_request(fixture, method, uri);
        return response(StatusCode::OK, json!({}));
    }
    if *method == Method::GET {
        record_oncall_request(fixture, method, uri);
        return oncall_get(path).map_or_else(
            || response(StatusCode::NOT_FOUND, json!({})),
            |value| response(StatusCode::OK, value),
        );
    }
    response(StatusCode::NOT_FOUND, json!({}))
}

fn handle_oncall_ingress(
    shared: &Arc<Mutex<FixtureState>>,
    method: &Method,
    path: &str,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<Response> {
    if !path.starts_with("/oncall/api/v1/") {
        return None;
    }
    let mut fixture = shared.lock().unwrap();
    if !oncall_authorized(&fixture, headers) {
        return Some(response(StatusCode::UNAUTHORIZED, json!({})));
    }
    Some(handle_oncall_authorized(&mut fixture, method, path, uri))
}

fn provider_authorized(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some("Bearer fixture-grafana-token")
}

fn provider_payload(body: &Bytes) -> Value {
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body).unwrap_or(Value::Null)
    }
}

fn record_provider_request(
    fixture: &mut FixtureState,
    method: &Method,
    uri: &Uri,
    payload: &Value,
) {
    fixture.requests.push(Captured {
        method: method.to_string(),
        path: uri.to_string(),
        body: payload.clone(),
    });
}

fn handle_provider_request(
    fixture: &mut FixtureState,
    method: &Method,
    path: &str,
    payload: &Value,
    headers: &HeaderMap,
) -> Response {
    if path == "/api/datasources/uid/telemetry-error" && *method == Method::GET {
        return response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message":"synthetic-private-upstream-error"}),
        );
    }
    if path == "/render/d-solo/cpu" || path == "/render/notebooks/nb/render" {
        return png_pdf(path == "/render/notebooks/nb/render");
    }
    if *method == Method::GET {
        return get_route(fixture, path).map_or_else(
            || response(StatusCode::NOT_FOUND, json!({})),
            |value| response(StatusCode::OK, value),
        );
    }
    handle_mutation(fixture, method, path, payload, headers)
}

async fn http_handler(
    State(HttpState(shared)): State<HttpState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    if let Some(result) = handle_telemetry_ingress(&shared, &method, path, &headers, &body) {
        return result;
    }
    if let Some(result) = handle_internal_owner_path(path) {
        return result;
    }
    if let Some(result) = handle_oncall_ingress(&shared, &method, path, &uri, &headers) {
        return result;
    }
    if !provider_authorized(&headers) {
        return response(StatusCode::UNAUTHORIZED, json!({}));
    }
    let payload = provider_payload(&body);
    let mut fixture = shared.lock().unwrap();
    record_provider_request(&mut fixture, &method, &uri, &payload);
    handle_provider_request(&mut fixture, &method, path, &payload, &headers)
}
struct FixtureHttp {
    url: String,
    state: Arc<Mutex<FixtureState>>,
    task: JoinHandle<()>,
}
impl Drop for FixtureHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl FixtureHttp {
    async fn start(options: ProviderFixtureOptions) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(FixtureState::new(options)));
        state.lock().unwrap().base = url.clone();
        let router = Router::new()
            .fallback(any(http_handler))
            .with_state(HttpState(Arc::clone(&state)));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, state, task }
    }
    fn requests(&self) -> Vec<Captured> {
        self.state.lock().unwrap().requests.clone()
    }
}

struct ChildProcess(Child);
impl Drop for ChildProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn free_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
#[derive(Clone, Copy)]
enum FixturePolicy {
    CoreReadOnly,
    AllTools,
}

async fn fixture_policy_database(path: &std::path::Path) -> SqlitePool {
    let db = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true),
    )
    .await
    .unwrap();
    sqlx::raw_sql("CREATE TABLE schema_version(version INTEGER PRIMARY KEY); INSERT INTO schema_version VALUES(2);")
        .execute(&db).await.unwrap();
    sqlx::raw_sql(include_str!("../src/policy_schema_sqlite.sql"))
        .execute(&db)
        .await
        .unwrap();
    db
}

fn fixture_policy(mode: FixturePolicy) -> briareus_grafana_policy::Policy {
    use briareus_grafana_policy::{Policy, categories};
    let mut policy = Policy::core_read_only();
    if matches!(mode, FixturePolicy::AllTools) {
        policy.enabled_categories = categories().iter().map(|cat| cat.to_string()).collect();
        policy.default_write_permission = briareus_grafana_policy::WritePermission::Allow;
    }
    policy.normalized().unwrap()
}

async fn prepare_policy(path: &std::path::Path, mode: FixturePolicy) {
    let db = fixture_policy_database(path).await;
    let policy = fixture_policy(mode);
    sqlx::query("INSERT INTO tool_policy(id,revision,policy_json) VALUES(1,?1,?2)")
        .bind(policy.revision)
        .bind(serde_json::to_string(&policy).unwrap())
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
}
#[derive(Clone, Copy)]
struct RuntimeOptions {
    policy: FixturePolicy,
    provider: ProviderFixtureOptions,
    telemetry: bool,
}

impl RuntimeOptions {
    const CORE_READ_ONLY: Self = Self {
        policy: FixturePolicy::CoreReadOnly,
        provider: ProviderFixtureOptions::CLASSIC,
        telemetry: false,
    };
    const ALL_TOOLS: Self = Self {
        policy: FixturePolicy::AllTools,
        ..Self::CORE_READ_ONLY
    };
}

async fn start_fixture_owner(provider_url: &str) -> owner_pg::PgTestFixture {
    owner_pg::PgTestFixture::start(
        ProviderHand::Grafana,
        Some(owner_pg::Account {
            id: owner_pg::ACCOUNT_ID,
            alias: "fixture",
            base_url: provider_url,
            credential: PROVIDER_KEY,
        }),
    )
    .await
}

fn grafana_process_command(
    owner: &owner_pg::PgTestFixture,
    policy: &std::path::Path,
    port: u16,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-grafana"));
    command
        .env_clear()
        .envs(owner.envs())
        .env("GRAFANA_DATABASE_BACKEND", "sqlite")
        .env("GRAFANA_SQLITE_PATH", policy)
        .env("BRIAREUS_SERVICE_TOKEN", PANEL_KEY)
        .env("PORT", port.to_string())
        .env("BIND_HOST", "127.0.0.1")
        .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*")
        .env("RUST_MCP_DISCOVERY_ENABLED", "false");
    command
}

fn configure_fixture_telemetry(command: &mut Command, endpoint: Option<&str>) {
    command
        .env("OTEL_ENDPOINT", endpoint.unwrap_or(""))
        .env(
            "OTEL_BEARER_TOKEN",
            endpoint.map_or("", |_| "fixture-otel-token"),
        )
        .env("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000")
        .env("OTEL_SERVICE_NAME", "briareus-grafana-fixture")
        .env("OTEL_NAMESPACE", "briareus")
        .env("DEPLOYMENT_ENVIRONMENT", "test");
}

fn spawn_grafana(
    owner: &owner_pg::PgTestFixture,
    policy: &std::path::Path,
    port: u16,
    log: std::fs::File,
    telemetry_endpoint: Option<&str>,
) -> ChildProcess {
    let mut command = grafana_process_command(owner, policy, port);
    configure_fixture_telemetry(&mut command, telemetry_endpoint);
    ChildProcess(
        command
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap(),
    )
}

fn readiness_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap()
}

async fn fixture_healthy(client: &reqwest::Client, url: &str) -> bool {
    client
        .get(format!("{url}/health"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

async fn await_grafana_ready(child: &mut ChildProcess, url: &str) {
    let client = readiness_client();
    let deadline = Instant::now() + Duration::from_secs(14);
    loop {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "Grafana status read failed"
        );
        if fixture_healthy(&client, url).await {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Grafana fixture readiness failed"
        );
        sleep(Duration::from_millis(60)).await;
    }
}

struct TestRuntime {
    _dir: tempfile::TempDir,
    provider: FixtureHttp,
    _child: ChildProcess,
    _owner: owner_pg::PgTestFixture,
    url: String,
}
impl TestRuntime {
    async fn start(options: RuntimeOptions) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let policy = dir.path().join("grafana-policy.sqlite");
        prepare_policy(&policy, options.policy).await;
        let provider = FixtureHttp::start(options.provider).await;
        let owner = start_fixture_owner(&provider.url).await;
        let port = free_port();
        let log = std::fs::File::create(dir.path().join("grafana.log")).unwrap();
        let endpoint = options.telemetry.then_some(provider.url.as_str());
        let mut child = spawn_grafana(&owner, &policy, port, log, endpoint);
        let url = format!("http://127.0.0.1:{port}");
        await_grafana_ready(&mut child, &url).await;
        Self {
            _dir: dir,
            provider,
            _child: child,
            _owner: owner,
            url,
        }
    }
    fn mcp(&self) -> String {
        format!("{}/mcp", self.url)
    }
}
fn sse_json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .find_map(|s| serde_json::from_str(s).ok())
            .expect("MCP response frame")
    })
}
fn client_capabilities(ui_extension: bool) -> Value {
    let mut capabilities = json!({});
    if ui_extension {
        capabilities["extensions"] = json!({"io.modelcontextprotocol/ui":{}});
    }
    capabilities
}

fn negotiated_protocol(initialized: &Value) -> String {
    assert_eq!(initialized["result"]["serverInfo"]["name"], "grafana");
    initialized["result"]["protocolVersion"]
        .as_str()
        .expect("negotiated MCP protocol version")
        .to_owned()
}

fn inline_request_headers(
    request: reqwest::RequestBuilder,
    method: &str,
    params: &Value,
) -> reqwest::RequestBuilder {
    let request = request.header("Mcp-Method", method);
    match method {
        "tools/call" => request.header("Mcp-Name", params["name"].as_str().unwrap()),
        "resources/read" => request.header("Mcp-Name", params["uri"].as_str().unwrap()),
        _ => request,
    }
}

async fn checked_mcp_response(response: reqwest::Response, method: &str, id: u32) -> Value {
    let status = response.status();
    let body = response.text().await.unwrap();
    assert!(
        status.is_success(),
        "Grafana {method} HTTP {status}: {body}"
    );
    let value = sse_json(&body);
    assert_eq!(value["id"], id, "{method}: {value}");
    value
}

struct McpClient {
    http: reqwest::Client,
    url: String,
    session: Option<String>,
    request_id: u32,
    capabilities: Value,
    protocol_version: String,
}
impl McpClient {
    async fn connect(url: String, ui_extension: bool) -> Self {
        Self::connect_protocol(url, ui_extension, "2025-03-26").await
    }
    fn uninitialized(url: String, ui_extension: bool, protocol: &str) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(9))
            .build()
            .unwrap();
        Self {
            http,
            url,
            session: None,
            request_id: 2,
            capabilities: client_capabilities(ui_extension),
            protocol_version: protocol.to_owned(),
        }
    }

    async fn connect_protocol(url: String, ui_extension: bool, protocol: &str) -> Self {
        let mut client = Self::uninitialized(url, ui_extension, protocol);
        // 2026-07-28 uses per-request metadata and no initialize exchange.
        if protocol != "2026-07-28" {
            client.initialize().await;
        }
        client
    }

    fn initialize_request(&self) -> reqwest::RequestBuilder {
        self.http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":self.protocol_version,"capabilities":self.capabilities,
                    "clientInfo":{"name":"native-grafana-contract","version":"1"}}
            }))
    }

    async fn initialize(&mut self) {
        let response = self.initialize_request().send().await.unwrap();
        assert!(
            response.status().is_success(),
            "Grafana MCP initialization {}",
            response.status()
        );
        self.session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let initialized = sse_json(&response.text().await.unwrap());
        self.protocol_version = negotiated_protocol(&initialized);
    }

    fn request_metadata(&self) -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion":self.protocol_version,
            "io.modelcontextprotocol/clientInfo":{
                "name":"native-grafana-contract","version":"1"
            },
            "io.modelcontextprotocol/clientCapabilities":self.capabilities
        })
    }

    fn request_builder(&self, method: &str, params: &Value) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", &self.protocol_version);
        if self.protocol_version == "2026-07-28" {
            request = inline_request_headers(request, method, params);
        }
        if let Some(session) = self.session.as_deref() {
            request = request.header("Mcp-Session-Id", session);
        }
        request
    }

    async fn request(&mut self, method: &str, mut params: Value) -> Value {
        // Inline Streamable HTTP sessions require SEP-2575 client metadata
        // on every call; initialize-only declarations are insufficient.
        params
            .as_object_mut()
            .expect("MCP request params object")
            .insert("_meta".into(), self.request_metadata());
        let request = self.request_builder(method, &params);
        let id = self.request_id;
        self.request_id += 1;
        let response = request
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap();
        checked_mcp_response(response, method, id).await
    }
    async fn call(&mut self, name: &str, args: Value, expect_ok: bool) -> Value {
        let response = self
            .request(
                "tools/call",
                json!({"name":format!("grafana_{name}"),"arguments":args}),
            )
            .await;
        let okay = response["result"]["isError"] != true;
        assert_eq!(okay, expect_ok, "Grafana tool {name}: {response}");
        assert!(
            !response.to_string().contains(PROVIDER_KEY),
            "Grafana credential leaked for {name}"
        );
        response
    }
}
fn account(mut args: Value) -> Value {
    args.as_object_mut()
        .unwrap()
        .insert("account_id".into(), json!(owner_pg::ACCOUNT_ID));
    args
}
fn result(response: &Value) -> &Value {
    &response["result"]["structuredContent"]
}
fn captured_requests(f: &TestRuntime) -> Vec<Captured> {
    f.provider.requests()
}
fn non_get_count(f: &TestRuntime) -> usize {
    captured_requests(f)
        .iter()
        .filter(|r| r.method != "GET")
        .count()
}

fn advertised_tools(catalog: &Value) -> &[Value] {
    catalog["result"]["tools"].as_array().unwrap()
}

fn has_tool(tools: &[Value], name: &str) -> bool {
    tools.iter().any(|tool| tool["name"] == name)
}

fn assert_core_catalog(catalog: &Value) {
    let tools = advertised_tools(catalog);
    assert!(has_tool(tools, "get_help"));
    assert_eq!(
        tools.len(),
        36,
        "enabled modules publish all read and write methods"
    );
    assert!(has_tool(tools, "grafana_query_prometheus"));
    assert!(has_tool(tools, "grafana_list_datasources"));
    assert!(has_tool(tools, "grafana_create_folder"));
    assert!(!has_tool(tools, "grafana_query_loki_logs"));
}

async fn assert_restricted_calls(mcp: &mut McpClient, fixture: &TestRuntime) {
    let rejected = mcp
        .call(
            "create_folder",
            account(json!({"title":"disabled-write", "confirm":true})),
            false,
        )
        .await;
    assert!(rejected.to_string().contains("Control Panel"));
    let blocked_read = mcp.call("query_loki_logs", account(json!({})), false).await;
    assert!(blocked_read.to_string().contains("Control Panel"));
    assert_eq!(
        non_get_count(fixture),
        0,
        "denied write must not reach provider"
    );
}

#[tokio::test]
async fn restricted_tools_are_hidden_and_stale_calls_are_denied() {
    let fixture = TestRuntime::start(RuntimeOptions::CORE_READ_ONLY).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let catalog = mcp.request("tools/list", json!({})).await;
    assert_core_catalog(&catalog);
    assert_restricted_calls(&mut mcp, &fixture).await;
}

async fn fixture_policy_pool(fixture: &TestRuntime) -> SqlitePool {
    let database = fixture._dir.path().join("grafana-policy.sqlite");
    SqlitePool::connect_with(SqliteConnectOptions::new().filename(database))
        .await
        .unwrap()
}

async fn persist_fixture_policy(pool: &SqlitePool, policy: &briareus_grafana_policy::Policy) {
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(policy).unwrap())
        .bind(policy.revision)
        .execute(pool)
        .await
        .unwrap();
}

async fn hide_dashboard_module(pool: &SqlitePool, policy: &mut briareus_grafana_policy::Policy) {
    policy
        .enabled_categories
        .retain(|module| module != "Dashboard");
    policy.revision = 2;
    persist_fixture_policy(pool, policy).await;
}

fn assert_dashboard_visibility(catalog: &Value, visible: bool) {
    let tools = advertised_tools(catalog);
    assert_eq!(has_tool(tools, "grafana_get_dashboard_by_uid"), visible);
    assert_eq!(has_tool(tools, "grafana_update_dashboard"), visible);
}

async fn assert_dashboard_module_hidden(mcp: &mut McpClient, fixture: &TestRuntime) {
    let hidden = mcp.request("tools/list", json!({})).await;
    assert_dashboard_visibility(&hidden, false);
    assert!(has_tool(
        advertised_tools(&hidden),
        "grafana_query_prometheus"
    ));
    let stale = mcp
        .call("update_dashboard", account(json!({})), false)
        .await;
    assert!(stale.to_string().contains("Control Panel"));
    assert_eq!(non_get_count(fixture), 0);
}

async fn restore_dashboard_and_loki(
    pool: &SqlitePool,
    policy: &mut briareus_grafana_policy::Policy,
) {
    policy
        .enabled_categories
        .extend(["Dashboard".to_owned(), "Loki".to_owned()]);
    policy.revision = 3;
    persist_fixture_policy(pool, policy).await;
}

async fn assert_one_folder_grant(mcp: &mut McpClient, fixture: &TestRuntime) {
    mcp.call(
        "create_folder",
        account(json!({"title":"per-tool-fixture", "confirm":true})),
        true,
    )
    .await;
    assert_eq!(non_get_count(fixture), 1);
    mcp.call("update_dashboard", account(json!({})), false)
        .await;
    assert_eq!(
        non_get_count(fixture),
        1,
        "unrelated write unexpectedly reached Grafana"
    );
}

async fn grant_fixture_folder_write(
    pool: &SqlitePool,
    policy: &mut briareus_grafana_policy::Policy,
) {
    // One explicit operation grant is independent of the global deny mode.
    policy.write_permissions.insert(
        "grafana_create_folder".into(),
        briareus_grafana_policy::WritePermission::Allow,
    );
    policy.revision = 4;
    persist_fixture_policy(pool, policy).await;
}

#[tokio::test]
async fn module_switch_hides_its_read_and_write_tools_but_not_other_modules() {
    let fixture = TestRuntime::start(RuntimeOptions::CORE_READ_ONLY).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let initial = mcp.request("tools/list", json!({})).await;
    assert_eq!(advertised_tools(&initial).len(), 36);
    let pool = fixture_policy_pool(&fixture).await;
    let mut policy = briareus_grafana_policy::Policy::core_read_only();
    hide_dashboard_module(&pool, &mut policy).await;
    assert_dashboard_module_hidden(&mut mcp, &fixture).await;
    restore_dashboard_and_loki(&pool, &mut policy).await;
    let shown = mcp.request("tools/list", json!({})).await;
    assert_dashboard_visibility(&shown, true);
    assert!(has_tool(
        advertised_tools(&shown),
        "grafana_query_loki_logs"
    ));
    grant_fixture_folder_write(&pool, &mut policy).await;
    assert_one_folder_grant(&mut mcp, &fixture).await;
    pool.close().await;
}

fn fixture_ask_policy(inline: bool) -> briareus_grafana_policy::Policy {
    use briareus_grafana_policy::{Policy, WritePermission};
    let mut policy = Policy::core_read_only();
    policy.default_write_permission = WritePermission::Ask;
    if inline {
        policy.inline_approval_enabled = true;
        policy.inline_approval_minutes = 60;
    }
    policy.revision = 2;
    policy
}

async fn modern_client(fixture: &TestRuntime) -> McpClient {
    McpClient::connect_protocol(fixture.mcp(), false, "2026-07-28").await
}

fn has_approval_resource(resources: &Value) -> bool {
    resources["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["uri"] == "ui://grafana/approval.html")
}

async fn assert_inline_catalog_without_widget(mcp: &mut McpClient) {
    let catalog = mcp.request("tools/list", json!({})).await;
    let tools = advertised_tools(&catalog);
    assert_eq!(tools.len(), 36);
    assert!(!has_tool(tools, "grafana_finish_approval"));
    let resources = mcp.request("resources/list", json!({})).await;
    assert!(!has_approval_resource(&resources));
}

async fn assert_inline_read_without_approval(mcp: &mut McpClient) {
    let read = mcp
        .request(
            "tools/call",
            json!({
                "name":"grafana_search_dashboards",
                "arguments":account(json!({"query":""}))
            }),
        )
        .await;
    assert_ne!(read["result"]["isError"], true, "{read}");
}

fn folder_approval_call(title: &str) -> Value {
    json!({"name":"grafana_create_folder", "arguments":account(json!({"title":title,"confirm":true}))})
}

fn assert_inline_proposal(proposed: &Value) {
    assert_eq!(proposed["result"]["resultType"], "complete");
    let proposal = &proposed["result"]["structuredContent"]["result"];
    assert_eq!(proposal["status"], "approval_required");
    assert_eq!(proposal["approval_mode"], "inline");
    assert_eq!(proposal["approval_minutes"], 60);
    assert_eq!(proposal["policy_revision"], 2);
    assert_eq!(proposal["executed"], false);
    assert_eq!(proposal["server_grant"], false);
}

async fn assert_refreshed_inline_proposal(mcp: &mut McpClient, fixture: &TestRuntime) {
    let refreshed = mcp
        .request("tools/call", folder_approval_call("still-not-created"))
        .await;
    assert_eq!(
        refreshed["result"]["structuredContent"]["result"]["policy_revision"],
        3
    );
    assert_eq!(non_get_count(fixture), 0);
}

#[tokio::test]
async fn inline_write_only_requests_never_mutate_and_reads_need_no_approval() {
    let fixture = TestRuntime::start(RuntimeOptions::CORE_READ_ONLY).await;
    let pool = fixture_policy_pool(&fixture).await;
    let mut policy = fixture_ask_policy(true);
    persist_fixture_policy(&pool, &policy).await;
    // Without MCP Apps, Ask + Inline proposes an agent-level user turn.
    let mut mcp = modern_client(&fixture).await;
    assert_inline_catalog_without_widget(&mut mcp).await;
    assert_inline_read_without_approval(&mut mcp).await;
    let proposed = mcp
        .request("tools/call", folder_approval_call("not-created"))
        .await;
    assert_inline_proposal(&proposed);
    assert_eq!(non_get_count(&fixture), 0);
    policy.revision = 3; // Admin resets pending approvals.
    persist_fixture_policy(&pool, &policy).await;
    assert_refreshed_inline_proposal(&mut mcp, &fixture).await;
    pool.close().await;
}

async fn widget_client(fixture: &TestRuntime) -> McpClient {
    let mut mcp = modern_client(fixture).await;
    mcp.capabilities["extensions"] = json!({"io.modelcontextprotocol/ui":{}});
    mcp
}

async fn assert_widget_catalog(mcp: &mut McpClient) {
    let catalog = mcp.request("tools/list", json!({})).await;
    let tools = advertised_tools(&catalog);
    assert_eq!(tools.len(), 37, "{catalog}");
    let target = tools
        .iter()
        .find(|t| t["name"] == "grafana_create_folder")
        .unwrap();
    assert_eq!(
        target["_meta"]["ui"]["resourceUri"],
        "ui://grafana/approval.html"
    );
    let helper = tools
        .iter()
        .find(|t| t["name"] == "grafana_finish_approval")
        .unwrap();
    assert_eq!(helper["_meta"]["ui"]["visibility"], json!(["app"]));
    let resources = mcp.request("resources/list", json!({})).await;
    assert!(has_approval_resource(&resources));
}

fn assert_pending_widget(pending: &Value, fixture: &TestRuntime) {
    let proposal = &pending["result"]["structuredContent"]["result"];
    assert_eq!(proposal["status"], "approval_required");
    assert_eq!(proposal["executed"], false);
    assert_eq!(non_get_count(fixture), 0);
}

fn widget_nonce(pending: &Value) -> &str {
    pending["result"]["_meta"]["grafanaApproval"]["nonce"]
        .as_str()
        .unwrap()
}

async fn widget_decision(mcp: &mut McpClient, nonce: &str, decision: &str) -> Value {
    mcp.request(
        "tools/call",
        json!({
            "name":"grafana_finish_approval", "arguments":{"nonce":nonce,"decision":decision}
        }),
    )
    .await
}

async fn assert_approved_widget_once(mcp: &mut McpClient, fixture: &TestRuntime, nonce: &str) {
    let approved = widget_decision(mcp, nonce, "approve").await;
    assert_ne!(approved["result"]["isError"], true, "{approved}");
    assert_eq!(non_get_count(fixture), 1);
    let replay = widget_decision(mcp, nonce, "approve").await;
    assert_eq!(replay["result"]["isError"], true);
    assert_eq!(non_get_count(fixture), 1);
}

#[tokio::test]
async fn ask_inline_keeps_mcp_apps_one_operation_consent() {
    let fixture = TestRuntime::start(RuntimeOptions::CORE_READ_ONLY).await;
    let pool = fixture_policy_pool(&fixture).await;
    let policy = fixture_ask_policy(true);
    persist_fixture_policy(&pool, &policy).await;
    let mut mcp = widget_client(&fixture).await;
    assert_widget_catalog(&mut mcp).await;
    let pending = mcp
        .request("tools/call", folder_approval_call("inline-app-approved"))
        .await;
    assert_pending_widget(&pending, &fixture);
    assert_approved_widget_once(&mut mcp, &fixture, widget_nonce(&pending)).await;
    pool.close().await;
}

async fn assert_form_approval_catalog(mcp: &mut McpClient) {
    let list = mcp.request("tools/list", json!({})).await;
    let advertised = advertised_tools(&list);
    assert_eq!(advertised.len(), 36);
    assert!(has_tool(advertised, "grafana_update_dashboard"));
    assert!(!has_tool(advertised, "grafana_query_loki_logs"));
    assert!(!has_tool(advertised, "grafana_create_annotation"));
}

async fn assert_unsupported_approval(mcp: &mut McpClient, fixture: &TestRuntime, args: &Value) {
    // Without form elicitation the client gets a standard denial, not input_required.
    let unsupported = mcp
        .request(
            "tools/call",
            json!({"name":"grafana_create_folder","arguments":args}),
        )
        .await;
    assert_eq!(unsupported["result"]["isError"], true, "{unsupported}");
    assert!(unsupported.to_string().contains("does not advertise"));
    assert_eq!(non_get_count(fixture), 0);
}

async fn request_form_approval(mcp: &mut McpClient, fixture: &TestRuntime, args: &Value) -> String {
    // Declared MCP forms use the native 2026 input_required / retry path.
    mcp.capabilities["elicitation"] = json!({"form":{}});
    let pending = mcp
        .request(
            "tools/call",
            json!({"name":"grafana_create_folder","arguments":args}),
        )
        .await;
    assert_eq!(
        pending["result"]["resultType"], "input_required",
        "{pending}"
    );
    let nonce = pending["result"]["requestState"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(non_get_count(fixture), 0);
    nonce
}

async fn accept_form_approval(mcp: &mut McpClient, args: &Value, nonce: &str) -> Value {
    mcp.request(
        "tools/call",
        json!({
            "name":"grafana_create_folder", "arguments": args, "requestState":nonce,
            "inputResponses":{"approval":{"action":"accept","content":{"approved":true}}}
        }),
    )
    .await
}

async fn assert_form_approval_once(
    mcp: &mut McpClient,
    fixture: &TestRuntime,
    args: &Value,
    nonce: &str,
) {
    let approved = accept_form_approval(mcp, args, nonce).await;
    assert_ne!(approved["result"]["isError"], true, "{approved}");
    assert_eq!(non_get_count(fixture), 1);
    let replay = accept_form_approval(mcp, args, nonce).await;
    assert_eq!(replay["result"]["isError"], true);
    assert_eq!(
        non_get_count(fixture),
        1,
        "replayed consent reached Grafana provider"
    );
}

#[tokio::test]
async fn opted_in_approval_only_publishes_selected_dashboard_writes_and_binds_retry() {
    let fixture = TestRuntime::start(RuntimeOptions::CORE_READ_ONLY).await;
    let pool = fixture_policy_pool(&fixture).await;
    persist_fixture_policy(&pool, &fixture_ask_policy(false)).await;
    pool.close().await;
    let mut mcp = modern_client(&fixture).await;
    assert_form_approval_catalog(&mut mcp).await;
    let args = account(json!({"title":"approved-synthetic", "confirm":true}));
    assert_unsupported_approval(&mut mcp, &fixture, &args).await;
    let nonce = request_form_approval(&mut mcp, &fixture, &args).await;
    assert_form_approval_once(&mut mcp, &fixture, &args, &nonce).await;
}

async fn assert_widget_html(mcp: &mut McpClient) {
    let html = mcp
        .request(
            "resources/read",
            json!({"uri":"ui://grafana/approval.html"}),
        )
        .await;
    assert!(
        html["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Разрешить один раз")
    );
}

fn assert_private_widget_challenge(pending: &Value, nonce: &str) {
    // The nonce and safe target preview are widget-only metadata.
    let preview = pending["result"]["_meta"]["grafanaApproval"]["preview"]
        .as_array()
        .unwrap();
    assert!(
        preview
            .iter()
            .any(|field| field["label"] == "Название" && field["value"] == "approved-synthetic")
    );
    assert!(!pending["result"]["content"].to_string().contains(nonce));
    assert!(
        !pending["result"]["structuredContent"]
            .to_string()
            .contains(nonce)
    );
}

async fn assert_invalid_widget_approvals(mcp: &mut McpClient, fixture: &TestRuntime, nonce: &str) {
    let mut no_app = modern_client(fixture).await;
    let no_app_approval = widget_decision(&mut no_app, nonce, "approve").await;
    assert_eq!(no_app_approval["result"]["isError"], true);
    assert_eq!(non_get_count(fixture), 0);
    let bad = widget_decision(mcp, "grafana_missing", "approve").await;
    assert_eq!(bad["result"]["isError"], true);
}

async fn assert_widget_cancellation(mcp: &mut McpClient, fixture: &TestRuntime) {
    let cancelled = mcp
        .request("tools/call", folder_approval_call("cancelled-synthetic"))
        .await;
    let nonce = widget_nonce(&cancelled);
    let decline = widget_decision(mcp, nonce, "decline").await;
    assert_eq!(
        decline["result"]["structuredContent"]["status"],
        "cancelled"
    );
    assert_eq!(non_get_count(fixture), 1);
    let no_replay = widget_decision(mcp, nonce, "approve").await;
    assert_eq!(no_replay["result"]["isError"], true);
}

async fn assert_stale_widget_approval(
    mcp: &mut McpClient,
    fixture: &TestRuntime,
    pool: &SqlitePool,
    policy: &mut briareus_grafana_policy::Policy,
) {
    let pending = mcp
        .request("tools/call", folder_approval_call("stale-synthetic"))
        .await;
    let nonce = widget_nonce(&pending);
    policy.revision = 3;
    persist_fixture_policy(pool, policy).await;
    let stale = widget_decision(mcp, nonce, "approve").await;
    assert_eq!(stale["result"]["isError"], true);
    assert_eq!(non_get_count(fixture), 1, "stale approval reached Grafana");
}

async fn assert_widget_challenge_lifecycle(mcp: &mut McpClient, fixture: &TestRuntime) {
    let pending = mcp
        .request("tools/call", folder_approval_call("approved-synthetic"))
        .await;
    assert_pending_widget(&pending, fixture);
    let nonce = widget_nonce(&pending);
    assert_private_widget_challenge(&pending, nonce);
    assert_invalid_widget_approvals(mcp, fixture, nonce).await;
    assert_approved_widget_once(mcp, fixture, nonce).await;
    assert_widget_cancellation(mcp, fixture).await;
}

#[tokio::test]
async fn mcp_app_approval_requires_a_real_one_use_widget_challenge() {
    let fixture = TestRuntime::start(RuntimeOptions::CORE_READ_ONLY).await;
    let pool = fixture_policy_pool(&fixture).await;
    let mut policy = fixture_ask_policy(false);
    persist_fixture_policy(&pool, &policy).await;
    let mut mcp = widget_client(&fixture).await;
    assert_widget_catalog(&mut mcp).await;
    assert_widget_html(&mut mcp).await;
    assert_widget_challenge_lifecycle(&mut mcp, &fixture).await;
    assert_stale_widget_approval(&mut mcp, &fixture, &pool, &mut policy).await;
    pool.close().await;
}

async fn assert_hidden_dashboard_write(mcp: &mut McpClient, fixture: &TestRuntime) {
    let hidden = mcp.request("tools/list", json!({})).await;
    assert_eq!(advertised_tools(&hidden).len(), 29);
    assert_dashboard_visibility(&hidden, false);
    let stale = mcp
        .call(
            "create_folder",
            account(json!({"title":"blocked", "confirm":true})),
            false,
        )
        .await;
    assert!(stale.to_string().contains("disabled"));
    assert_eq!(non_get_count(fixture), 0);
}

async fn enable_snapshot_with_exclusion(
    pool: &SqlitePool,
    policy: &mut briareus_grafana_policy::Policy,
) {
    policy.enabled_categories.push("Dashboard".into());
    policy.enabled_categories.push("Snapshot".into());
    policy.disabled_tools.push("grafana_create_snapshot".into());
    policy.revision += 1;
    persist_fixture_policy(pool, policy).await;
}

async fn assert_snapshot_visible_but_denied(mcp: &mut McpClient, fixture: &TestRuntime) {
    let resumed = mcp.request("tools/list", json!({})).await;
    let list = advertised_tools(&resumed);
    assert_eq!(list.len(), 40);
    assert!(has_tool(list, "grafana_get_snapshot"));
    assert!(has_tool(list, "grafana_create_snapshot"));
    // Tool-level execution exclusion never becomes a catalog exclusion.
    let rejected = mcp
        .call("create_snapshot", account(json!({"name":"blocked"})), false)
        .await;
    assert!(rejected.to_string().contains("disabled"));
    assert_eq!(non_get_count(fixture), 0);
}

#[tokio::test]
async fn module_switch_changes_read_and_write_visibility_without_changing_write_rights() {
    let fixture = TestRuntime::start(RuntimeOptions::CORE_READ_ONLY).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let before = mcp.request("tools/list", json!({})).await;
    assert_eq!(advertised_tools(&before).len(), 36);
    assert_dashboard_visibility(&before, true);
    let pool = fixture_policy_pool(&fixture).await;
    let mut policy = briareus_grafana_policy::Policy::core_read_only();
    hide_dashboard_module(&pool, &mut policy).await;
    assert_hidden_dashboard_write(&mut mcp, &fixture).await;
    enable_snapshot_with_exclusion(&pool, &mut policy).await;
    assert_snapshot_visible_but_denied(&mut mcp, &fixture).await;
    pool.close().await;
}

fn assert_full_tool_catalog(catalog: &Value) {
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 150);
    let registered: BTreeSet<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(registered.len(), 150);
    assert!(registered.contains("get_help"));
    assert!(registered.contains("grafana_get_datasource"));
    assert!(registered.contains("grafana_create_folder"));
}

#[tokio::test]
async fn grafana_synthetic_policy_and_mcp_wire_smoke() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let catalog = mcp.request("tools/list", json!({})).await;
    assert_full_tool_catalog(&catalog);
    let sources = mcp.call("sources", json!({}), true).await;
    assert_eq!(result(&sources)["result"]["count"], 1);
    let connected = mcp.call("connection", account(json!({})), true).await;
    assert_eq!(result(&connected)["result"]["provider"], "grafana");
    assert_eq!(result(&connected)["result"]["id"], owner_pg::ACCOUNT_ID);
    let query = mcp
        .call("get_datasource", account(json!({"uid":"prom"})), true)
        .await;
    assert_eq!(result(&query)["result"]["uid"], "prom");
    assert!(!query.to_string().contains(PROVIDER_KEY));
}

type ReadOwnerCase = (&'static str, Value);

fn read_case(name: &'static str, args: Value) -> ReadOwnerCase {
    (name, account(args))
}

fn dashboard_read_cases() -> Vec<ReadOwnerCase> {
    let mut cases = vec![("sources", json!({})), read_case("connection", json!({}))];
    cases.extend(dashboard_model_read_cases());
    cases.extend(annotation_snapshot_read_cases());
    cases
}

fn dashboard_model_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("search_dashboards", json!({})),
        read_case("search_folders", json!({})),
        read_case("get_dashboard_by_uid", json!({"uid":"cpu"})),
        read_case("get_dashboard_by_uid", json!({"uid":"cpu","version":3})),
        read_case("get_dashboard_summary", json!({"uid":"cpu"})),
        read_case("get_dashboard_panel_queries", json!({"uid":"cpu"})),
        read_case(
            "get_dashboard_property",
            json!({"uid":"cpu","jsonPath":"$.panels[0].title"}),
        ),
        read_case("list_dashboard_versions", json!({"uid":"cpu"})),
    ]
}

fn annotation_snapshot_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("get_annotations", json!({})),
        read_case("get_annotation_tags", json!({})),
        read_case("list_snapshots", json!({})),
        read_case("get_snapshot", json!({"key":"snap"})),
        read_case(
            "generate_deeplink",
            json!({"resourceType":"panel","dashboardUid":"cpu","panelId":1}),
        ),
    ]
}

fn datasource_read_cases() -> Vec<ReadOwnerCase> {
    let mut cases = vec![
        read_case("list_datasources", json!({})),
        read_case("get_datasource", json!({"uid":"prom"})),
        read_case("get_datasource", json!({"name":"Prometheus"})),
        read_case("check_datasources_health", json!({"uids":["prom"]})),
    ];
    cases.extend(prometheus_metadata_read_cases());
    cases.extend(loki_metadata_read_cases());
    cases
}

fn prometheus_metadata_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case(
            "list_prometheus_label_names",
            json!({"datasourceUid":"prom"}),
        ),
        read_case(
            "list_prometheus_label_values",
            json!({"datasourceUid":"prom","labelName":"job"}),
        ),
        read_case(
            "list_prometheus_metric_names",
            json!({"datasourceUid":"prom"}),
        ),
        read_case(
            "list_prometheus_metric_metadata",
            json!({"datasourceUid":"prom"}),
        ),
    ]
}

fn loki_metadata_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("list_loki_label_names", json!({"datasourceUid":"loki"})),
        read_case(
            "list_loki_label_values",
            json!({"datasourceUid":"loki","labelName":"app"}),
        ),
        read_case(
            "query_loki_stats",
            json!({"datasourceUid":"loki","logql":"{app=\"api\"}"}),
        ),
        read_case(
            "query_loki_patterns",
            json!({"datasourceUid":"loki","logql":"{app=\"api\"}"}),
        ),
    ]
}

fn tempo_window_args(mut args: Value) -> Value {
    args["datasourceUid"] = json!("tempo");
    args["start"] = json!("2026-12-01T00:00:00Z");
    args["end"] = json!("2026-12-01T01:00:00Z");
    args
}

fn tempo_window_read_case(name: &'static str, args: Value) -> ReadOwnerCase {
    read_case(name, tempo_window_args(args))
}

fn tempo_read_cases() -> Vec<ReadOwnerCase> {
    let mut cases = vec![
        tempo_window_read_case("search_tempo_traces", json!({"query":"{}"})),
        read_case(
            "get_tempo_trace",
            json!({"datasourceUid":"tempo","trace_id":"a".repeat(32)}),
        ),
        tempo_window_read_case("list_tempo_attribute_names", json!({"scope":"resource"})),
        tempo_window_read_case(
            "list_tempo_attribute_values",
            json!({"name":"resource.service.name"}),
        ),
        tempo_window_read_case("query_tempo_metrics", json!({"query":"{} | rate()"})),
    ];
    cases.extend(metric_log_read_cases());
    cases
}

fn metric_log_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case(
            "query_prometheus",
            json!({
                "datasourceUid":"prom","startTime":"2026-12-01T00:00:00Z",
                "endTime":"2026-12-01T01:00:00Z","expr":"up","stepSeconds":60
            }),
        ),
        read_case(
            "query_loki_logs",
            json!({"datasourceUid":"loki","logql":"{app=\"api\"}","limit":10}),
        ),
    ]
}

fn alerting_read_cases() -> Vec<ReadOwnerCase> {
    let mut cases = alert_rule_read_cases();
    cases.extend(alerting_routing_read_cases());
    cases.extend([
        read_case(
            "alerting_silences_read",
            json!({"operation":"list","rule_uid":"rule"}),
        ),
        read_case(
            "alerting_silences_read",
            json!({"operation":"get","silence_id":"silence"}),
        ),
    ]);
    cases
}

fn alert_rule_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("list_alert_rules", json!({})),
        read_case("alerting_rules_read", json!({"operation":"list"})),
        read_case(
            "alerting_rules_read",
            json!({"operation":"get","rule_uid":"rule"}),
        ),
        read_case(
            "alerting_rules_read",
            json!({"operation":"versions","rule_uid":"rule"}),
        ),
    ]
}

fn alerting_routing_read_cases() -> Vec<ReadOwnerCase> {
    [
        json!({"operation":"get_notification_policies"}),
        json!({"operation":"get_contact_points"}),
        json!({"operation":"get_contact_point","contact_point_title":"ops"}),
        json!({"operation":"get_time_intervals"}),
        json!({"operation":"get_time_interval","time_interval_name":"weekend"}),
    ]
    .into_iter()
    .map(|args| read_case("alerting_manage_routing", args))
    .collect()
}

fn admin_read_cases() -> Vec<ReadOwnerCase> {
    let mut cases = vec![
        read_case("list_teams", json!({})),
        read_case("list_users_by_org", json!({})),
        read_case("list_all_roles", json!({})),
        read_case("get_role_details", json!({"roleUID":"role"})),
        read_case("get_role_assignments", json!({"roleUID":"role"})),
        read_case("list_user_roles", json!({"userIds":[2]})),
        read_case("list_team_roles", json!({"teamIds":[1]})),
    ];
    cases.extend(admin_resource_read_cases());
    cases
}

fn admin_resource_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case(
            "get_resource_permissions",
            json!({"resource":"dashboards","resourceId":"cpu"}),
        ),
        read_case(
            "get_resource_description",
            json!({"resourceType":"dashboards"}),
        ),
        read_case("user_info", json!({})),
        read_case("get_plugin", json!({"pluginId":"prometheus"})),
        read_case("get_plugin", json!({"pluginId":"not-installed"})),
    ]
}

fn graphite_read_cases() -> Vec<ReadOwnerCase> {
    let graphite = account(json!({"datasourceUid":"graphite"}));
    vec![
        (
            "query_graphite",
            account(json!({"datasourceUid":"graphite","target":"cpu"})),
        ),
        (
            "query_graphite_density",
            account(json!({"datasourceUid":"graphite","target":"cpu"})),
        ),
        ("list_graphite_metrics", graphite.clone()),
        ("list_graphite_tags", graphite),
    ]
}

fn cloudwatch_read_cases() -> Vec<ReadOwnerCase> {
    let cloudwatch = account(json!({
        "datasourceUid":"cw","region":"us-east-1","namespace":"AWS/EC2",
        "metricName":"CPUUtilization","dimensionKey":"InstanceId","logGroupName":"logs"
    }));
    [
        "list_cloudwatch_namespaces",
        "list_cloudwatch_metrics",
        "list_cloudwatch_dimensions",
        "list_cloudwatch_dimension_values",
        "list_cloudwatch_log_groups",
        "list_cloudwatch_log_group_fields",
    ]
    .into_iter()
    .map(|tool| (tool, cloudwatch.clone()))
    .collect()
}

fn cloud_logging_read_cases() -> Vec<ReadOwnerCase> {
    let cloud_logging = account(json!({
        "datasourceUid":"gcl","projectId":"project","bucketId":"global/buckets/_Default"
    }));
    vec![
        ("list_cloud_logging_projects", cloud_logging.clone()),
        ("list_cloud_logging_buckets", cloud_logging.clone()),
        ("list_cloud_logging_views", cloud_logging),
    ]
}

fn profiling_read_cases() -> Vec<ReadOwnerCase> {
    let pyroscope = account(json!({"data_source_uid":"pyro"}));
    vec![
        ("list_pyroscope_label_names", pyroscope.clone()),
        (
            "list_pyroscope_label_values",
            account(json!({"data_source_uid":"pyro","name":"service_name"})),
        ),
        ("list_pyroscope_profile_types", pyroscope),
    ]
}

fn cloud_query_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case(
            "query_cloudwatch",
            json!({"datasourceUid":"cw","region":"us-east-1","namespace":"AWS/EC2","metricName":"CPUUtilization"}),
        ),
        read_case(
            "query_cloud_logging",
            json!({"datasourceUid":"gcl","projectId":"project","bucketId":"global/buckets/_Default"}),
        ),
        read_case(
            "query_pyroscope",
            json!({"data_source_uid":"pyro","profile_type":"process_cpu:cpu:nanoseconds:cpu:nanoseconds"}),
        ),
    ]
}

fn dbo11y_query_detail_cases() -> impl Iterator<Item = ReadOwnerCase> {
    [
        "samples",
        "explain_plan",
        "wait_events",
        "schema",
        "timeline",
    ]
    .into_iter()
    .map(|operation| {
        read_case(
            "get_dbo11y_query_detail",
            json!({"server_id":"db","query_id":"q","operation":operation}),
        )
    })
}

fn database_observability_read_cases() -> Vec<ReadOwnerCase> {
    let mut cases = dbo11y_instance_read_cases();
    cases.extend(dbo11y_query_detail_cases());
    cases.extend([
        read_case("list_dbo11y_recommendations", json!({})),
        read_case(
            "query_prometheus_histogram",
            json!({"datasourceUid":"prom","metric":"latency","percentile":95}),
        ),
        read_case("get_tempo_traceql_docs", json!({"topic":"metrics"})),
    ]);
    cases
}

fn dbo11y_instance_case(name: &'static str, mut args: Value) -> ReadOwnerCase {
    args["server_id"] = json!("db");
    args["query_id"] = json!("q");
    read_case(name, args)
}

fn dbo11y_instance_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("list_dbo11y_instances", json!({})),
        dbo11y_instance_case("get_dbo11y_instance", json!({})),
        dbo11y_instance_case(
            "get_dbo11y_instance_detail",
            json!({"operation":"sessions"}),
        ),
        dbo11y_instance_case(
            "get_dbo11y_instance_detail",
            json!({"operation":"wait_events"}),
        ),
        dbo11y_instance_case("list_dbo11y_top_queries", json!({})),
    ]
}

fn extended_provider_read_cases() -> Vec<ReadOwnerCase> {
    let mut cases = vec![
        read_case("list_notebooks", json!({})),
        read_case("search_notebooks", json!({"query":"Notebook"})),
        read_case("get_notebook_by_uid", json!({"uid":"nb"})),
        read_case("list_provisioning_repositories", json!({})),
        read_case(
            "validate_provisioning_file",
            json!({"repo":"repo","path":"folder/dashboard.json"}),
        ),
    ];
    cases.extend(azure_read_cases());
    cases.extend(trace_search_backend_read_cases());
    cases
}

fn trace_search_backend_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("search_xray_traces", json!({"datasourceUid":"xray"})),
        read_case(
            "get_xray_trace",
            json!({"datasourceUid":"xray","traceId":"1-5759e988-bd862e3fe1be46a994272793"}),
        ),
        read_case(
            "query_quickwit",
            json!({"datasourceUid":"qw","query":"severity:ERROR"}),
        ),
    ]
}

fn azure_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case(
            "query_azure_log_analytics",
            json!({"datasourceUid":"azure","query":"Logs | project Message","resources":["/subscriptions/sub/resourceGroups/rg/providers/Microsoft.OperationalInsights/workspaces/ws"]}),
        ),
        read_case(
            "query_azure_resource_graph",
            json!({"datasourceUid":"azure","query":"resources | project name"}),
        ),
        read_case(
            "query_azure_monitor_metrics",
            json!({"datasourceUid":"azure","resourceId":"/subscriptions/sub/resourceGroups/rg/providers/Microsoft.Compute/virtualMachines/vm","metricName":"CPU","aggregation":"Average","timeGrain":"PT1M"}),
        ),
    ]
}

fn read_owner_cases() -> Vec<ReadOwnerCase> {
    let mut cases = Vec::new();
    cases.extend(dashboard_read_cases());
    cases.extend(datasource_read_cases());
    cases.extend(tempo_read_cases());
    cases.extend(alerting_read_cases());
    cases.extend(admin_read_cases());
    cases.extend(graphite_read_cases());
    cases.extend(cloudwatch_read_cases());
    cases.extend(cloud_logging_read_cases());
    cases.extend(profiling_read_cases());
    cases.extend(cloud_query_cases());
    cases.extend(database_observability_read_cases());
    cases.extend(extended_provider_read_cases());
    cases
}

fn assert_read_owner_case_coverage(cases: &[ReadOwnerCase]) {
    let expected: BTreeSet<_> = cases.iter().map(|(name, _)| name.to_string()).collect();
    assert!(expected.contains("list_notebooks") && expected.contains("query_graphite_density"));
}

async fn execute_read_owner_cases(mcp: &mut McpClient, cases: &[ReadOwnerCase]) {
    for (name, args) in cases {
        let response = mcp.call(name, args.clone(), true).await;
        assert!(
            !response.to_string().contains(PROVIDER_KEY),
            "Grafana provider credential leaked through {name}"
        );
    }
}

fn assert_read_owner_provider_contracts(fixture: &TestRuntime) {
    let requests = captured_requests(fixture);
    for path in [
        "/api/datasources/uid/prom/resources/api/v1/label/job/values",
        "/api/datasources/proxy/uid/prom/api/v1/label/job/values",
        "/api/datasources/uid/loki/resources/label/app/values",
    ] {
        assert!(
            requests.iter().any(|request| request.path.contains(path)),
            "{path}"
        );
    }
    let posts: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == "/api/ds/query")
        .collect();
    assert_eq!(posts[1].body["queries"][0]["intervalMs"], 60000);
    assert_eq!(posts[1].body["queries"][0]["expr"], "up");
    assert_eq!(posts[2].body["queries"][0]["maxLines"], 10);
}

async fn exercise_provider_query_error(mcp: &mut McpClient) {
    mcp.call(
        "query_prometheus",
        account(json!({
            "datasourceUid":"prom",
            "startTime":"2026-12-01T00:00:00Z",
            "endTime":"2026-12-01T01:00:00Z",
            "expr":"fixture-error",
            "stepSeconds":60
        })),
        false,
    )
    .await;
}

async fn assert_invalid_dashboard_read_is_local(mcp: &mut McpClient, fixture: &TestRuntime) {
    let before = captured_requests(fixture).len();
    mcp.call(
        "get_dashboard_by_uid",
        account(json!({"uid":"../bad"})),
        false,
    )
    .await;
    assert_eq!(captured_requests(fixture).len(), before);
}

#[tokio::test]
async fn grafana_all_legacy_read_owners_preserve_provider_wire_contracts() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let cases = read_owner_cases();
    assert_read_owner_case_coverage(&cases);
    execute_read_owner_cases(&mut mcp, &cases).await;
    assert_read_owner_provider_contracts(&fixture);
    exercise_provider_query_error(&mut mcp).await;
    assert_invalid_dashboard_read_is_local(&mut mcp, &fixture).await;
}

type WriteOwnerCase = (&'static str, Value, &'static str, &'static str);

fn silence_payload() -> Value {
    let starts_at = (chrono::Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    let ends_at = (chrono::Utc::now() + chrono::Duration::minutes(70)).to_rfc3339();
    json!({
        "matchers":[{"name":"severity","value":"critical"}],
        "starts_at":starts_at,
        "ends_at":ends_at,
        "comment":"fixture maintenance"
    })
}

fn write_case(
    name: &'static str,
    args: Value,
    method: &'static str,
    path: &'static str,
) -> WriteOwnerCase {
    (name, account(args), method, path)
}

fn dashboard_save_case(args: Value) -> WriteOwnerCase {
    write_case("update_dashboard", args, "POST", "/api/dashboards/db")
}

fn dashboard_write_cases(classic: &Value) -> Vec<WriteOwnerCase> {
    let mut cases = vec![
        dashboard_save_case(json!({"folderUid":"ops","dashboard":classic})),
        dashboard_save_case(
            json!({"uid":"cpu","operations":[{"op":"replace","path":"$.panels[0].title","value":"Load"}]}),
        ),
        write_case(
            "create_folder",
            json!({"title":"Operations","parentUid":"ops"}),
            "POST",
            "/api/folders",
        ),
    ];
    cases.extend(snapshot_write_cases(classic));
    cases
}

fn snapshot_write_cases(classic: &Value) -> Vec<WriteOwnerCase> {
    vec![
        write_case(
            "create_snapshot",
            json!({"dashboard":classic}),
            "POST",
            "/api/snapshots",
        ),
        write_case(
            "delete_snapshot",
            json!({"key":"snap"}),
            "DELETE",
            "/api/snapshots/snap",
        ),
    ]
}

fn annotation_change_case(name: &'static str, args: Value, method: &'static str) -> WriteOwnerCase {
    write_case(name, args, method, "/api/annotations/12")
}

fn annotation_write_cases() -> Vec<WriteOwnerCase> {
    vec![
        write_case(
            "create_annotation",
            json!({"text":"deploy","dashboardUid":"cpu"}),
            "POST",
            "/api/annotations",
        ),
        annotation_change_case(
            "update_annotation",
            json!({"id":12,"text":"changed"}),
            "PATCH",
        ),
        annotation_change_case("delete_annotation", json!({"id":12}), "DELETE"),
    ]
}

fn alert_rule_write_args(rule: &Value, operation: &str) -> Value {
    let mut args = json!({"operation":operation,"title":rule["title"],
        "rule_group":rule["rule_group"],"folder_uid":rule["folder_uid"],
        "condition":rule["condition"],"data":rule["data"],
        "no_data_state":rule["no_data_state"],"exec_err_state":rule["exec_err_state"],
        "for":rule["for"],"org_id":1});
    if operation == "update" {
        args["rule_uid"] = json!("rule");
    }
    args
}

fn alert_rule_write_case(args: Value, method: &'static str, path: &'static str) -> WriteOwnerCase {
    write_case("alerting_rules_write", args, method, path)
}

fn alert_rule_write_cases(rule: &Value) -> Vec<WriteOwnerCase> {
    vec![
        alert_rule_write_case(
            alert_rule_write_args(rule, "create"),
            "POST",
            "/api/v1/provisioning/alert-rules",
        ),
        alert_rule_write_case(
            alert_rule_write_args(rule, "update"),
            "PUT",
            "/api/v1/provisioning/alert-rules/rule",
        ),
        alert_rule_write_case(
            json!({"operation":"delete","rule_uid":"rule"}),
            "DELETE",
            "/api/v1/provisioning/alert-rules/rule",
        ),
    ]
}

fn silence_write_args(silence: &Value, operation: &str) -> Value {
    let mut args = json!({"operation":operation,"matchers":silence["matchers"],
        "starts_at":silence["starts_at"],"ends_at":silence["ends_at"],
        "comment":silence["comment"]});
    if operation == "update" {
        args["silence_id"] = json!("silence");
    }
    args
}

fn routing_write_cases(silence: &Value) -> Vec<WriteOwnerCase> {
    let mut cases = vec![write_case(
        "alerting_routing_write",
        json!({"operation":"create_contact_point","name":"ops","type":"webhook","settings":{"url":PROVIDER_KEY}}),
        "POST",
        "/api/v1/provisioning/contact-points",
    )];
    cases.extend(silence_write_cases(silence));
    cases
}

fn silence_write_cases(silence: &Value) -> Vec<WriteOwnerCase> {
    let mut cases = ["create", "update"]
        .into_iter()
        .map(|operation| {
            write_case(
                "alerting_silences_write",
                silence_write_args(silence, operation),
                "POST",
                "/api/alertmanager/grafana/api/v2/silences",
            )
        })
        .collect::<Vec<_>>();
    cases.push(write_case(
        "alerting_silences_write",
        json!({"operation":"delete","silence_id":"silence"}),
        "DELETE",
        "/api/alertmanager/grafana/api/v2/silence/silence",
    ));
    cases
}

fn write_owner_cases(classic: &Value, rule: &Value, silence: &Value) -> Vec<WriteOwnerCase> {
    let mut cases = dashboard_write_cases(classic);
    cases.extend(annotation_write_cases());
    cases.extend(alert_rule_write_cases(rule));
    cases.extend(routing_write_cases(silence));
    cases
}

fn denied_rule_args(rule: &Value, condition: &str) -> Value {
    json!({"operation":"create","title":"CPU","rule_group":"ops",
        "folder_uid":"ops","condition":condition,"data":rule["data"],
        "no_data_state":"NoData","exec_err_state":"Error","for":"5m","org_id":1})
}

fn denied_write_cases(rule: &Value, silence: &Value) -> Vec<ReadOwnerCase> {
    let mut with_id = silence_write_args(silence, "create");
    with_id["comment"] = json!("fixture maintenance");
    with_id["silence_id"] = json!("silence");
    let mut no_matchers = silence_write_args(silence, "create");
    no_matchers["comment"] = json!("fixture maintenance");
    no_matchers["matchers"] = json!([]);
    let mut managed = denied_rule_args(rule, "A");
    managed["managed_by"] = json!("datasource");
    vec![
        read_case("alerting_rules_write", denied_rule_args(rule, "MISSING")),
        read_case("alerting_silences_write", with_id),
        read_case("alerting_silences_write", no_matchers),
        read_case("alerting_rules_write", managed),
    ]
}

fn assert_write_provider_contract(fixture: &TestRuntime, case: &WriteOwnerCase) {
    let (name, _, method, path) = case;
    let calls = captured_requests(fixture);
    let executed = calls.last().expect("provider mutation");
    assert_eq!(executed.method, *method, "method for {name}");
    assert_eq!(executed.path, *path, "endpoint for {name}");
    if *name == "update_dashboard" {
        assert_eq!(executed.body["overwrite"], false);
        assert_eq!(executed.body["folderUid"], "ops");
    }
}

async fn execute_write_owner_case(
    mcp: &mut McpClient,
    fixture: &TestRuntime,
    case: &WriteOwnerCase,
) {
    let (name, args, _, _) = case;
    let count = non_get_count(fixture);
    mcp.call(name, args.clone(), false).await;
    assert_eq!(
        non_get_count(fixture),
        count,
        "{name} mutated provider without confirmation"
    );
    let mut confirmed = args.clone();
    confirmed["confirm"] = json!(true);
    mcp.call(name, confirmed, true).await;
    assert_write_provider_contract(fixture, case);
}

async fn execute_write_owner_cases(
    mcp: &mut McpClient,
    fixture: &TestRuntime,
    cases: &[WriteOwnerCase],
) -> BTreeSet<String> {
    let mut tested = BTreeSet::new();
    for case in cases {
        execute_write_owner_case(mcp, fixture, case).await;
        tested.insert(case.0.to_owned());
    }
    tested
}

async fn assert_denied_write_cases(
    mcp: &mut McpClient,
    fixture: &TestRuntime,
    cases: Vec<(&'static str, Value)>,
) {
    for (name, mut args) in cases {
        args["confirm"] = json!(true);
        let count = non_get_count(fixture);
        mcp.call(name, args, false).await;
        assert_eq!(
            non_get_count(fixture),
            count,
            "invalid {name} reached upstream"
        );
    }
}

#[tokio::test]
async fn grafana_all_legacy_write_owners_require_confirmation_and_validate_payloads() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let classic = json!({"title":"CPU","uid":"cpu","version":4,"id":7});
    let rule = json!({
        "title":"CPU", "rule_group":"ops", "folder_uid":"ops", "condition":"A",
        "data":[{"datasourceUid":"prom","model":{"expr":"up"}}],
        "no_data_state":"NoData","exec_err_state":"Error","for":"5m","org_id":1
    });
    let silence = silence_payload();
    let cases = write_owner_cases(&classic, &rule, &silence);
    let tested = execute_write_owner_cases(&mut mcp, &fixture, &cases).await;
    assert_eq!(tested.len(), 10, "missing write operation categories");
    assert_denied_write_cases(&mut mcp, &fixture, denied_write_cases(&rule, &silence)).await;
}

fn loki_analysis_args(datasource: Option<&str>, labels: Value, expected: &[&str]) -> Value {
    let mut input = json!({"labels":labels,"expectedBaseLabels":expected});
    if let Some(datasource) = datasource {
        input["datasourceUid"] = json!(datasource);
        input["startRfc3339"] = json!("2026-12-14T10:00:00Z");
        input["endRfc3339"] = json!("2026-12-14T10:10:00Z");
    }
    account(input)
}

async fn call_loki_audit(
    mcp: &mut McpClient,
    datasource: Option<&str>,
    labels: Value,
    expected: &[&str],
) -> Value {
    let response = mcp
        .call(
            "analyze_loki_labels",
            loki_analysis_args(datasource, labels, expected),
            true,
        )
        .await;
    result(&response)["result"]["audit"].clone()
}

fn cluster_label_hint() -> Value {
    json!([{"name":"cluster","uniqueValues":2}])
}

async fn assert_loki_audit_modes(mcp: &mut McpClient) {
    let static_audit = call_loki_audit(mcp, None, cluster_label_hint(), &["cluster"]).await;
    assert_eq!(static_audit["mode"], "static");
    let live_audit = call_loki_audit(mcp, Some("loki"), json!([]), &["app"]).await;
    assert_eq!(live_audit["mode"], "live");
    let hybrid =
        call_loki_audit(mcp, Some("loki"), cluster_label_hint(), &["app", "cluster"]).await;
    assert_eq!(hybrid["mode"], "hybrid");
    assert!(hybrid["missingBaseLabels"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn grafana_loki_label_audit_preserves_static_live_and_hybrid_modes() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    assert_loki_audit_modes(&mut mcp).await;
}

fn synthetic_notification_alert(status: &str) -> Value {
    json!({
        "status":status,
        "labels":{"alertname":"Briareus test","service.name":"ghidra"},
        "annotations":{"summary":"Тестовый Ghidra alert","description":"Данные синтетические"}
    })
}

fn template_write_args(operation: &str, version: Option<&str>) -> Value {
    account(json!({
        "operation":operation,"name":"ru-alerts","kind":"grafana",
        "content":"{{ define \"ru.alert\" }}Тест{{ end }}",
        "expected_resource_version":version,"confirm":true
    }))
}

fn notification_send_args(request_id: &str, confirm: bool, integration: &str) -> Value {
    account(json!({
        "receiver_uid":"ops","integration_uid":integration,
        "request_id":request_id,"alert":synthetic_notification_alert("firing"),
        "confirm":confirm
    }))
}

async fn assert_notification_template_read(mcp: &mut McpClient) {
    let list = mcp
        .call(
            "notification_templates",
            account(json!({"operation":"list"})),
            true,
        )
        .await;
    assert_eq!(result(&list)["result"]["groups"][0]["name"], "ru-alerts");
    let single = mcp
        .call(
            "notification_templates",
            account(json!({"operation":"get","name":"ru-alerts"})),
            true,
        )
        .await;
    assert_eq!(result(&single)["result"]["resource_version"], "1");
}

async fn assert_notification_receiver_read(mcp: &mut McpClient) {
    let receivers = mcp
        .call(
            "alerting_manage_routing",
            account(json!({"operation":"list_receivers"})),
            true,
        )
        .await;
    let safe = &result(&receivers)["result"]["receivers"][0];
    assert_eq!(safe["integrations"][0]["uid"], "telegram1");
    assert!(!safe.to_string().contains("fixture-telegram-private"));
}

async fn assert_notification_preview(mcp: &mut McpClient) {
    let args = account(json!({
        "name":"ru-alerts","template":"{{ define \"ru.alert\" }}{{ .Status }}{{ end }}",
        "alerts":[synthetic_notification_alert("firing"),synthetic_notification_alert("resolved")]
    }));
    let preview = mcp.call("notification_template_preview", args, true).await;
    assert_eq!(result(&preview)["result"]["sent"], false);
    assert_eq!(
        result(&preview)["result"]["rendered"][0]["name"],
        "ru.alert"
    );
}

async fn assert_invalid_notification_preview(mcp: &mut McpClient) {
    let args = account(json!({
        "name":"ru-alerts","template":"broken {{ define",
        "alerts":[synthetic_notification_alert("firing")]
    }));
    let invalid = mcp.call("notification_template_preview", args, true).await;
    assert_eq!(
        result(&invalid)["result"]["errors"][0]["kind"],
        "invalid_template"
    );
    assert!(!invalid.to_string().contains("private-template-error"));
}

async fn assert_notification_read_and_preview(mcp: &mut McpClient) {
    assert_notification_template_read(mcp).await;
    assert_notification_receiver_read(mcp).await;
    assert_notification_preview(mcp).await;
    assert_invalid_notification_preview(mcp).await;
}

async fn call_template_write(
    mcp: &mut McpClient,
    operation: &str,
    version: Option<&str>,
    expect_ok: bool,
) -> Value {
    mcp.call(
        "notification_templates_write",
        template_write_args(operation, version),
        expect_ok,
    )
    .await
}

async fn assert_unconfirmed_template_write(mcp: &mut McpClient, fixture: &TestRuntime) {
    let mut unconfirmed = template_write_args("create", None);
    unconfirmed["confirm"] = json!(false);
    let before = captured_requests(fixture).len();
    mcp.call("notification_templates_write", unconfirmed, false)
        .await;
    assert_eq!(captured_requests(fixture).len(), before);
}

async fn assert_notification_template_write(mcp: &mut McpClient, fixture: &TestRuntime) {
    assert_unconfirmed_template_write(mcp, fixture).await;
    let created = call_template_write(mcp, "create", None, true).await;
    assert_eq!(result(&created)["result"]["resource_version"], "2");
    call_template_write(mcp, "update", Some("stale"), false).await;
    let saved = call_template_write(mcp, "update", Some("1"), true).await;
    assert_eq!(result(&saved)["result"]["resource_version"], "2");
    let deleted = call_template_write(mcp, "delete", Some("1"), true).await;
    assert_eq!(result(&deleted)["result"]["status"], "deleted");
}

fn notification_test_posts(fixture: &TestRuntime) -> Vec<Captured> {
    captured_requests(fixture)
        .into_iter()
        .filter(|request| request.method == "POST" && request.path.ends_with("/receivers/ops/test"))
        .collect()
}

async fn assert_unconfirmed_notification(mcp: &mut McpClient, fixture: &TestRuntime, id: &str) {
    let before = captured_requests(fixture).len();
    mcp.call(
        "test_contact_point",
        notification_send_args(id, false, "telegram1"),
        false,
    )
    .await;
    assert_eq!(captured_requests(fixture).len(), before);
}

async fn assert_accepted_notification(mcp: &mut McpClient, fixture: &TestRuntime, id: &str) {
    let sent = mcp
        .call(
            "test_contact_point",
            notification_send_args(id, true, "telegram1"),
            true,
        )
        .await;
    assert_eq!(result(&sent)["result"]["status"], "provider_accepted");
    assert_eq!(result(&sent)["result"]["delivery_confirmed"], false);
    let posts = notification_test_posts(fixture);
    assert_eq!(posts.len(), 1);
    assert!(posts[0].body["integration"].get("settings").is_none());
    assert_eq!(posts[0].body["alert"]["labels"]["briareus_test"], "true");
}

async fn assert_single_notification_test(mcp: &mut McpClient, fixture: &TestRuntime) {
    let id = uuid::Uuid::new_v4().to_string();
    assert_unconfirmed_notification(mcp, fixture, &id).await;
    assert_accepted_notification(mcp, fixture, &id).await;
    mcp.call(
        "test_contact_point",
        notification_send_args(&id, true, "telegram1"),
        false,
    )
    .await;
    let stale = uuid::Uuid::new_v4().to_string();
    mcp.call(
        "test_contact_point",
        notification_send_args(&stale, true, "missing"),
        false,
    )
    .await;
    assert_eq!(notification_test_posts(fixture).len(), 1);
}

#[tokio::test]
async fn grafana_notifications_preview_manage_and_send_test_in_isolated_owner_fixture() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    assert_notification_read_and_preview(&mut mcp).await;
    assert_notification_template_write(&mut mcp, &fixture).await;
    assert_single_notification_test(&mut mcp, &fixture).await;
}

#[tokio::test]
async fn grafana_notification_write_policy_denial_never_reaches_provider() {
    let fixture = TestRuntime::start(RuntimeOptions::CORE_READ_ONLY).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    assert_notification_read_and_preview(&mut mcp).await;
    let before = captured_requests(&fixture).len();
    mcp.call(
        "notification_templates_write",
        template_write_args("create", None),
        false,
    )
    .await;
    let id = uuid::Uuid::new_v4().to_string();
    mcp.call(
        "test_contact_point",
        notification_send_args(&id, true, "telegram1"),
        false,
    )
    .await;
    assert_eq!(captured_requests(&fixture).len(), before);
}

async fn assert_native_dashboard_identity(mcp: &mut McpClient) {
    let dashboard = mcp
        .call("get_dashboard_by_uid", account(json!({"uid":"cpu"})), true)
        .await;
    let data = &result(&dashboard)["result"];
    assert_eq!(data["isV2"], true);
    assert_eq!(data["dashboard"]["layout"]["kind"], "AutoGridLayout");
    assert_eq!(data["meta"]["resourceVersion"], "123");
    let title = mcp
        .call(
            "get_dashboard_property",
            account(json!({"uid":"cpu","jsonPath":"$.layout.kind"})),
            true,
        )
        .await;
    assert_eq!(result(&title)["result"], "AutoGridLayout");
}

async fn assert_native_dashboard_summary(mcp: &mut McpClient) {
    let summary = mcp
        .call("get_dashboard_summary", account(json!({"uid":"cpu"})), true)
        .await;
    assert_eq!(result(&summary)["result"]["panelCount"], 1);
    let queries = mcp
        .call(
            "get_dashboard_panel_queries",
            account(json!({"uid":"cpu","panelId":1})),
            true,
        )
        .await;
    assert_eq!(result(&queries)["result"][0]["query"], "up");
}

async fn assert_classic_dashboard_cannot_overwrite_native(
    mcp: &mut McpClient,
    fixture: &TestRuntime,
) {
    let requests = non_get_count(fixture);
    mcp.call(
        "update_dashboard",
        account(json!({"dashboard":{
        "uid":"cpu","id":7,"version":4,"title":"classic"
    },"confirm":true,"folderUid":"ops"})),
        false,
    )
    .await;
    assert_eq!(
        non_get_count(fixture),
        requests,
        "classic dashboard must not overwrite v2"
    );
}

fn assert_native_dashboard_put(fixture: &TestRuntime) {
    let put = captured_requests(fixture).last().unwrap().clone();
    assert_eq!(put.method, "PUT");
    assert_eq!(put.body["metadata"]["resourceVersion"], "123");
    assert_eq!(
        put.body["metadata"]["annotations"]["grafana.app/folder"],
        "ops"
    );
    assert_eq!(put.body["spec"]["layout"]["kind"], "AutoGridLayout");
    assert_eq!(put.body["spec"]["title"], "Native updated");
}

async fn assert_native_dashboard_patch_and_conflict(mcp: &mut McpClient, fixture: &TestRuntime) {
    let update = account(json!({"uid":"cpu","operations":[
        {"op":"replace","path":"$.title","value":"Native updated"}],"confirm":true}));
    mcp.call("update_dashboard", update.clone(), true).await;
    assert_native_dashboard_put(fixture);
    let mut conflict = update;
    conflict["operations"][0]["value"] = json!("conflict");
    mcp.call("update_dashboard", conflict, false).await;
}

async fn assert_native_dashboard_creation(mcp: &mut McpClient, fixture: &TestRuntime) {
    let create = account(json!({"uid":"new","dashboard":{
        "title":"New native","layout":{"kind":"AutoGridLayout"},"elements":{}
    },"folderUid":"ops"}));
    mcp.call("update_dashboard", create.clone(), false).await;
    let mut approved = create;
    approved["confirm"] = json!(true);
    let created = mcp.call("update_dashboard", approved, true).await;
    assert_eq!(result(&created)["result"]["uid"], "new");
    assert_eq!(captured_requests(fixture).last().unwrap().method, "POST");
}

async fn assert_datasource_schema_review(mcp: &mut McpClient, name: &str, args: Value) {
    let response = mcp.call(name, args.clone(), true).await;
    assert!(response.to_string().contains("schema"));
    assert!(!response.to_string().contains("basicAuthPassword"));
    let mut reviewed = args;
    reviewed["schemaReviewed"] = json!(true);
    mcp.call(name, reviewed.clone(), false).await;
    reviewed["confirm"] = json!(true);
    mcp.call(name, reviewed, true).await;
}

fn assert_datasource_write_contracts(fixture: &TestRuntime) {
    let changes = captured_requests(fixture);
    assert!(changes.iter().any(|r| r.method == "POST"
        && r.path == "/api/datasources"
        && r.body["jsonData"]["httpMethod"] == "POST"));
    assert!(changes.iter().any(|r| r.method == "PUT"
        && r.path == "/api/datasources/uid/prom"
        && r.body["version"] == 4));
}

async fn assert_datasource_secret_rejection(mcp: &mut McpClient) {
    for mut bad in [
        account(
            json!({"type":"prometheus","name":"New","fields":{"url":"https://user:pass@example.com"}}),
        ),
        account(
            json!({"type":"prometheus","name":"New","fields":{"url":"http://prometheus:9090","basicAuthPassword":PROVIDER_KEY}}),
        ),
    ] {
        bad["schemaReviewed"] = json!(true);
        bad["confirm"] = json!(true);
        mcp.call("create_datasource", bad, false).await;
    }
}

async fn assert_native_datasource_writes(mcp: &mut McpClient, fixture: &TestRuntime) {
    let create_ds = account(json!({"type":"prometheus","name":"New",
        "fields":{"url":"http://prometheus:9090","httpMethod":"POST"}}));
    let update_ds = account(json!({"uid":"prom","name":"Renamed"}));
    assert_datasource_schema_review(mcp, "create_datasource", create_ds).await;
    assert_datasource_schema_review(mcp, "update_datasource", update_ds.clone()).await;
    assert_datasource_write_contracts(fixture);
    assert_datasource_secret_rejection(mcp).await;
    let mut different = update_ds;
    different["url"] = json!("http://different:9090");
    different["schemaReviewed"] = json!(true);
    different["confirm"] = json!(true);
    mcp.call("update_datasource", different, false).await;
}

#[tokio::test]
async fn grafana_native_datasource_and_dashboard_v2_enforce_schemas_and_revisions() {
    let fixture = TestRuntime::start(RuntimeOptions {
        provider: ProviderFixtureOptions::NATIVE,
        ..RuntimeOptions::ALL_TOOLS
    })
    .await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    assert_native_dashboard_identity(&mut mcp).await;
    assert_native_dashboard_summary(&mut mcp).await;
    assert_classic_dashboard_cannot_overwrite_native(&mut mcp, &fixture).await;
    assert_native_dashboard_patch_and_conflict(&mut mcp, &fixture).await;
    assert_native_dashboard_creation(&mut mcp, &fixture).await;
    assert_native_datasource_writes(&mut mcp, &fixture).await;
}

// Minimal OTLP protobuf wire projections for independent native test assertions.
// This integration test never depends on Python OpenTelemetry bindings.
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpAnyValue {
    #[prost(string, tag = "1")]
    string_value: String,
    #[prost(int64, tag = "3")]
    int_value: i64,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpKeyValue {
    #[prost(string, tag = "1")]
    key: String,
    #[prost(message, optional, tag = "2")]
    value: Option<OtlpAnyValue>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpStatus {
    #[prost(int32, tag = "3")]
    code: i32,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpSpan {
    #[prost(bytes = "vec", tag = "1")]
    trace_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    span_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    parent_span_id: Vec<u8>,
    #[prost(string, tag = "5")]
    name: String,
    #[prost(message, repeated, tag = "9")]
    attributes: Vec<OtlpKeyValue>,
    #[prost(message, optional, tag = "15")]
    status: Option<OtlpStatus>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpScopeSpans {
    #[prost(message, repeated, tag = "2")]
    spans: Vec<OtlpSpan>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpResourceSpans {
    #[prost(message, repeated, tag = "2")]
    scope_spans: Vec<OtlpScopeSpans>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpTraceExport {
    #[prost(message, repeated, tag = "1")]
    resource_spans: Vec<OtlpResourceSpans>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpLog {
    #[prost(int32, tag = "2")]
    severity_number: i32,
    #[prost(string, tag = "3")]
    severity_text: String,
    #[prost(bytes = "vec", tag = "10")]
    span_id: Vec<u8>,
    #[prost(message, repeated, tag = "6")]
    attributes: Vec<OtlpKeyValue>,
    #[prost(bytes = "vec", tag = "9")]
    trace_id: Vec<u8>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpScopeLogs {
    #[prost(message, repeated, tag = "2")]
    log_records: Vec<OtlpLog>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpResourceLogs {
    #[prost(message, repeated, tag = "2")]
    scope_logs: Vec<OtlpScopeLogs>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpLogExport {
    #[prost(message, repeated, tag = "1")]
    resource_logs: Vec<OtlpResourceLogs>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpMetric {
    #[prost(string, tag = "1")]
    name: String,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpScopeMetrics {
    #[prost(message, repeated, tag = "2")]
    metrics: Vec<OtlpMetric>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpResourceMetrics {
    #[prost(message, repeated, tag = "2")]
    scope_metrics: Vec<OtlpScopeMetrics>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct OtlpMetricExport {
    #[prost(message, repeated, tag = "1")]
    resource_metrics: Vec<OtlpResourceMetrics>,
}
fn decode_spans(body: &[u8]) -> impl Iterator<Item = OtlpSpan> {
    use prost::Message;
    OtlpTraceExport::decode(body)
        .unwrap()
        .resource_spans
        .into_iter()
        .flat_map(|r| r.scope_spans)
        .flat_map(|s| s.spans)
}

fn decode_logs(body: &[u8]) -> impl Iterator<Item = OtlpLog> {
    use prost::Message;
    OtlpLogExport::decode(body)
        .unwrap()
        .resource_logs
        .into_iter()
        .flat_map(|r| r.scope_logs)
        .flat_map(|s| s.log_records)
}

fn decode_metrics(body: &[u8]) -> impl Iterator<Item = OtlpMetric> {
    use prost::Message;
    OtlpMetricExport::decode(body)
        .unwrap()
        .resource_metrics
        .into_iter()
        .flat_map(|r| r.scope_metrics)
        .flat_map(|s| s.metrics)
}

fn telemetry_records(
    envelopes: &[CollectorEnvelope],
) -> (Vec<OtlpSpan>, Vec<OtlpLog>, Vec<OtlpMetric>) {
    let mut spans = Vec::new();
    let mut logs = Vec::new();
    let mut metrics = Vec::new();
    for captured in envelopes {
        match captured.path.as_str() {
            "/v1/traces" => spans.extend(decode_spans(&captured.body)),
            "/v1/logs" => logs.extend(decode_logs(&captured.body)),
            "/v1/metrics" => metrics.extend(decode_metrics(&captured.body)),
            unknown => panic!("unexpected OTLP collector route {unknown}"),
        }
    }
    (spans, logs, metrics)
}
fn string_attr<'a>(attrs: &'a [OtlpKeyValue], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|kv| kv.key == name)
        .and_then(|kv| kv.value.as_ref())
        .map(|value| value.string_value.as_str())
}
fn integer_attr(attrs: &[OtlpKeyValue], name: &str) -> Option<i64> {
    attrs
        .iter()
        .find(|kv| kv.key == name)
        .and_then(|kv| kv.value.as_ref())
        .map(|value| value.int_value)
}

async fn assert_telemetry_provider_failure(mcp: &mut McpClient) {
    mcp.call("get_datasource", account(json!({"uid":"prom"})), true)
        .await;
    let failure = mcp
        .call(
            "get_datasource",
            account(json!({"uid":"telemetry-error"})),
            false,
        )
        .await;
    assert!(failure.to_string().contains("HTTP 500"));
}

async fn exercise_telemetry_outcomes(mcp: &mut McpClient, fixture: &TestRuntime) {
    assert_telemetry_provider_failure(mcp).await;
    let rejected = mcp
        .call(
            "create_folder",
            account(json!({"title":"not-created","confirm":true})),
            false,
        )
        .await;
    assert!(rejected.to_string().contains("disabled"));
    assert_eq!(
        non_get_count(fixture),
        0,
        "disabled writes must not reach provider"
    );
}

struct CorrelatedTelemetry<'a> {
    parent: &'a OtlpSpan,
    rejected: &'a OtlpSpan,
    error: &'a OtlpLog,
    warning: &'a OtlpLog,
}

fn correlated_telemetry<'a>(
    spans: &'a [OtlpSpan],
    logs: &'a [OtlpLog],
) -> Option<CorrelatedTelemetry<'a>> {
    let parent = spans.iter().find(|s| {
        s.name == "mcp.tool.grafana_get_datasource"
            && s.status.as_ref().is_some_and(|v| v.code == 2)
    })?;
    let rejected = spans
        .iter()
        .find(|s| s.name == "mcp.tool.grafana_create_folder")?;
    let error = logs.iter().find(|l| l.severity_text == "ERROR")?;
    let warning = logs.iter().find(|l| l.severity_text == "WARNING")?;
    Some(CorrelatedTelemetry {
        parent,
        rejected,
        error,
        warning,
    })
}

fn telemetry_metrics_ready(names: &BTreeSet<&str>) -> bool {
    [
        "mcp.tool.calls",
        "mcp.tool.errors",
        "mcp.tool.rejections",
        "mcp.tool.duration",
    ]
    .iter()
    .all(|n| names.contains(n))
}

fn assert_correlated_http_child(spans: &[OtlpSpan], parent: &OtlpSpan) {
    let children: Vec<_> = spans
        .iter()
        .filter(|s| s.trace_id == parent.trace_id && s.parent_span_id == parent.span_id)
        .collect();
    assert_eq!(
        children.len(),
        1,
        "exactly one correlated Grafana HTTP child span"
    );
    assert_eq!(children[0].name, "provider.grafana.http");
    assert_eq!(children[0].status.as_ref().map(|v| v.code), Some(2));
    assert_eq!(
        integer_attr(&children[0].attributes, "http.response.status_code"),
        Some(500)
    );
}

fn assert_correlated_logs(sample: &CorrelatedTelemetry<'_>) {
    assert_eq!(sample.error.trace_id, sample.parent.trace_id);
    assert_eq!(sample.error.span_id, sample.parent.span_id);
    assert_eq!(
        string_attr(&sample.error.attributes, "error.type"),
        Some("500")
    );
    assert_eq!(sample.warning.trace_id, sample.rejected.trace_id);
    assert_eq!(sample.warning.span_id, sample.rejected.span_id);
    assert_ne!(sample.rejected.status.as_ref().map(|v| v.code), Some(2));
    assert_eq!(
        string_attr(&sample.warning.attributes, "mcp.outcome"),
        Some("caller_rejected")
    );
}

fn assert_unique_telemetry_logs(logs: &[OtlpLog]) {
    assert_eq!(
        logs.iter().filter(|l| l.severity_text == "ERROR").count(),
        1
    );
    assert_eq!(
        logs.iter().filter(|l| l.severity_text == "WARNING").count(),
        1
    );
}

fn assert_redacted_telemetry(captured: &[CollectorEnvelope]) {
    for record in captured {
        assert!(
            !record
                .body
                .windows(PROVIDER_KEY.len())
                .any(|w| w == PROVIDER_KEY.as_bytes())
        );
        assert!(
            !record
                .body
                .windows(b"synthetic-private-upstream-error".len())
                .any(|w| w == b"synthetic-private-upstream-error")
        );
    }
}

fn assert_telemetry_correlation(
    captured: &[CollectorEnvelope],
    spans: &[OtlpSpan],
    logs: &[OtlpLog],
    sample: &CorrelatedTelemetry<'_>,
) {
    assert_correlated_http_child(spans, sample.parent);
    assert_correlated_logs(sample);
    assert_unique_telemetry_logs(logs);
    assert_redacted_telemetry(captured);
}

fn telemetry_sample_ready(captured: &[CollectorEnvelope], deadline: Instant) -> bool {
    let (spans, logs, metrics) = telemetry_records(captured);
    let names: BTreeSet<_> = metrics.iter().map(|m| m.name.as_str()).collect();
    if let Some(sample) = correlated_telemetry(&spans, &logs)
        && telemetry_metrics_ready(&names)
    {
        assert_telemetry_correlation(captured, &spans, &logs, &sample);
        return true;
    }
    assert!(
        Instant::now() < deadline,
        "Grafana traces/logs/metrics failed correlated export: spans={} logs={} metrics={names:?}",
        spans.len(),
        logs.len()
    );
    false
}

async fn await_correlated_telemetry(fixture: &TestRuntime) {
    let deadline = Instant::now() + Duration::from_secs(14);
    loop {
        let captured = fixture.provider.state.lock().unwrap().telemetry.clone();
        if telemetry_sample_ready(&captured, deadline) {
            break;
        }
        sleep(Duration::from_millis(75)).await;
    }
}

#[tokio::test]
async fn grafana_caller_rejections_provider_errors_and_child_spans_are_correlated() {
    let fixture = TestRuntime::start(RuntimeOptions {
        telemetry: true,
        ..RuntimeOptions::CORE_READ_ONLY
    })
    .await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    exercise_telemetry_outcomes(&mut mcp, &fixture).await;
    await_correlated_telemetry(&fixture).await;
}

fn agent_conversation_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case(
            "agento11y_manage_conversations",
            json!({"operation":"list"}),
        ),
        read_case(
            "agento11y_manage_conversations",
            json!({"operation":"search"}),
        ),
        read_case(
            "agento11y_manage_generations",
            json!({"operation":"get","generation_id":"g"}),
        ),
        read_case(
            "agento11y_manage_agents",
            json!({"operation":"get","agent_name":"agent"}),
        ),
    ]
}

fn agent_evaluation_cases() -> Vec<ReadOwnerCase> {
    [
        ("agento11y_manage_evaluators", "list_evaluators"),
        ("agento11y_manage_eval_rules", "list_rules"),
        ("agento11y_manage_eval_collections", "list_collections"),
        ("agento11y_manage_experiments", "list"),
        ("agento11y_manage_test_suites", "list_suites"),
    ]
    .into_iter()
    .map(|(name, operation)| read_case(name, json!({"operation":operation})))
    .collect()
}

fn agent_query_helper_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("get_query_examples", json!({"datasourceType":"prometheus"})),
        read_case(
            "suggest_loki_alloy_label_config",
            json!({"approvedLabels":["job"]}),
        ),
        read_case(
            "get_assertions",
            json!({"entityType":"Service","entityName":"api","startTime":"now-1h","endTime":"now"}),
        ),
        read_case(
            "run_panel_query",
            json!({"dashboardUid":"cpu","panelIds":[1]}),
        ),
    ]
}

async fn assert_agent_read_helpers(mcp: &mut McpClient, fixture: &TestRuntime) {
    let mut cases = agent_conversation_cases();
    cases.extend(agent_evaluation_cases());
    cases.extend(agent_query_helper_cases());
    assert_eq!(cases.len(), 13, "agent-related read tool coverage");
    for (name, args) in cases {
        mcp.call(name, args, true).await;
    }
    mcp.call(
        "agento11y_manage_evaluators",
        account(json!({"operation":"create"})),
        false,
    )
    .await;
    assert!(
        captured_requests(fixture)
            .iter()
            .all(|r| !matches!(r.method.as_str(), "PUT" | "DELETE" | "PATCH"))
    );
}

fn render_app_args() -> Value {
    account(json!({
        "toolName":"query_prometheus",
        "arguments":{"datasourceUid":"prom","expr":"up","queryType":"instant"}
    }))
}

async fn assert_no_extension_render_denied(
    mcp: &mut McpClient,
    fixture: &TestRuntime,
    arguments: &Value,
    before: usize,
) {
    mcp.call("render_grafana_app", arguments.clone(), false)
        .await;
    assert_eq!(
        captured_requests(fixture).len(),
        before,
        "UI without extension executed provider call"
    );
}

async fn assert_render_app_resource(ui: &mut McpClient) {
    let resources = ui.request("resources/list", json!({})).await;
    assert_eq!(
        resources["result"]["resources"][0]["uri"],
        "ui://grafana/app.html"
    );
    let app = ui
        .request("resources/read", json!({"uri":"ui://grafana/app.html"}))
        .await;
    assert!(
        app["result"]["contents"][0]["text"]
            .as_str()
            .is_some_and(|s| s.contains("ui/notifications/tool-result"))
    );
}

async fn assert_render_tool_catalog(ui: &mut McpClient) {
    let listing = ui.request("tools/list", json!({})).await;
    let render = advertised_tools(&listing)
        .iter()
        .find(|t| t["name"] == "grafana_render_grafana_app")
        .expect("render tool in 149 catalog");
    assert_eq!(
        render["_meta"]["ui"]["resourceUri"],
        "ui://grafana/app.html"
    );
}

async fn assert_app_account_scope(
    ui: &mut McpClient,
    fixture: &TestRuntime,
    arguments: Value,
    before: usize,
) {
    let mut malicious = arguments.clone();
    malicious["arguments"]["account_id"] = json!("other");
    ui.call("render_grafana_app", malicious, false).await;
    assert_eq!(
        captured_requests(fixture).len(),
        before,
        "nested cross-account request reached provider"
    );
    let rendered = ui.call("render_grafana_app", arguments, true).await;
    assert_eq!(result(&rendered)["source"], "query_prometheus");
}

#[tokio::test]
async fn grafana_agent_helpers_ui_extension_and_assistant_are_owner_scoped() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    assert_agent_read_helpers(&mut mcp, &fixture).await;
    let before = captured_requests(&fixture).len();
    let arguments = render_app_args();
    assert_no_extension_render_denied(&mut mcp, &fixture, &arguments, before).await;
    let mut ui = McpClient::connect(fixture.mcp(), true).await;
    assert_render_app_resource(&mut ui).await;
    assert_render_tool_catalog(&mut ui).await;
    assert_app_account_scope(&mut ui, &fixture, arguments, before).await;
}

async fn assert_oncall_cross_origin_refusal(fixture: &TestRuntime) {
    let mut client = McpClient::connect(fixture.mcp(), false).await;
    let refused = client
        .call("list_oncall_schedules", account(json!({})), false)
        .await;
    assert!(refused.to_string().contains("cross-origin"));
    let seen = captured_requests(fixture);
    assert_eq!(seen.len(), 1, "remote Oncall endpoint was attempted");
    assert_eq!(seen[0].path, "/api/plugins/grafana-irm-app/settings");
}

fn oncall_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("list_oncall_schedules", json!({})),
        read_case("get_oncall_shift", json!({"shiftId":"shift"})),
        read_case("get_current_oncall_users", json!({"scheduleId":"s"})),
        read_case("list_oncall_teams", json!({})),
        read_case("list_oncall_users", json!({})),
        read_case("list_alert_groups", json!({})),
        read_case("get_alert_group", json!({"alertGroupId":"a"})),
        read_case(
            "api_request",
            json!({"endpoint":"/api/datasources/uid/prom"}),
        ),
    ]
}

fn denied_oncall_assistant_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("ask_assistant", json!({"prompt":"hello"})),
        read_case(
            "update_alert_group",
            json!({"alertGroupId":"a","state":"acknowledged"}),
        ),
        read_case("api_request", json!({"endpoint":"/api/admin/settings"})),
        read_case(
            "api_request",
            json!({"endpoint":"/api/org","headers":{"Authorization":PROVIDER_KEY}}),
        ),
    ]
}

async fn assert_oncall_and_assistant_denials(client: &mut McpClient, fixture: &TestRuntime) {
    let before = captured_requests(fixture).len();
    for (name, args) in denied_oncall_assistant_cases() {
        client.call(name, args, false).await;
    }
    assert_eq!(
        captured_requests(fixture).len(),
        before,
        "unconfirmed/untrusted call reached provider"
    );
}

async fn assert_assistant_terminal_outcomes(client: &mut McpClient) {
    let answered = client
        .call(
            "ask_assistant",
            account(json!({"prompt":"hello","confirm":true})),
            true,
        )
        .await;
    assert!(answered.to_string().contains("answer"));
    client
        .call(
            "ask_assistant",
            account(json!({"prompt":"incomplete","confirm":true})),
            false,
        )
        .await;
}

async fn assert_confirmed_oncall_update(client: &mut McpClient, fixture: &TestRuntime) {
    client
        .call(
            "update_alert_group",
            account(json!({"alertGroupId":"a","state":"acknowledged","confirm":true})),
            true,
        )
        .await;
    assert_eq!(
        captured_requests(fixture)
            .iter()
            .filter(|r| r.method == "POST" && r.path.ends_with("/a2a/agents/grafana_assistant_api"))
            .count(),
        2
    );
}

#[tokio::test]
async fn grafana_oncall_origin_constraints_and_assistant_session_are_fail_closed() {
    let disallowed = TestRuntime::start(RuntimeOptions {
        provider: ProviderFixtureOptions::EXTERNAL_ONCALL,
        ..RuntimeOptions::ALL_TOOLS
    })
    .await;
    assert_oncall_cross_origin_refusal(&disallowed).await;
    let allowed = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut client = McpClient::connect(allowed.mcp(), false).await;
    for (name, args) in oncall_read_cases() {
        client.call(name, args, true).await;
    }
    assert_oncall_and_assistant_denials(&mut client, &allowed).await;
    assert_assistant_terminal_outcomes(&mut client).await;
    assert_confirmed_oncall_update(&mut client, &allowed).await;
}

fn sql_read_cases() -> Vec<ReadOwnerCase> {
    vec![
        read_case("list_sql_databases", json!({"datasourceUid":"pg"})),
        read_case(
            "list_sql_tables",
            json!({"datasourceUid":"pg","schema":"public"}),
        ),
        read_case(
            "describe_sql_table",
            json!({"datasourceUid":"pg","table":"metrics"}),
        ),
        read_case(
            "query_sql",
            json!({"datasourceUid":"pg","query":"SELECT id FROM public.metrics LIMIT 100","limit":10}),
        ),
    ]
}

fn assert_sql_provider_reads(fixture: &TestRuntime) {
    let sql: Vec<String> = captured_requests(fixture)
        .iter()
        .filter(|r| {
            r.method == "POST"
                && r.path == "/api/ds/query"
                && r.body["queries"][0].get("rawSql").is_some()
        })
        .map(|r| r.body["queries"][0]["rawSql"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        sql.len(),
        4,
        "SQL provider fixtures must be called only for safe reads"
    );
    assert!(sql[3].ends_with("LIMIT 10"));
}

async fn assert_sql_bounded_reads(client: &mut McpClient, fixture: &TestRuntime) {
    for (name, args) in sql_read_cases() {
        client.call(name, args, true).await;
    }
    client
        .call(
            "query_sql",
            account(
                json!({"datasourceUid":"pg","query":"SELECT pg_sleep(10) FROM public.metrics"}),
            ),
            false,
        )
        .await;
    assert_sql_provider_reads(fixture);
}

async fn assert_binary_media_contract(
    client: &mut McpClient,
    name: &str,
    args: Value,
    medium: &str,
) {
    let response = client.call(name, account(args), true).await;
    assert_eq!(
        response["result"]["content"][0]["type"], medium,
        "{name} binary transport type"
    );
}

async fn assert_binary_media(client: &mut McpClient) {
    assert_binary_media_contract(
        client,
        "get_panel_image",
        json!({"dashboardUid":"cpu","panelId":1}),
        "image",
    )
    .await;
    assert_binary_media_contract(
        client,
        "render_notebook_pdf",
        json!({"uid":"nb"}),
        "resource",
    )
    .await;
}

async fn assert_trace_analysis_reads(client: &mut McpClient) {
    client.call("diff_tempo_traces", account(json!({
        "datasourceUid":"tempo","base_trace_id":"a".repeat(32),"compare_trace_id":"b".repeat(32)
    })), true).await;
    client
        .call(
            "query_tempo_exceptions",
            account(json!({"datasourceUid":"tempo"})),
            true,
        )
        .await;
}

async fn assert_document_read_denials(client: &mut McpClient) {
    client
        .call("search_docs", account(json!({"limit":0})), false)
        .await;
    client
        .call(
            "get_doc",
            account(json!({"url":"https://example.invalid/docs/"})),
            false,
        )
        .await;
}

#[tokio::test]
async fn grafana_sql_only_accepts_bounded_selects_and_backend_binary_media() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut client = McpClient::connect(fixture.mcp(), false).await;
    assert_sql_bounded_reads(&mut client, &fixture).await;
    assert_binary_media(&mut client).await;
    assert_trace_analysis_reads(&mut client).await;
    assert_document_read_denials(&mut client).await;
    assert!(
        captured_requests(&fixture)
            .iter()
            .any(|r| r.method == "GET" && r.path.starts_with("/render/d-solo/cpu"))
    );
}

async fn expected_alert_rule_group(mcp: &mut McpClient) -> Value {
    let original = mcp
        .call(
            "alerting_rules_read",
            account(json!({
                "operation":"get_group","folder_uid":"ops","rule_group":"ops"
            })),
            true,
        )
        .await;
    let expected = result(&original)["result"].clone();
    assert_eq!(expected["interval"], 60);
    expected
}

fn group_interval_write_args(expected: &Value) -> Value {
    account(json!({
        "folder_uid":"ops","rule_group":"ops",
        "operation":"set_group_interval","interval_seconds":120,
        "expected_group":expected,"confirm":true
    }))
}

fn put_count(fixture: &TestRuntime) -> usize {
    captured_requests(fixture)
        .iter()
        .filter(|r| r.method == "PUT")
        .count()
}

async fn write_group_interval(mcp: &mut McpClient, expected: &Value, expect_ok: bool) -> Value {
    mcp.call(
        "alerting_rules_write",
        group_interval_write_args(expected),
        expect_ok,
    )
    .await
}

async fn assert_alert_group_interval_cas(mcp: &mut McpClient, fixture: &TestRuntime) {
    let expected = expected_alert_rule_group(mcp).await;
    let updated = write_group_interval(mcp, &expected, true).await;
    assert_eq!(result(&updated)["result"]["group"]["interval"], 120);
    assert_eq!(
        result(&updated)["result"]["group"]["rules"],
        expected["rules"]
    );
    let puts = put_count(fixture);
    write_group_interval(mcp, &expected, false).await;
    assert_eq!(put_count(fixture), puts);
}

fn alert_contact_point_changes() -> Vec<Value> {
    vec![
        json!({"operation":"update_contact_point","uid":"receiver","name":"ops","type":"webhook","settings":{"url":"https://example.test/notify"}}),
        json!({"operation":"delete_contact_point","uid":"receiver"}),
    ]
}

fn alert_time_interval_changes() -> Vec<Value> {
    let interval = json!({"name":"weekend","time_intervals":[{"weekdays":["saturday","sunday"]}]});
    vec![
        json!({"operation":"create_time_interval","interval":interval}),
        json!({"operation":"update_time_interval","name":"weekend","interval":interval}),
        json!({"operation":"delete_time_interval","name":"weekend"}),
    ]
}

fn alert_notification_policy_changes() -> Vec<Value> {
    vec![
        json!({"operation":"update_notification_policies","expected_policy":{"receiver":"ops"},"policy":{"receiver":"ops","routes":[{"receiver":"other"}]}}),
        json!({"operation":"reset_notification_policies","expected_policy":{"receiver":"ops","routes":[{"receiver":"other"}]}}),
    ]
}

async fn exercise_alert_routing_changes(mcp: &mut McpClient) {
    let mut cases = alert_contact_point_changes();
    cases.extend(alert_time_interval_changes());
    cases.extend(alert_notification_policy_changes());
    for mut args in cases {
        args["account_id"] = json!(owner_pg::ACCOUNT_ID);
        args["confirm"] = json!(true);
        mcp.call("alerting_routing_write", args, true).await;
    }
}

async fn assert_stale_routing_rejected(mcp: &mut McpClient, fixture: &TestRuntime) {
    let before = non_get_count(fixture);
    let args = account(json!({
        "operation":"update_notification_policies","expected_policy":{"receiver":"stale"},
        "policy":{"receiver":"ops"},"confirm":true
    }));
    mcp.call("alerting_routing_write", args, false).await;
    assert_eq!(
        non_get_count(fixture),
        before,
        "stale routing revision reached provider"
    );
    assert_eq!(
        fixture.provider.state.lock().unwrap().routing_policy,
        json!({"receiver":"default"})
    );
}

#[tokio::test]
async fn grafana_alert_group_revision_interval_and_routing_cas_are_fail_closed() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    assert_alert_group_interval_cas(&mut mcp, &fixture).await;
    exercise_alert_routing_changes(&mut mcp).await;
    assert_stale_routing_rejected(&mut mcp, &fixture).await;
}

fn incident_write_cases() -> Vec<ReadOwnerCase> {
    let custom = json!([{"field":"Status","values":["OK"]}]);
    let create =
        json!({"title":"Test","severity":"minor","roomPrefix":"test","customFields":custom});
    let update = json!({"incidentId":"i","title":"Updated","customFields":custom});
    vec![
        read_case(
            "install_plugin",
            json!({"pluginId":"fixture-plugin","version":"1.0.0"}),
        ),
        read_case("create_incident", create),
        read_case("update_incident", update),
        read_case(
            "add_activity_to_incident",
            json!({"incidentId":"i","body":"note"}),
        ),
    ]
}

async fn exercise_incident_write_cases(mcp: &mut McpClient, fixture: &TestRuntime) {
    let cases = incident_write_cases();
    assert_eq!(cases.len(), 4);
    for (name, args) in cases {
        let before = captured_requests(fixture).len();
        mcp.call(name, args.clone(), false).await;
        assert_eq!(
            captured_requests(fixture).len(),
            before,
            "{name} invoked without confirmation"
        );
        let mut approved = args;
        approved["confirm"] = json!(true);
        mcp.call(name, approved, true).await;
    }
}

fn assert_incident_custom_field_records(fixture: &TestRuntime) {
    let recorded: Vec<_> = captured_requests(fixture)
        .into_iter()
        .filter(|r| r.path.ends_with("FieldsService.RecordFieldValue"))
        .collect();
    assert_eq!(
        recorded.len(),
        2,
        "incident custom field recorded for both create/update"
    );
    assert!(recorded.iter().all(|r| r.body["value"] == "option-ok"));
}

fn notebook_update_args() -> Value {
    let spec = json!({
        "title":"Notebook","elements":{},
        "layout":{"kind":"NotebookLayout","spec":{"cells":[]}}
    });
    account(json!({"uid":"nb","expectedResourceVersion":"7","spec":spec}))
}

fn notebook_write_cases(update: &Value) -> Vec<ReadOwnerCase> {
    vec![
        read_case(
            "create_notebook",
            json!({"title":"Notebook","cells":[{"kind":"markdown","text":"test"}]}),
        ),
        ("update_notebook", update.clone()),
        read_case("delete_notebook", json!({"uid":"nb"})),
    ]
}

async fn exercise_notebook_lifecycle(mcp: &mut McpClient, fixture: &TestRuntime, update: &Value) {
    for (name, args) in notebook_write_cases(update) {
        let before = captured_requests(fixture).len();
        mcp.call(name, args.clone(), false).await;
        assert_eq!(
            captured_requests(fixture).len(),
            before,
            "unconfirmed {name} reached upstream"
        );
        let mut approved = args;
        approved["confirm"] = json!(true);
        mcp.call(name, approved, true).await;
    }
}

async fn assert_stale_notebook_rejected(
    mcp: &mut McpClient,
    fixture: &TestRuntime,
    mut stale: Value,
) {
    let before = put_count(fixture);
    stale["expectedResourceVersion"] = json!("stale");
    stale["confirm"] = json!(true);
    mcp.call("update_notebook", stale, false).await;
    assert_eq!(put_count(fixture), before);
}

#[tokio::test]
async fn grafana_incident_custom_fields_and_notebook_lifecycle_use_real_writes() {
    let fixture = TestRuntime::start(RuntimeOptions::ALL_TOOLS).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    exercise_incident_write_cases(&mut mcp, &fixture).await;
    assert_incident_custom_field_records(&fixture);
    let update = notebook_update_args();
    exercise_notebook_lifecycle(&mut mcp, &fixture, &update).await;
    assert_stale_notebook_rejected(&mut mcp, &fixture, update).await;
}

#[cfg(test)]
mod mutation_dispatch_tests {
    use super::*;

    fn assert_policy_dispatch(fixture: &mut FixtureState) {
        let headers = HeaderMap::new();
        let body = json!({"title":"updated"});
        let result = handle_mutation(fixture, &Method::PUT, RULE_GROUP, &body, &headers);
        assert_eq!(result.status(), StatusCode::OK);
        assert_eq!(fixture.rule_group, body);
        let deleted = handle_mutation(fixture, &Method::DELETE, POLICIES, &Value::Null, &headers);
        assert_eq!(deleted.status(), StatusCode::OK);
        assert_eq!(fixture.routing_policy, json!({"receiver":"default"}));
    }

    fn assert_assistant_dispatch(fixture: &mut FixtureState) {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, "text/event-stream".parse().unwrap());
        let path = "/api/a2a/agents/grafana_assistant_api";
        let accepted = handle_mutation(fixture, &Method::POST, path, &json!({}), &headers);
        assert_eq!(accepted.status(), StatusCode::OK);
        headers.clear();
        let rejected = handle_mutation(fixture, &Method::POST, path, &json!({}), &headers);
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    }

    fn assert_native_dashboard_dispatch(fixture: &mut FixtureState) {
        let root = "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/dashboards";
        let create = handle_mutation(
            fixture,
            &Method::POST,
            root,
            &json!({"metadata":{"name":"cpu"}}),
            &HeaderMap::new(),
        );
        assert_eq!(create.status(), StatusCode::CONFLICT);
        let update = json!({"metadata":{"resourceVersion":"123"},"spec":{"title":"Dashboard"}});
        let saved = handle_mutation(
            fixture,
            &Method::PUT,
            &format!("{root}/cpu"),
            &update,
            &HeaderMap::new(),
        );
        assert_eq!(saved.status(), StatusCode::OK);
    }

    fn assert_datasource_dispatch(fixture: &mut FixtureState) {
        let created = handle_mutation(
            fixture,
            &Method::POST,
            "/api/datasources",
            &json!({"name":"Prometheus"}),
            &HeaderMap::new(),
        );
        assert_eq!(created.status(), StatusCode::OK);
        let update = json!({"version":4,"name":"Prometheus"});
        assert_eq!(datasource_update_status(fixture, &update), StatusCode::OK);
        let rejected = json!({"version":4,"secureJsonData":{"secret":"caller"}});
        assert_eq!(
            datasource_update_status(fixture, &rejected),
            StatusCode::BAD_REQUEST
        );
    }

    fn datasource_update_status(fixture: &mut FixtureState, body: &Value) -> StatusCode {
        handle_mutation(
            fixture,
            &Method::PUT,
            "/api/datasources/uid/prom",
            body,
            &HeaderMap::new(),
        )
        .status()
    }

    fn provisioning_dispatch_status(fixture: &mut FixtureState, headers: &HeaderMap) -> StatusCode {
        handle_mutation(
            fixture,
            &Method::POST,
            "/api/v1/provisioning/contact-points",
            &json!({"name":"receiver"}),
            headers,
        )
        .status()
    }

    fn assert_provisioning_dispatch(fixture: &mut FixtureState) {
        let mut headers = HeaderMap::new();
        headers.insert("X-Disable-Provenance", "true".parse().unwrap());
        assert_eq!(
            provisioning_dispatch_status(fixture, &headers),
            StatusCode::OK
        );
        headers.clear();
        assert_eq!(
            provisioning_dispatch_status(fixture, &headers),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn mutation_dispatch_routes_preserve_fixture_contracts() {
        let mut fixture = FixtureState::new(ProviderFixtureOptions::NATIVE);
        assert_policy_dispatch(&mut fixture);
        assert_assistant_dispatch(&mut fixture);
        assert_native_dashboard_dispatch(&mut fixture);
        assert_datasource_dispatch(&mut fixture);
        assert_provisioning_dispatch(&mut fixture);
        let unknown = handle_mutation(
            &mut fixture,
            &Method::POST,
            "/unknown",
            &Value::Null,
            &HeaderMap::new(),
        );
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn read_route_dispatch_preserves_fixture_payloads() {
        let fixture = FixtureState::new(ProviderFixtureOptions::NATIVE);
        assert_eq!(
            get_route(&fixture, "/api/org"),
            Some(json!({"id":42,"name":"Fixture"}))
        );
        assert_eq!(
            get_route(&fixture, RULE_GROUP),
            Some(fixture.rule_group.clone())
        );
        assert_datasource_read_dispatch(&fixture);
        assert_eq!(
            get_route(
                &fixture,
                "/api/plugins/grafana-agento11y-app/resources/eval/rules"
            ),
            Some(json!({"items":[],"rows":[]}))
        );
        assert_eq!(get_route(&fixture, "/unknown"), None);
    }

    fn assert_datasource_read_dispatch(fixture: &FixtureState) {
        assert_eq!(
            get_route(fixture, "/api/datasources/uid/prom/health"),
            Some(json!({"status":"OK","message":PROVIDER_KEY}))
        );
        assert_eq!(
            get_route(fixture, "/api/datasources/uid/cw/resources/namespaces"),
            Some(json!([{"value":"fixture"}]))
        );
    }

    #[test]
    fn native_namespace_bootstrap_keeps_dashboard_and_notebook_routes_reachable() {
        let fixture = FixtureState::new(ProviderFixtureOptions::NATIVE);
        assert_eq!(
            get_route(&fixture, "/api/frontend/settings"),
            Some(json!({"namespace":NAMESPACE}))
        );
        let root = "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42";
        assert!(get_route(&fixture, &format!("{root}/dashboards/cpu")).is_some());
        assert!(get_route(&fixture, &format!("{root}/notebooks")).is_some());
        assert!(get_route(&fixture, &format!("{root}/notebooks/nb")).is_some());
    }

    #[test]
    fn datasource_projection_keeps_provider_types_and_rejects_unknown() {
        assert_eq!(datasource("prom")["type"], "prometheus");
        assert_eq!(datasource("cw")["type"], "cloudwatch");
        assert_eq!(datasource("loki")["name"], "Loki");
        assert!(datasource("unknown").is_null());
    }

    #[test]
    fn incident_rpc_routes_preserve_field_and_activity_shapes() {
        let path = "/api/plugins/grafana-irm-app/resources/api/v1/FieldsService.GetFields";
        assert!(incident_rpc(path, &Value::Null).unwrap()["fields"].is_array());
        let activity = "/api/plugins/grafana-irm-app/resources/api/v1/ActivityService.AddActivity";
        assert_eq!(
            incident_rpc(activity, &json!({"body":"note"})).unwrap()["activityItem"]["body"],
            "note"
        );
    }

    #[test]
    fn assistant_stream_keeps_crlf_framing_and_terminal_state() {
        let body = json!({"id":"request","params":{"message":{"parts":[{"text":"complete"}]}}});
        let complete = String::from_utf8(assistant_sse(&body)).unwrap();
        assert!(complete.contains("\r\n\r\n"));
        assert!(complete.contains("\"state\":\"completed\""));
        let incomplete =
            json!({"id":"request","params":{"message":{"parts":[{"text":"incomplete"}]}}});
        assert!(
            !String::from_utf8(assistant_sse(&incomplete))
                .unwrap()
                .contains("completed")
        );
    }

    #[test]
    fn query_fixture_preserves_cache_and_provider_failure_contracts() {
        let query = json!({"queries":[{"type":"logAction","subtype":"StartQuery"}]});
        assert_eq!(
            query_result(&query, &HeaderMap::new()).status(),
            StatusCode::BAD_REQUEST
        );
        let mut headers = HeaderMap::new();
        headers.insert("X-Cache-Skip", "true".parse().unwrap());
        assert_eq!(query_result(&query, &headers).status(), StatusCode::OK);
        let failure = json!({"queries":[{"expr":"fixture-error"}]});
        assert_eq!(
            query_result(&failure, &HeaderMap::new()).status(),
            StatusCode::OK
        );
    }
}
