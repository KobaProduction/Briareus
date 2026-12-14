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
    fn new(native: bool, external_oncall: bool) -> Self {
        Self {
            base: String::new(),
            native,
            external_oncall,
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
    async fn start(native: bool, external_oncall: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(FixtureState::new(native, external_oncall)));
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
async fn prepare_policy(path: &std::path::Path, all: bool) {
    use briareus_grafana_policy::{Policy, categories};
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
    let mut policy = Policy::core_read_only();
    if all {
        policy.enabled_categories = categories().iter().map(|cat| cat.to_string()).collect();
        policy.default_write_permission = briareus_grafana_policy::WritePermission::Allow;
    }
    let policy = policy.normalized().unwrap();
    sqlx::query("INSERT INTO tool_policy(id,revision,policy_json) VALUES(1,?1,?2)")
        .bind(policy.revision)
        .bind(serde_json::to_string(&policy).unwrap())
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
}
struct TestRuntime {
    _dir: tempfile::TempDir,
    provider: FixtureHttp,
    _child: ChildProcess,
    _owner: owner_pg::PgTestFixture,
    url: String,
}
impl TestRuntime {
    async fn start(all: bool, native: bool, external_oncall: bool, telemetry: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let policy = dir.path().join("grafana-policy.sqlite");
        prepare_policy(&policy, all).await;
        let provider = FixtureHttp::start(native, external_oncall).await;
        let owner = owner_pg::PgTestFixture::start(
            ProviderHand::Grafana,
            Some(owner_pg::Account {
                id: owner_pg::ACCOUNT_ID,
                alias: "fixture",
                base_url: &provider.url,
                credential: PROVIDER_KEY,
            }),
        )
        .await;
        let port = free_port();
        let log = std::fs::File::create(dir.path().join("grafana.log")).unwrap();
        let mut child = ChildProcess(
            Command::new(env!("CARGO_BIN_EXE_briareus-grafana"))
                .env_clear()
                .envs(owner.envs())
                .env("GRAFANA_DATABASE_BACKEND", "sqlite")
                .env("GRAFANA_SQLITE_PATH", &policy)
                .env("BRIAREUS_SERVICE_TOKEN", PANEL_KEY)
                .env("PORT", port.to_string())
                .env("BIND_HOST", "127.0.0.1")
                .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*")
                .env("RUST_MCP_DISCOVERY_ENABLED", "false")
                .env(
                    "OTEL_ENDPOINT",
                    if telemetry { provider.url.as_str() } else { "" },
                )
                .env(
                    "OTEL_BEARER_TOKEN",
                    if telemetry { "fixture-otel-token" } else { "" },
                )
                .env("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000")
                .env("OTEL_SERVICE_NAME", "briareus-grafana-fixture")
                .env("OTEL_NAMESPACE", "briareus")
                .env("DEPLOYMENT_ENVIRONMENT", "test")
                .stdout(Stdio::from(log.try_clone().unwrap()))
                .stderr(Stdio::from(log))
                .spawn()
                .unwrap(),
        );
        let url = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(14);
        loop {
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "Grafana status read failed"
            );
            if let Ok(response) = client.get(format!("{url}/health")).send().await
                && response.status().is_success()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Grafana fixture readiness failed"
            );
            sleep(Duration::from_millis(60)).await;
        }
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
    async fn connect_protocol(url: String, ui_extension: bool, protocol: &str) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(9))
            .build()
            .unwrap();
        let mut capabilities = json!({});
        if ui_extension {
            capabilities["extensions"] = json!({"io.modelcontextprotocol/ui":{}});
        }
        // 2026-07-28 uses per-request metadata and no initialize exchange.
        if protocol == "2026-07-28" {
            return Self {
                http,
                url,
                session: None,
                request_id: 2,
                capabilities,
                protocol_version: protocol.to_owned(),
            };
        }
        let response = http
            .post(&url)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":protocol,"capabilities":capabilities,
                    "clientInfo":{"name":"native-grafana-contract","version":"1"}}
            }))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "Grafana MCP initialization {}",
            response.status()
        );
        let session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let initialized = sse_json(&response.text().await.unwrap());
        assert_eq!(initialized["result"]["serverInfo"]["name"], "grafana");
        let protocol_version = initialized["result"]["protocolVersion"]
            .as_str()
            .expect("negotiated MCP protocol version")
            .to_owned();
        Self {
            http,
            url,
            session,
            request_id: 2,
            capabilities,
            protocol_version,
        }
    }
    async fn request(&mut self, method: &str, mut params: Value) -> Value {
        // Inline Streamable HTTP sessions require SEP-2575 client metadata
        // on every call; initialize-only declarations are insufficient.
        params
            .as_object_mut()
            .expect("MCP request params object")
            .insert(
                "_meta".into(),
                json!({
                    "io.modelcontextprotocol/protocolVersion":self.protocol_version,
                    "io.modelcontextprotocol/clientInfo":{
                        "name":"native-grafana-contract","version":"1"
                    },
                    "io.modelcontextprotocol/clientCapabilities":self.capabilities
                }),
            );
        let mut request = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", &self.protocol_version);
        if self.protocol_version == "2026-07-28" {
            request = request.header("Mcp-Method", method);
            if method == "tools/call" {
                request = request.header("Mcp-Name", params["name"].as_str().unwrap());
            } else if method == "resources/read" {
                request = request.header("Mcp-Name", params["uri"].as_str().unwrap());
            }
        }
        if let Some(session) = self.session.as_deref() {
            request = request.header("Mcp-Session-Id", session);
        }
        let id = self.request_id;
        self.request_id += 1;
        let response = request
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap();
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

#[tokio::test]
async fn restricted_tools_are_hidden_and_stale_calls_are_denied() {
    let fixture = TestRuntime::start(false, false, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let list = mcp.request("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools.len(),
        31,
        "enabled modules publish all read and write methods"
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == "grafana_query_prometheus")
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == "grafana_list_datasources")
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == "grafana_create_folder")
    );
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "grafana_query_loki_logs")
    );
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
        non_get_count(&fixture),
        0,
        "denied write must not reach provider"
    );
}

#[tokio::test]
async fn module_switch_hides_its_read_and_write_tools_but_not_other_modules() {
    use briareus_grafana_policy::{Policy, WritePermission};
    let fixture = TestRuntime::start(false, false, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let initial = mcp.request("tools/list", json!({})).await;
    assert_eq!(initial["result"]["tools"].as_array().unwrap().len(), 31);
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new().filename(fixture._dir.path().join("grafana-policy.sqlite")),
    )
    .await
    .unwrap();
    let mut policy = Policy::core_read_only();
    policy
        .enabled_categories
        .retain(|module| module != "Dashboard");
    policy.revision = 2;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    let hidden = mcp.request("tools/list", json!({})).await;
    let catalog = hidden["result"]["tools"].as_array().unwrap();
    assert!(
        !catalog
            .iter()
            .any(|tool| tool["name"] == "grafana_get_dashboard_by_uid")
    );
    assert!(
        !catalog
            .iter()
            .any(|tool| tool["name"] == "grafana_update_dashboard")
    );
    assert!(
        catalog
            .iter()
            .any(|tool| tool["name"] == "grafana_query_prometheus")
    );
    let stale = mcp
        .call("update_dashboard", account(json!({})), false)
        .await;
    assert!(stale.to_string().contains("Control Panel"));
    assert_eq!(non_get_count(&fixture), 0);
    policy
        .enabled_categories
        .extend(["Dashboard".to_owned(), "Loki".to_owned()]);
    policy.revision = 3;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    let shown = mcp.request("tools/list", json!({})).await;
    let catalog = shown["result"]["tools"].as_array().unwrap();
    assert!(
        catalog
            .iter()
            .any(|tool| tool["name"] == "grafana_get_dashboard_by_uid")
    );
    assert!(
        catalog
            .iter()
            .any(|tool| tool["name"] == "grafana_update_dashboard")
    );
    assert!(
        catalog
            .iter()
            .any(|tool| tool["name"] == "grafana_query_loki_logs")
    );
    // One explicit operation grant is independent of the global deny mode.
    policy
        .write_permissions
        .insert("grafana_create_folder".into(), WritePermission::Allow);
    policy.revision = 4;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    mcp.call(
        "create_folder",
        account(json!({"title":"per-tool-fixture", "confirm":true})),
        true,
    )
    .await;
    assert_eq!(non_get_count(&fixture), 1);
    mcp.call("update_dashboard", account(json!({})), false)
        .await;
    assert_eq!(
        non_get_count(&fixture),
        1,
        "unrelated write unexpectedly reached Grafana"
    );
    pool.close().await;
}

#[tokio::test]
async fn inline_write_only_requests_never_mutate_and_reads_need_no_approval() {
    use briareus_grafana_policy::Policy;
    let fixture = TestRuntime::start(false, false, false, false).await;
    let database = fixture._dir.path().join("grafana-policy.sqlite");
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(database))
        .await
        .unwrap();
    let mut policy = Policy::core_read_only();
    policy.default_write_permission = briareus_grafana_policy::WritePermission::Ask;
    policy.inline_approval_enabled = true;
    policy.inline_approval_minutes = 60;
    policy.revision = 2;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    // Without MCP Apps, Ask + Inline proposes an agent-level user turn.
    let mut mcp = McpClient::connect_protocol(fixture.mcp(), false, "2026-07-28").await;
    let catalog = mcp.request("tools/list", json!({})).await;
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 31);
    assert!(!tools.iter().any(|t| t["name"] == "grafana_finish_approval"));
    let resources = mcp.request("resources/list", json!({})).await;
    assert!(
        !resources["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == "ui://grafana/approval.html")
    );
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
    let proposed = mcp
        .request(
            "tools/call",
            json!({
                "name":"grafana_create_folder",
                "arguments":account(json!({"title":"not-created", "confirm":true}))
            }),
        )
        .await;
    assert_eq!(proposed["result"]["resultType"], "complete");
    assert_eq!(
        proposed["result"]["structuredContent"]["result"]["status"],
        "approval_required"
    );
    assert_eq!(
        proposed["result"]["structuredContent"]["result"]["approval_mode"],
        "inline"
    );
    assert_eq!(
        proposed["result"]["structuredContent"]["result"]["approval_minutes"],
        60
    );
    assert_eq!(
        proposed["result"]["structuredContent"]["result"]["policy_revision"],
        2
    );
    assert_eq!(
        proposed["result"]["structuredContent"]["result"]["executed"],
        false
    );
    assert_eq!(
        proposed["result"]["structuredContent"]["result"]["server_grant"],
        false
    );
    assert_eq!(non_get_count(&fixture), 0);
    policy.revision = 3; // Admin resets pending approvals.
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    let refreshed = mcp
        .request(
            "tools/call",
            json!({
                "name":"grafana_create_folder",
                "arguments":account(json!({"title":"still-not-created", "confirm":true}))
            }),
        )
        .await;
    assert_eq!(
        refreshed["result"]["structuredContent"]["result"]["policy_revision"],
        3
    );
    assert_eq!(non_get_count(&fixture), 0);
    pool.close().await;
}

#[tokio::test]
async fn ask_inline_keeps_mcp_apps_one_operation_consent() {
    use briareus_grafana_policy::Policy;
    let fixture = TestRuntime::start(false, false, false, false).await;
    let database = fixture._dir.path().join("grafana-policy.sqlite");
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(database))
        .await
        .unwrap();
    let mut policy = Policy::core_read_only();
    policy.default_write_permission = briareus_grafana_policy::WritePermission::Ask;
    policy.inline_approval_enabled = true;
    policy.inline_approval_minutes = 60;
    policy.revision = 2;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();

    let mut mcp = McpClient::connect_protocol(fixture.mcp(), false, "2026-07-28").await;
    mcp.capabilities["extensions"] = json!({"io.modelcontextprotocol/ui":{}});
    let catalog = mcp.request("tools/list", json!({})).await;
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 32, "{catalog}");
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
    assert!(
        resources["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == "ui://grafana/approval.html")
    );

    let pending = mcp
        .request(
            "tools/call",
            json!({
                "name":"grafana_create_folder",
                "arguments":account(json!({"title":"inline-app-approved","confirm":true}))
            }),
        )
        .await;
    assert_eq!(
        pending["result"]["structuredContent"]["result"]["status"],
        "approval_required"
    );
    assert_eq!(
        pending["result"]["structuredContent"]["result"]["executed"],
        false
    );
    assert_eq!(non_get_count(&fixture), 0);
    let nonce = pending["result"]["_meta"]["grafanaApproval"]["nonce"]
        .as_str()
        .unwrap();
    let approved = mcp
        .request(
            "tools/call",
            json!({
                "name":"grafana_finish_approval",
                "arguments":{"nonce":nonce,"decision":"approve"}
            }),
        )
        .await;
    assert_ne!(approved["result"]["isError"], true, "{approved}");
    assert_eq!(non_get_count(&fixture), 1);
    let replay = mcp
        .request(
            "tools/call",
            json!({
                "name":"grafana_finish_approval",
                "arguments":{"nonce":nonce,"decision":"approve"}
            }),
        )
        .await;
    assert_eq!(replay["result"]["isError"], true);
    assert_eq!(non_get_count(&fixture), 1);
    pool.close().await;
}

#[tokio::test]
async fn opted_in_approval_only_publishes_selected_dashboard_writes_and_binds_retry() {
    use briareus_grafana_policy::Policy;
    let fixture = TestRuntime::start(false, false, false, false).await;
    let database = fixture._dir.path().join("grafana-policy.sqlite");
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(database))
        .await
        .unwrap();
    let mut policy = Policy::core_read_only();
    policy.default_write_permission = briareus_grafana_policy::WritePermission::Ask;
    policy.revision = 2;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let mut mcp = McpClient::connect_protocol(fixture.mcp(), false, "2026-07-28").await;
    let list = mcp.request("tools/list", json!({})).await;
    let advertised = list["result"]["tools"].as_array().unwrap();
    assert_eq!(advertised.len(), 31);
    assert!(
        advertised
            .iter()
            .any(|t| t["name"] == "grafana_update_dashboard")
    );
    assert!(
        !advertised
            .iter()
            .any(|t| t["name"] == "grafana_query_loki_logs")
    );
    assert!(
        !advertised
            .iter()
            .any(|t| t["name"] == "grafana_create_annotation")
    );
    let args = account(json!({"title":"approved-synthetic", "confirm":true}));
    // A modern client without form elicitation must receive an actionable
    // standard tool denial; it must not receive input_required or reach Grafana.
    let unsupported = mcp
        .request(
            "tools/call",
            json!({"name":"grafana_create_folder","arguments":args}),
        )
        .await;
    assert_eq!(unsupported["result"]["isError"], true, "{unsupported}");
    assert!(unsupported.to_string().contains("does not advertise"));
    assert_eq!(non_get_count(&fixture), 0);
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
    let nonce = pending["result"]["requestState"].as_str().unwrap();
    assert_eq!(non_get_count(&fixture), 0);
    let approved = mcp
        .request(
            "tools/call",
            json!({
                "name":"grafana_create_folder", "arguments": args,
                "requestState":nonce,
                "inputResponses":{"approval":{"action":"accept","content":{"approved":true}}}
            }),
        )
        .await;
    assert_ne!(approved["result"]["isError"], true, "{approved}");
    assert_eq!(non_get_count(&fixture), 1);
    let replay = mcp
        .request(
            "tools/call",
            json!({
                "name":"grafana_create_folder", "arguments": args,
                "requestState":nonce,
                "inputResponses":{"approval":{"action":"accept","content":{"approved":true}}}
            }),
        )
        .await;
    assert_eq!(replay["result"]["isError"], true);
    assert_eq!(
        non_get_count(&fixture),
        1,
        "replayed consent reached Grafana provider"
    );
}

#[tokio::test]
async fn mcp_app_approval_requires_a_real_one_use_widget_challenge() {
    use briareus_grafana_policy::Policy;
    let fixture = TestRuntime::start(false, false, false, false).await;
    let database = fixture._dir.path().join("grafana-policy.sqlite");
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(database))
        .await
        .unwrap();
    let mut policy = Policy::core_read_only();
    policy.default_write_permission = briareus_grafana_policy::WritePermission::Ask;
    policy.revision = 2;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    let mut mcp = McpClient::connect_protocol(fixture.mcp(), false, "2026-07-28").await;
    mcp.capabilities["extensions"] = json!({"io.modelcontextprotocol/ui":{}});
    let catalog = mcp.request("tools/list", json!({})).await;
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 32, "{catalog}");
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
    assert!(
        resources["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == "ui://grafana/approval.html")
    );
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

    let call = |title| {
        json!({"name":"grafana_create_folder",
        "arguments":account(json!({"title":title,"confirm":true}))})
    };
    let pending = mcp.request("tools/call", call("approved-synthetic")).await;
    assert_eq!(
        pending["result"]["structuredContent"]["result"]["executed"],
        false
    );
    assert_eq!(
        pending["result"]["structuredContent"]["result"]["status"],
        "approval_required"
    );
    assert_eq!(non_get_count(&fixture), 0);
    // The nonce and safe target preview are widget-only metadata.
    let preview = pending["result"]["_meta"]["grafanaApproval"]["preview"]
        .as_array()
        .unwrap();
    assert!(
        preview
            .iter()
            .any(|field| field["label"] == "Название" && field["value"] == "approved-synthetic")
    );
    let nonce = pending["result"]["_meta"]["grafanaApproval"]["nonce"]
        .as_str()
        .unwrap();
    assert!(!pending["result"]["content"].to_string().contains(nonce));
    assert!(
        !pending["result"]["structuredContent"]
            .to_string()
            .contains(nonce)
    );
    let helper_call = |nonce: &str, decision: &str| {
        json!({
            "name":"grafana_finish_approval",
            "arguments":{"nonce":nonce,"decision":decision}
        })
    };
    let mut no_app = McpClient::connect_protocol(fixture.mcp(), false, "2026-07-28").await;
    let no_app_approval = no_app
        .request("tools/call", helper_call(nonce, "approve"))
        .await;
    assert_eq!(no_app_approval["result"]["isError"], true);
    assert_eq!(non_get_count(&fixture), 0);
    let bad = mcp
        .request("tools/call", helper_call("grafana_missing", "approve"))
        .await;
    assert_eq!(bad["result"]["isError"], true);
    let allowed = mcp
        .request("tools/call", helper_call(nonce, "approve"))
        .await;
    assert_ne!(allowed["result"]["isError"], true, "{allowed}");
    assert_eq!(non_get_count(&fixture), 1);
    let replay = mcp
        .request("tools/call", helper_call(nonce, "approve"))
        .await;
    assert_eq!(replay["result"]["isError"], true);
    assert_eq!(non_get_count(&fixture), 1);

    let cancelled = mcp.request("tools/call", call("cancelled-synthetic")).await;
    let nonce = cancelled["result"]["_meta"]["grafanaApproval"]["nonce"]
        .as_str()
        .unwrap();
    let decline = mcp
        .request("tools/call", helper_call(nonce, "decline"))
        .await;
    assert_eq!(
        decline["result"]["structuredContent"]["status"],
        "cancelled"
    );
    assert_eq!(non_get_count(&fixture), 1);
    let no_replay = mcp
        .request("tools/call", helper_call(nonce, "approve"))
        .await;
    assert_eq!(no_replay["result"]["isError"], true);

    let pending = mcp.request("tools/call", call("stale-synthetic")).await;
    let nonce = pending["result"]["_meta"]["grafanaApproval"]["nonce"]
        .as_str()
        .unwrap();
    policy.revision = 3;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    let stale = mcp
        .request("tools/call", helper_call(nonce, "approve"))
        .await;
    assert_eq!(stale["result"]["isError"], true);
    assert_eq!(non_get_count(&fixture), 1, "stale approval reached Grafana");
    pool.close().await;
}

#[tokio::test]
async fn module_switch_changes_read_and_write_visibility_without_changing_write_rights() {
    use briareus_grafana_policy::Policy;
    let fixture = TestRuntime::start(false, false, false, false).await;
    let database = fixture._dir.path().join("grafana-policy.sqlite");
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let before = mcp.request("tools/list", json!({})).await;
    let tools = before["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 31);
    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "grafana_update_dashboard")
    );
    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "grafana_get_dashboard_by_uid")
    );
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(database))
        .await
        .unwrap();
    let mut policy = Policy::core_read_only();
    policy
        .enabled_categories
        .retain(|module| module != "Dashboard");
    policy.revision += 1;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    let hidden = mcp.request("tools/list", json!({})).await;
    let hidden_tools = hidden["result"]["tools"].as_array().unwrap();
    assert_eq!(hidden_tools.len(), 24);
    assert!(
        !hidden_tools
            .iter()
            .any(|t| t["name"] == "grafana_update_dashboard")
    );
    assert!(
        !hidden_tools
            .iter()
            .any(|t| t["name"] == "grafana_get_dashboard_by_uid")
    );
    let stale = mcp
        .call(
            "create_folder",
            account(json!({"title":"blocked", "confirm":true})),
            false,
        )
        .await;
    assert!(stale.to_string().contains("disabled"));
    assert_eq!(non_get_count(&fixture), 0);
    policy.enabled_categories.push("Dashboard".into());
    policy.enabled_categories.push("Snapshot".into());
    policy.disabled_tools.push("grafana_create_snapshot".into());
    policy.revision += 1;
    sqlx::query("UPDATE tool_policy SET policy_json=?1, revision=?2 WHERE id=1")
        .bind(serde_json::to_string(&policy).unwrap())
        .bind(policy.revision)
        .execute(&pool)
        .await
        .unwrap();
    let resumed = mcp.request("tools/list", json!({})).await;
    let list = resumed["result"]["tools"].as_array().unwrap();
    assert_eq!(list.len(), 35);
    assert!(list.iter().any(|t| t["name"] == "grafana_get_snapshot"));
    assert!(list.iter().any(|t| t["name"] == "grafana_create_snapshot"));
    // Tool-level execution exclusion never becomes a catalog exclusion.
    let rejected = mcp
        .call("create_snapshot", account(json!({"name":"blocked"})), false)
        .await;
    assert!(rejected.to_string().contains("disabled"));
    assert_eq!(non_get_count(&fixture), 0);
    pool.close().await;
}

#[tokio::test]
async fn grafana_synthetic_policy_and_mcp_wire_smoke() {
    let fixture = TestRuntime::start(true, false, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let catalog = mcp.request("tools/list", json!({})).await;
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 145);
    let registered: BTreeSet<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(registered.len(), 145);
    assert!(registered.contains("grafana_get_datasource"));
    assert!(registered.contains("grafana_create_folder"));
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

#[tokio::test]
async fn grafana_all_legacy_read_owners_preserve_provider_wire_contracts() {
    let fixture = TestRuntime::start(true, false, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let a = account(json!({}));
    let d = account(json!({"uid":"cpu"}));
    let prom = account(json!({"datasourceUid":"prom"}));
    let loki = account(json!({"datasourceUid":"loki"}));
    let window = json!({"start":"2026-12-01T00:00:00Z","end":"2026-12-01T01:00:00Z"});
    let time = json!({"startTime":"2026-12-01T00:00:00Z","endTime":"2026-12-01T01:00:00Z"});
    let mut cases: Vec<(&str, Value)> = vec![
        ("sources", json!({})),
        ("connection", a.clone()),
        ("search_dashboards", a.clone()),
        ("search_folders", a.clone()),
        ("get_dashboard_by_uid", d.clone()),
        (
            "get_dashboard_by_uid",
            account(json!({"uid":"cpu","version":3})),
        ),
        ("get_dashboard_summary", d.clone()),
        ("get_dashboard_panel_queries", d.clone()),
        (
            "get_dashboard_property",
            account(json!({"uid":"cpu","jsonPath":"$.panels[0].title"})),
        ),
        ("list_dashboard_versions", d.clone()),
        ("list_datasources", a.clone()),
        ("get_datasource", account(json!({"uid":"prom"}))),
        ("get_datasource", account(json!({"name":"Prometheus"}))),
        (
            "check_datasources_health",
            account(json!({"uids":["prom"]})),
        ),
        ("list_alert_rules", a.clone()),
        ("get_annotations", a.clone()),
        ("get_annotation_tags", a.clone()),
        ("list_snapshots", a.clone()),
        ("get_snapshot", account(json!({"key":"snap"}))),
        ("list_prometheus_label_names", prom.clone()),
        (
            "list_prometheus_label_values",
            account(json!({"datasourceUid":"prom","labelName":"job"})),
        ),
        ("list_prometheus_metric_names", prom.clone()),
        ("list_prometheus_metric_metadata", prom.clone()),
        ("list_loki_label_names", loki.clone()),
        (
            "list_loki_label_values",
            account(json!({"datasourceUid":"loki","labelName":"app"})),
        ),
        (
            "query_loki_stats",
            account(json!({"datasourceUid":"loki","logql":"{app=\"api\"}"})),
        ),
        (
            "query_loki_patterns",
            account(json!({"datasourceUid":"loki","logql":"{app=\"api\"}"})),
        ),
        (
            "search_tempo_traces",
            account(
                json!({"datasourceUid":"tempo","start":window["start"],"end":window["end"],"query":"{}"}),
            ),
        ),
        (
            "get_tempo_trace",
            account(json!({"datasourceUid":"tempo","trace_id":"a".repeat(32)})),
        ),
        (
            "list_tempo_attribute_names",
            account(
                json!({"datasourceUid":"tempo","start":window["start"],"end":window["end"],"scope":"resource"}),
            ),
        ),
        (
            "list_tempo_attribute_values",
            account(
                json!({"datasourceUid":"tempo","start":window["start"],"end":window["end"],"name":"resource.service.name"}),
            ),
        ),
        (
            "query_tempo_metrics",
            account(
                json!({"datasourceUid":"tempo","start":window["start"],"end":window["end"],"query":"{} | rate()"}),
            ),
        ),
        (
            "query_prometheus",
            account(
                json!({"datasourceUid":"prom","startTime":time["startTime"],"endTime":time["endTime"],"expr":"up","stepSeconds":60}),
            ),
        ),
        (
            "query_loki_logs",
            account(json!({"datasourceUid":"loki","logql":"{app=\"api\"}","limit":10})),
        ),
        ("alerting_rules_read", account(json!({"operation":"list"}))),
        (
            "alerting_rules_read",
            account(json!({"operation":"get","rule_uid":"rule"})),
        ),
        (
            "alerting_rules_read",
            account(json!({"operation":"versions","rule_uid":"rule"})),
        ),
        (
            "alerting_manage_routing",
            account(json!({"operation":"get_notification_policies"})),
        ),
        (
            "alerting_manage_routing",
            account(json!({"operation":"get_contact_points"})),
        ),
        (
            "alerting_manage_routing",
            account(json!({"operation":"get_contact_point","contact_point_title":"ops"})),
        ),
        (
            "alerting_manage_routing",
            account(json!({"operation":"get_time_intervals"})),
        ),
        (
            "alerting_manage_routing",
            account(json!({"operation":"get_time_interval","time_interval_name":"weekend"})),
        ),
        (
            "alerting_silences_read",
            account(json!({"operation":"list","rule_uid":"rule"})),
        ),
        (
            "alerting_silences_read",
            account(json!({"operation":"get","silence_id":"silence"})),
        ),
        ("list_teams", a.clone()),
        ("list_users_by_org", a.clone()),
        ("list_all_roles", a.clone()),
        ("get_role_details", account(json!({"roleUID":"role"}))),
        ("get_role_assignments", account(json!({"roleUID":"role"}))),
        ("list_user_roles", account(json!({"userIds":[2]}))),
        ("list_team_roles", account(json!({"teamIds":[1]}))),
        (
            "get_resource_permissions",
            account(json!({"resource":"dashboards","resourceId":"cpu"})),
        ),
        (
            "get_resource_description",
            account(json!({"resourceType":"dashboards"})),
        ),
        ("user_info", a.clone()),
        ("get_plugin", account(json!({"pluginId":"prometheus"}))),
        ("get_plugin", account(json!({"pluginId":"not-installed"}))),
        (
            "generate_deeplink",
            account(json!({"resourceType":"panel","dashboardUid":"cpu","panelId":1})),
        ),
        (
            "query_graphite",
            account(json!({"datasourceUid":"graphite","target":"cpu"})),
        ),
        (
            "query_graphite_density",
            account(json!({"datasourceUid":"graphite","target":"cpu"})),
        ),
        (
            "list_graphite_metrics",
            account(json!({"datasourceUid":"graphite"})),
        ),
        (
            "list_graphite_tags",
            account(json!({"datasourceUid":"graphite"})),
        ),
    ];
    let cloudwatch = account(json!({
        "datasourceUid":"cw","region":"us-east-1","namespace":"AWS/EC2",
        "metricName":"CPUUtilization","dimensionKey":"InstanceId","logGroupName":"logs"
    }));
    for suffix in [
        "namespaces",
        "metrics",
        "dimensions",
        "dimension_values",
        "log_groups",
        "log_group_fields",
    ] {
        cases.push((
            match suffix {
                "namespaces" => "list_cloudwatch_namespaces",
                "metrics" => "list_cloudwatch_metrics",
                "dimensions" => "list_cloudwatch_dimensions",
                "dimension_values" => "list_cloudwatch_dimension_values",
                "log_groups" => "list_cloudwatch_log_groups",
                _ => "list_cloudwatch_log_group_fields",
            },
            cloudwatch.clone(),
        ));
    }
    let gcl = account(json!({
        "datasourceUid":"gcl","projectId":"project","bucketId":"global/buckets/_Default"
    }));
    for tool in [
        "list_cloud_logging_projects",
        "list_cloud_logging_buckets",
        "list_cloud_logging_views",
    ] {
        cases.push((tool, gcl.clone()));
    }
    let pyro = account(json!({"data_source_uid":"pyro"}));
    cases.extend([
        ("list_pyroscope_label_names",pyro.clone()),
        ("list_pyroscope_label_values",account(json!({"data_source_uid":"pyro","name":"service_name"}))),
        ("list_pyroscope_profile_types",pyro.clone()),
        ("query_cloudwatch",account(json!({"datasourceUid":"cw","region":"us-east-1","namespace":"AWS/EC2","metricName":"CPUUtilization"}))),
        ("query_cloud_logging",gcl),
        ("query_pyroscope",account(json!({"data_source_uid":"pyro","profile_type":"process_cpu:cpu:nanoseconds:cpu:nanoseconds"}))),
        ("list_dbo11y_instances",a.clone()),
        ("get_dbo11y_instance",account(json!({"server_id":"db","query_id":"q"}))),
        ("get_dbo11y_instance_detail",account(json!({"server_id":"db","query_id":"q","operation":"sessions"}))),
        ("get_dbo11y_instance_detail",account(json!({"server_id":"db","query_id":"q","operation":"wait_events"}))),
        ("list_dbo11y_top_queries",account(json!({"server_id":"db","query_id":"q"}))),
    ]);
    for operation in [
        "samples",
        "explain_plan",
        "wait_events",
        "schema",
        "timeline",
    ] {
        cases.push((
            "get_dbo11y_query_detail",
            account(json!({"server_id":"db","query_id":"q","operation":operation})),
        ));
    }
    cases.extend([
        ("list_dbo11y_recommendations",a.clone()),
        ("query_prometheus_histogram",account(json!({"datasourceUid":"prom","metric":"latency","percentile":95}))),
        ("get_tempo_traceql_docs",account(json!({"topic":"metrics"}))),
        ("list_notebooks",a.clone()),
        ("search_notebooks",account(json!({"query":"Notebook"}))),
        ("get_notebook_by_uid",account(json!({"uid":"nb"}))),
        ("list_provisioning_repositories",a.clone()),
        ("validate_provisioning_file",account(json!({"repo":"repo","path":"folder/dashboard.json"}))),
        ("query_azure_log_analytics",account(json!({"datasourceUid":"azure","query":"Logs | project Message",
            "resources":["/subscriptions/sub/resourceGroups/rg/providers/Microsoft.OperationalInsights/workspaces/ws"]}))),
        ("query_azure_resource_graph",account(json!({"datasourceUid":"azure","query":"resources | project name"}))),
        ("query_azure_monitor_metrics",account(json!({"datasourceUid":"azure",
            "resourceId":"/subscriptions/sub/resourceGroups/rg/providers/Microsoft.Compute/virtualMachines/vm",
            "metricName":"CPU","aggregation":"Average","timeGrain":"PT1M"}))),
        ("search_xray_traces",account(json!({"datasourceUid":"xray"}))),
        ("get_xray_trace",account(json!({"datasourceUid":"xray","traceId":"1-5759e988-bd862e3fe1be46a994272793"}))),
        ("query_quickwit",account(json!({"datasourceUid":"qw","query":"severity:ERROR"}))),
    ]);
    let expected: BTreeSet<_> = cases.iter().map(|(name, _)| name.to_string()).collect();
    assert!(expected.contains("list_notebooks") && expected.contains("query_graphite_density"));
    for (name, args) in &cases {
        let response = mcp.call(name, args.clone(), true).await;
        assert!(
            !response.to_string().contains(PROVIDER_KEY),
            "Grafana provider credential leaked through {name}"
        );
    }
    let requests = captured_requests(&fixture);
    assert!(requests.iter().any(|r| {
        r.path
            .contains("/api/datasources/uid/prom/resources/api/v1/label/job/values")
    }));
    assert!(requests.iter().any(|r| {
        r.path
            .contains("/api/datasources/proxy/uid/prom/api/v1/label/job/values")
    }));
    assert!(requests.iter().any(|r| {
        r.path
            .contains("/api/datasources/uid/loki/resources/label/app/values")
    }));
    let posts: Vec<_> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/ds/query")
        .collect();
    assert_eq!(posts[1].body["queries"][0]["intervalMs"], 60000);
    assert_eq!(posts[1].body["queries"][0]["expr"], "up");
    assert_eq!(posts[2].body["queries"][0]["maxLines"], 10);
    mcp.call(
        "query_prometheus",
        account(json!({"datasourceUid":"prom",
        "startTime":time["startTime"],"endTime":time["endTime"],
        "expr":"fixture-error","stepSeconds":60})),
        false,
    )
    .await;
    let before = captured_requests(&fixture).len();
    mcp.call(
        "get_dashboard_by_uid",
        account(json!({"uid":"../bad"})),
        false,
    )
    .await;
    assert_eq!(captured_requests(&fixture).len(), before);
}

#[tokio::test]
async fn grafana_all_legacy_write_owners_require_confirmation_and_validate_payloads() {
    let fixture = TestRuntime::start(true, false, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let classic = json!({"title":"CPU","uid":"cpu","version":4,"id":7});
    let rule = json!({
        "title":"CPU", "rule_group":"ops", "folder_uid":"ops", "condition":"A",
        "data":[{"datasourceUid":"prom","model":{"expr":"up"}}],
        "no_data_state":"NoData","exec_err_state":"Error","for":"5m","org_id":1
    });
    let starts_at = (chrono::Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    let ends_at = (chrono::Utc::now() + chrono::Duration::minutes(70)).to_rfc3339();
    let silence = json!({
        "matchers":[{"name":"severity","value":"critical"}],
        "starts_at":starts_at,
        "ends_at":ends_at, "comment":"fixture maintenance"
    });
    let cases: Vec<(&str, Value, &str, &str)> = vec![
        (
            "update_dashboard",
            account(json!({"folderUid":"ops","dashboard":classic})),
            "POST",
            "/api/dashboards/db",
        ),
        (
            "update_dashboard",
            account(
                json!({"uid":"cpu","operations":[{"op":"replace","path":"$.panels[0].title","value":"Load"}]}),
            ),
            "POST",
            "/api/dashboards/db",
        ),
        (
            "create_folder",
            account(json!({"title":"Operations","parentUid":"ops"})),
            "POST",
            "/api/folders",
        ),
        (
            "create_annotation",
            account(json!({"text":"deploy","dashboardUid":"cpu"})),
            "POST",
            "/api/annotations",
        ),
        (
            "update_annotation",
            account(json!({"id":12,"text":"changed"})),
            "PATCH",
            "/api/annotations/12",
        ),
        (
            "delete_annotation",
            account(json!({"id":12})),
            "DELETE",
            "/api/annotations/12",
        ),
        (
            "create_snapshot",
            account(json!({"dashboard":classic})),
            "POST",
            "/api/snapshots",
        ),
        (
            "delete_snapshot",
            account(json!({"key":"snap"})),
            "DELETE",
            "/api/snapshots/snap",
        ),
        (
            "alerting_rules_write",
            account(
                json!({"operation":"create","title":rule["title"],"rule_group":rule["rule_group"],"folder_uid":rule["folder_uid"],"condition":rule["condition"],"data":rule["data"],"no_data_state":rule["no_data_state"],"exec_err_state":rule["exec_err_state"],"for":rule["for"],"org_id":1}),
            ),
            "POST",
            "/api/v1/provisioning/alert-rules",
        ),
        (
            "alerting_rules_write",
            account(
                json!({"operation":"update","rule_uid":"rule","title":rule["title"],"rule_group":rule["rule_group"],"folder_uid":rule["folder_uid"],"condition":rule["condition"],"data":rule["data"],"no_data_state":rule["no_data_state"],"exec_err_state":rule["exec_err_state"],"for":rule["for"],"org_id":1}),
            ),
            "PUT",
            "/api/v1/provisioning/alert-rules/rule",
        ),
        (
            "alerting_rules_write",
            account(json!({"operation":"delete","rule_uid":"rule"})),
            "DELETE",
            "/api/v1/provisioning/alert-rules/rule",
        ),
        (
            "alerting_routing_write",
            account(
                json!({"operation":"create_contact_point","name":"ops","type":"webhook","settings":{"url":PROVIDER_KEY}}),
            ),
            "POST",
            "/api/v1/provisioning/contact-points",
        ),
        (
            "alerting_silences_write",
            account(
                json!({"operation":"create","matchers":silence["matchers"],"starts_at":silence["starts_at"],"ends_at":silence["ends_at"],"comment":silence["comment"]}),
            ),
            "POST",
            "/api/alertmanager/grafana/api/v2/silences",
        ),
        (
            "alerting_silences_write",
            account(
                json!({"operation":"update","silence_id":"silence","matchers":silence["matchers"],"starts_at":silence["starts_at"],"ends_at":silence["ends_at"],"comment":silence["comment"]}),
            ),
            "POST",
            "/api/alertmanager/grafana/api/v2/silences",
        ),
        (
            "alerting_silences_write",
            account(json!({"operation":"delete","silence_id":"silence"})),
            "DELETE",
            "/api/alertmanager/grafana/api/v2/silence/silence",
        ),
    ];
    let mut tested = BTreeSet::new();
    for (name, args, method, path) in cases {
        let count = non_get_count(&fixture);
        mcp.call(name, args.clone(), false).await;
        assert_eq!(
            non_get_count(&fixture),
            count,
            "{name} mutated provider without confirmation"
        );
        let mut confirmed = args;
        confirmed["confirm"] = json!(true);
        mcp.call(name, confirmed, true).await;
        let calls = captured_requests(&fixture);
        let executed = calls.last().expect("provider mutation");
        assert_eq!(executed.method, method, "method for {name}");
        assert_eq!(executed.path, path, "endpoint for {name}");
        if name == "update_dashboard" {
            assert_eq!(executed.body["overwrite"], false);
            assert_eq!(executed.body["folderUid"], "ops");
        }
        tested.insert(name);
    }
    assert_eq!(tested.len(), 10, "missing write operation categories");
    let denied: Vec<(&str, Value)> = vec![
        (
            "alerting_rules_write",
            account(
                json!({"operation":"create","title":"CPU","rule_group":"ops","folder_uid":"ops","condition":"MISSING","data":rule["data"],"no_data_state":"NoData","exec_err_state":"Error","for":"5m","org_id":1}),
            ),
        ),
        (
            "alerting_silences_write",
            account(
                json!({"operation":"create","silence_id":"silence","matchers":silence["matchers"],"starts_at":silence["starts_at"],"ends_at":silence["ends_at"],"comment":"fixture maintenance"}),
            ),
        ),
        (
            "alerting_silences_write",
            account(
                json!({"operation":"create","matchers":[],"starts_at":silence["starts_at"],"ends_at":silence["ends_at"],"comment":"fixture maintenance"}),
            ),
        ),
        (
            "alerting_rules_write",
            account(
                json!({"operation":"create","title":"CPU","rule_group":"ops","folder_uid":"ops","condition":"A","data":rule["data"],"no_data_state":"NoData","exec_err_state":"Error","for":"5m","org_id":1,"managed_by":"datasource"}),
            ),
        ),
    ];
    for (name, mut args) in denied {
        args["confirm"] = json!(true);
        let count = non_get_count(&fixture);
        mcp.call(name, args, false).await;
        assert_eq!(
            non_get_count(&fixture),
            count,
            "invalid {name} reached upstream"
        );
    }
}

#[tokio::test]
async fn grafana_native_datasource_and_dashboard_v2_enforce_schemas_and_revisions() {
    let fixture = TestRuntime::start(true, true, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let a = account(json!({"uid":"cpu"}));
    let dashboard = mcp.call("get_dashboard_by_uid", a.clone(), true).await;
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
    let summary = mcp.call("get_dashboard_summary", a.clone(), true).await;
    assert_eq!(result(&summary)["result"]["panelCount"], 1);
    let queries = mcp
        .call(
            "get_dashboard_panel_queries",
            account(json!({"uid":"cpu","panelId":1})),
            true,
        )
        .await;
    assert_eq!(result(&queries)["result"][0]["query"], "up");
    let requests = non_get_count(&fixture);
    mcp.call(
        "update_dashboard",
        account(json!({"dashboard":{
        "uid":"cpu","id":7,"version":4,"title":"classic"
    },"confirm":true,"folderUid":"ops"})),
        false,
    )
    .await;
    assert_eq!(
        non_get_count(&fixture),
        requests,
        "classic dashboard must not overwrite v2"
    );
    let update = account(
        json!({"uid":"cpu","operations":[{"op":"replace","path":"$.title","value":"Native updated"}],"confirm":true}),
    );
    mcp.call("update_dashboard", update.clone(), true).await;
    let put = captured_requests(&fixture).last().unwrap().clone();
    assert_eq!(put.method, "PUT");
    assert_eq!(put.body["metadata"]["resourceVersion"], "123");
    assert_eq!(
        put.body["metadata"]["annotations"]["grafana.app/folder"],
        "ops"
    );
    assert_eq!(put.body["spec"]["layout"]["kind"], "AutoGridLayout");
    assert_eq!(put.body["spec"]["title"], "Native updated");
    let mut conflict = update;
    conflict["operations"][0]["value"] = json!("conflict");
    mcp.call("update_dashboard", conflict, false).await;
    let create = account(json!({"uid":"new","dashboard":{
        "title":"New native","layout":{"kind":"AutoGridLayout"},"elements":{}
    },"folderUid":"ops"}));
    mcp.call("update_dashboard", create.clone(), false).await;
    let mut approved = create;
    approved["confirm"] = json!(true);
    let created = mcp.call("update_dashboard", approved.clone(), true).await;
    assert_eq!(result(&created)["result"]["uid"], "new");
    assert_eq!(captured_requests(&fixture).last().unwrap().method, "POST");
    let create_ds = account(json!({"type":"prometheus","name":"New",
        "fields":{"url":"http://prometheus:9090","httpMethod":"POST"}}));
    let update_ds = account(json!({"uid":"prom","name":"Renamed"}));
    for (name, args) in [
        ("create_datasource", create_ds.clone()),
        ("update_datasource", update_ds.clone()),
    ] {
        let response = mcp.call(name, args.clone(), true).await;
        assert!(response.to_string().contains("schema"));
        assert!(!response.to_string().contains("basicAuthPassword"));
        let mut reviewed = args;
        reviewed["schemaReviewed"] = json!(true);
        mcp.call(name, reviewed.clone(), false).await;
        reviewed["confirm"] = json!(true);
        mcp.call(name, reviewed, true).await;
    }
    let changes = captured_requests(&fixture);
    assert!(changes.iter().any(|r| r.method == "POST"
        && r.path == "/api/datasources"
        && r.body["jsonData"]["httpMethod"] == "POST"));
    assert!(changes.iter().any(|r| r.method == "PUT"
        && r.path == "/api/datasources/uid/prom"
        && r.body["version"] == 4));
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
    let mut different = update_ds;
    different["url"] = json!("http://different:9090");
    different["schemaReviewed"] = json!(true);
    different["confirm"] = json!(true);
    mcp.call("update_datasource", different, false).await;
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
fn telemetry_records(
    envelopes: &[CollectorEnvelope],
) -> (Vec<OtlpSpan>, Vec<OtlpLog>, Vec<OtlpMetric>) {
    use prost::Message;
    let mut spans = Vec::new();
    let mut logs = Vec::new();
    let mut metrics = Vec::new();
    for captured in envelopes {
        match captured.path.as_str() {
            "/v1/traces" => spans.extend(
                OtlpTraceExport::decode(captured.body.as_slice())
                    .unwrap()
                    .resource_spans
                    .into_iter()
                    .flat_map(|r| r.scope_spans)
                    .flat_map(|s| s.spans),
            ),
            "/v1/logs" => logs.extend(
                OtlpLogExport::decode(captured.body.as_slice())
                    .unwrap()
                    .resource_logs
                    .into_iter()
                    .flat_map(|r| r.scope_logs)
                    .flat_map(|s| s.log_records),
            ),
            "/v1/metrics" => metrics.extend(
                OtlpMetricExport::decode(captured.body.as_slice())
                    .unwrap()
                    .resource_metrics
                    .into_iter()
                    .flat_map(|r| r.scope_metrics)
                    .flat_map(|s| s.metrics),
            ),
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

#[tokio::test]
async fn grafana_caller_rejections_provider_errors_and_child_spans_are_correlated() {
    let fixture = TestRuntime::start(false, false, false, true).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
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
    let rejected = mcp
        .call(
            "create_folder",
            account(json!({"title":"not-created","confirm":true})),
            false,
        )
        .await;
    assert!(rejected.to_string().contains("disabled"));
    assert_eq!(
        non_get_count(&fixture),
        0,
        "disabled writes must not reach provider"
    );
    let deadline = Instant::now() + Duration::from_secs(14);
    loop {
        let captured = fixture.provider.state.lock().unwrap().telemetry.clone();
        let (spans, logs, metrics) = telemetry_records(&captured);
        let parent = spans.iter().find(|s| {
            s.name == "mcp.tool.grafana_get_datasource"
                && s.status.as_ref().is_some_and(|v| v.code == 2)
        });
        let rejected_span = spans
            .iter()
            .find(|s| s.name == "mcp.tool.grafana_create_folder");
        let error = logs.iter().find(|l| l.severity_text == "ERROR");
        let warning = logs.iter().find(|l| l.severity_text == "WARNING");
        let names: BTreeSet<_> = metrics.iter().map(|m| m.name.as_str()).collect();
        let metrics_ok = [
            "mcp.tool.calls",
            "mcp.tool.errors",
            "mcp.tool.rejections",
            "mcp.tool.duration",
        ]
        .iter()
        .all(|n| names.contains(n));
        if let (Some(parent), Some(rejected), Some(error), Some(warning)) =
            (parent, rejected_span, error, warning)
            && metrics_ok
        {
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
            assert_eq!(error.trace_id, parent.trace_id);
            assert_eq!(error.span_id, parent.span_id);
            assert_eq!(string_attr(&error.attributes, "error.type"), Some("500"));
            assert_eq!(warning.trace_id, rejected.trace_id);
            assert_eq!(warning.span_id, rejected.span_id);
            assert_ne!(rejected.status.as_ref().map(|v| v.code), Some(2));
            assert_eq!(
                string_attr(&warning.attributes, "mcp.outcome"),
                Some("caller_rejected")
            );
            assert_eq!(
                logs.iter().filter(|l| l.severity_text == "ERROR").count(),
                1
            );
            assert_eq!(
                logs.iter().filter(|l| l.severity_text == "WARNING").count(),
                1
            );
            for record in &captured {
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
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Grafana traces/logs/metrics failed correlated export: spans={} logs={} metrics={names:?}",
            spans.len(),
            logs.len()
        );
        sleep(Duration::from_millis(75)).await;
    }
}

#[tokio::test]
async fn grafana_agent_helpers_ui_extension_and_assistant_are_owner_scoped() {
    let fixture = TestRuntime::start(true, false, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let a = account(json!({}));
    let cases: Vec<(&str, Value)> = vec![
        (
            "agento11y_manage_conversations",
            json!({"operation":"list"}),
        ),
        (
            "agento11y_manage_conversations",
            json!({"operation":"search"}),
        ),
        (
            "agento11y_manage_generations",
            json!({"operation":"get","generation_id":"g"}),
        ),
        (
            "agento11y_manage_agents",
            json!({"operation":"get","agent_name":"agent"}),
        ),
        (
            "agento11y_manage_evaluators",
            json!({"operation":"list_evaluators"}),
        ),
        (
            "agento11y_manage_eval_rules",
            json!({"operation":"list_rules"}),
        ),
        (
            "agento11y_manage_eval_collections",
            json!({"operation":"list_collections"}),
        ),
        ("agento11y_manage_experiments", json!({"operation":"list"})),
        (
            "agento11y_manage_test_suites",
            json!({"operation":"list_suites"}),
        ),
        ("get_query_examples", json!({"datasourceType":"prometheus"})),
        (
            "suggest_loki_alloy_label_config",
            json!({"approvedLabels":["job"]}),
        ),
        (
            "get_assertions",
            json!({"entityType":"Service","entityName":"api","startTime":"now-1h","endTime":"now"}),
        ),
        (
            "run_panel_query",
            json!({"dashboardUid":"cpu","panelIds":[1]}),
        ),
    ];
    assert_eq!(cases.len(), 13, "agent-related read tool coverage");
    for (name, args) in cases {
        let mut target = a.clone();
        target
            .as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        mcp.call(name, target, true).await;
    }
    mcp.call(
        "agento11y_manage_evaluators",
        account(json!({"operation":"create"})),
        false,
    )
    .await;
    assert!(
        captured_requests(&fixture)
            .iter()
            .all(|r| !matches!(r.method.as_str(), "PUT" | "DELETE" | "PATCH"))
    );
    let before = captured_requests(&fixture).len();
    let arguments = account(json!({
        "toolName":"query_prometheus",
        "arguments":{"datasourceUid":"prom","expr":"up","queryType":"instant"}
    }));
    mcp.call("render_grafana_app", arguments.clone(), false)
        .await;
    assert_eq!(
        captured_requests(&fixture).len(),
        before,
        "UI without extension executed provider call"
    );
    let mut ui = McpClient::connect(fixture.mcp(), true).await;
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
    let listing = ui.request("tools/list", json!({})).await;
    let render = listing["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "grafana_render_grafana_app")
        .expect("render tool in 145 catalog");
    assert_eq!(
        render["_meta"]["ui"]["resourceUri"],
        "ui://grafana/app.html"
    );
    let mut malicious = arguments.clone();
    malicious["arguments"]["account_id"] = json!("other");
    ui.call("render_grafana_app", malicious, false).await;
    assert_eq!(
        captured_requests(&fixture).len(),
        before,
        "nested cross-account request reached provider"
    );
    let rendered = ui.call("render_grafana_app", arguments, true).await;
    assert_eq!(result(&rendered)["source"], "query_prometheus");
}

#[tokio::test]
async fn grafana_oncall_origin_constraints_and_assistant_session_are_fail_closed() {
    let disallowed = TestRuntime::start(true, false, true, false).await;
    let mut client = McpClient::connect(disallowed.mcp(), false).await;
    let refused = client
        .call("list_oncall_schedules", account(json!({})), false)
        .await;
    assert!(refused.to_string().contains("cross-origin"));
    let seen = captured_requests(&disallowed);
    assert_eq!(seen.len(), 1, "remote Oncall endpoint was attempted");
    assert_eq!(seen[0].path, "/api/plugins/grafana-irm-app/settings");

    let allowed = TestRuntime::start(true, false, false, false).await;
    let mut client = McpClient::connect(allowed.mcp(), false).await;
    let a = account(json!({}));
    let cases: Vec<(&str, Value)> = vec![
        ("list_oncall_schedules", json!({})),
        ("get_oncall_shift", json!({"shiftId":"shift"})),
        ("get_current_oncall_users", json!({"scheduleId":"s"})),
        ("list_oncall_teams", json!({})),
        ("list_oncall_users", json!({})),
        ("list_alert_groups", json!({})),
        ("get_alert_group", json!({"alertGroupId":"a"})),
        (
            "api_request",
            json!({"endpoint":"/api/datasources/uid/prom"}),
        ),
    ];
    for (name, args) in cases {
        let mut supplied = a.clone();
        supplied
            .as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        client.call(name, supplied, true).await;
    }
    let before = captured_requests(&allowed).len();
    for (name, args) in [
        ("ask_assistant", json!({"prompt":"hello"})),
        (
            "update_alert_group",
            json!({"alertGroupId":"a","state":"acknowledged"}),
        ),
        ("api_request", json!({"endpoint":"/api/admin/settings"})),
        (
            "api_request",
            json!({"endpoint":"/api/org","headers":{"Authorization":PROVIDER_KEY}}),
        ),
    ] {
        client.call(name, account(args), false).await;
    }
    assert_eq!(
        captured_requests(&allowed).len(),
        before,
        "unconfirmed/untrusted call reached provider"
    );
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
    client
        .call(
            "update_alert_group",
            account(json!({
                "alertGroupId":"a","state":"acknowledged","confirm":true
            })),
            true,
        )
        .await;
    assert_eq!(
        captured_requests(&allowed)
            .iter()
            .filter(|r| r.method == "POST" && r.path.ends_with("/a2a/agents/grafana_assistant_api"))
            .count(),
        2
    );
}

#[tokio::test]
async fn grafana_sql_only_accepts_bounded_selects_and_backend_binary_media() {
    let fixture = TestRuntime::start(true, false, false, false).await;
    let mut client = McpClient::connect(fixture.mcp(), false).await;
    let pg = account(json!({"datasourceUid":"pg"}));
    for (name, args) in [
        ("list_sql_databases", pg.clone()),
        (
            "list_sql_tables",
            account(json!({"datasourceUid":"pg","schema":"public"})),
        ),
        (
            "describe_sql_table",
            account(json!({"datasourceUid":"pg","table":"metrics"})),
        ),
        (
            "query_sql",
            account(
                json!({"datasourceUid":"pg","query":"SELECT id FROM public.metrics LIMIT 100","limit":10}),
            ),
        ),
    ] {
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
    let sql: Vec<String> = captured_requests(&fixture)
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
    for (name, args, medium) in [
        (
            "get_panel_image",
            account(json!({"dashboardUid":"cpu","panelId":1})),
            "image",
        ),
        (
            "render_notebook_pdf",
            account(json!({"uid":"nb"})),
            "resource",
        ),
    ] {
        let response = client.call(name, args, true).await;
        assert_eq!(
            response["result"]["content"][0]["type"], medium,
            "{name} binary transport type"
        );
    }
    for (name, args) in [
        (
            "diff_tempo_traces",
            account(
                json!({"datasourceUid":"tempo","base_trace_id":"a".repeat(32),"compare_trace_id":"b".repeat(32)}),
            ),
        ),
        (
            "query_tempo_exceptions",
            account(json!({"datasourceUid":"tempo"})),
        ),
    ] {
        client.call(name, args, true).await;
    }
    for (name, args) in [
        ("search_docs", account(json!({"limit":0}))),
        (
            "get_doc",
            account(json!({"url":"https://example.invalid/docs/"})),
        ),
    ] {
        client.call(name, args, false).await;
    }
    assert!(
        captured_requests(&fixture)
            .iter()
            .any(|r| r.method == "GET" && r.path.starts_with("/render/d-solo/cpu"))
    );
}

#[tokio::test]
async fn grafana_alert_group_revision_interval_and_routing_cas_are_fail_closed() {
    let fixture = TestRuntime::start(true, false, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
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
    let updated = mcp
        .call(
            "alerting_rules_write",
            account(json!({
                "folder_uid":"ops","rule_group":"ops",
                "operation":"set_group_interval","interval_seconds":120,
                "expected_group":expected,"confirm":true
            })),
            true,
        )
        .await;
    assert_eq!(result(&updated)["result"]["group"]["interval"], 120);
    assert_eq!(
        result(&updated)["result"]["group"]["rules"],
        expected["rules"]
    );
    let puts = captured_requests(&fixture)
        .iter()
        .filter(|r| r.method == "PUT")
        .count();
    mcp.call(
        "alerting_rules_write",
        account(json!({
            "folder_uid":"ops","rule_group":"ops",
            "operation":"set_group_interval","interval_seconds":120,
            "expected_group":expected,"confirm":true
        })),
        false,
    )
    .await;
    assert_eq!(
        captured_requests(&fixture)
            .iter()
            .filter(|r| r.method == "PUT")
            .count(),
        puts
    );

    let interval = json!({"name":"weekend","time_intervals":[{"weekdays":["saturday","sunday"]}]});
    let cases: Vec<Value> = vec![
        json!({"operation":"update_contact_point","uid":"receiver","name":"ops","type":"webhook","settings":{"url":"https://example.test/notify"}}),
        json!({"operation":"delete_contact_point","uid":"receiver"}),
        json!({"operation":"create_time_interval","interval":interval}),
        json!({"operation":"update_time_interval","name":"weekend","interval":interval}),
        json!({"operation":"delete_time_interval","name":"weekend"}),
        json!({"operation":"update_notification_policies","expected_policy":{"receiver":"ops"},"policy":{"receiver":"ops","routes":[{"receiver":"other"}]}}),
        json!({"operation":"reset_notification_policies","expected_policy":{"receiver":"ops","routes":[{"receiver":"other"}]}}),
    ];
    for mut args in cases {
        args["account_id"] = json!(owner_pg::ACCOUNT_ID);
        args["confirm"] = json!(true);
        mcp.call("alerting_routing_write", args, true).await;
    }
    let before = non_get_count(&fixture);
    mcp.call(
        "alerting_routing_write",
        account(json!({
            "operation":"update_notification_policies","expected_policy":{"receiver":"stale"},
            "policy":{"receiver":"ops"},"confirm":true
        })),
        false,
    )
    .await;
    assert_eq!(
        non_get_count(&fixture),
        before,
        "stale routing revision reached provider"
    );
    assert_eq!(
        fixture.provider.state.lock().unwrap().routing_policy,
        json!({"receiver":"default"})
    );
}

#[tokio::test]
async fn grafana_incident_custom_fields_and_notebook_lifecycle_use_real_writes() {
    let fixture = TestRuntime::start(true, false, false, false).await;
    let mut mcp = McpClient::connect(fixture.mcp(), false).await;
    let custom = json!([{"field":"Status","values":["OK"]}]);
    let cases: Vec<(&str, Value)> = vec![
        (
            "install_plugin",
            account(json!({"pluginId":"fixture-plugin","version":"1.0.0"})),
        ),
        (
            "create_incident",
            account(
                json!({"title":"Test","severity":"minor","roomPrefix":"test","customFields":custom}),
            ),
        ),
        (
            "update_incident",
            account(json!({"incidentId":"i","title":"Updated","customFields":custom})),
        ),
        (
            "add_activity_to_incident",
            account(json!({"incidentId":"i","body":"note"})),
        ),
    ];
    assert_eq!(cases.len(), 4);
    for (name, args) in cases {
        let before = captured_requests(&fixture).len();
        mcp.call(name, args.clone(), false).await;
        assert_eq!(
            captured_requests(&fixture).len(),
            before,
            "{name} invoked without confirmation"
        );
        let mut approved = args;
        approved["confirm"] = json!(true);
        mcp.call(name, approved, true).await;
    }
    let recorded: Vec<_> = captured_requests(&fixture)
        .into_iter()
        .filter(|r| r.path.ends_with("FieldsService.RecordFieldValue"))
        .collect();
    assert_eq!(
        recorded.len(),
        2,
        "incident custom field recorded for both create/update"
    );
    assert!(recorded.iter().all(|r| r.body["value"] == "option-ok"));

    let create = account(json!({
        "title":"Notebook","cells":[{"kind":"markdown","text":"test"}]
    }));
    let spec = json!({
        "title":"Notebook","elements":{},
        "layout":{"kind":"NotebookLayout","spec":{"cells":[]}}
    });
    let update = account(json!({
        "uid":"nb","expectedResourceVersion":"7","spec":spec
    }));
    for (name, args) in [
        ("create_notebook", create),
        ("update_notebook", update.clone()),
        ("delete_notebook", account(json!({"uid":"nb"}))),
    ] {
        let before = captured_requests(&fixture).len();
        mcp.call(name, args.clone(), false).await;
        assert_eq!(
            captured_requests(&fixture).len(),
            before,
            "unconfirmed {name} reached upstream"
        );
        let mut approved = args;
        approved["confirm"] = json!(true);
        mcp.call(name, approved, true).await;
    }
    let before = captured_requests(&fixture)
        .iter()
        .filter(|r| r.method == "PUT")
        .count();
    let mut stale = update;
    stale["expectedResourceVersion"] = json!("stale");
    stale["confirm"] = json!(true);
    mcp.call("update_notebook", stale, false).await;
    assert_eq!(
        captured_requests(&fixture)
            .iter()
            .filter(|r| r.method == "PUT")
            .count(),
        before
    );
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
        let saved = handle_mutation(
            fixture,
            &Method::PUT,
            "/api/datasources/uid/prom",
            &update,
            &HeaderMap::new(),
        );
        assert_eq!(saved.status(), StatusCode::OK);
        let rejected = json!({"version":4,"secureJsonData":{"secret":"caller"}});
        let denied = handle_mutation(
            fixture,
            &Method::PUT,
            "/api/datasources/uid/prom",
            &rejected,
            &HeaderMap::new(),
        );
        assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
    }

    fn assert_provisioning_dispatch(fixture: &mut FixtureState) {
        let mut headers = HeaderMap::new();
        headers.insert("X-Disable-Provenance", "true".parse().unwrap());
        let path = "/api/v1/provisioning/contact-points";
        let accepted = handle_mutation(
            fixture,
            &Method::POST,
            path,
            &json!({"name":"receiver"}),
            &headers,
        );
        assert_eq!(accepted.status(), StatusCode::OK);
        headers.clear();
        let rejected = handle_mutation(
            fixture,
            &Method::POST,
            path,
            &json!({"name":"receiver"}),
            &headers,
        );
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn mutation_dispatch_routes_preserve_fixture_contracts() {
        let mut fixture = FixtureState::new(true, false);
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
        let fixture = FixtureState::new(true, false);
        assert_eq!(
            get_route(&fixture, "/api/org"),
            Some(json!({"id":42,"name":"Fixture"}))
        );
        assert_eq!(
            get_route(&fixture, RULE_GROUP),
            Some(fixture.rule_group.clone())
        );
        assert_eq!(
            get_route(&fixture, "/api/datasources/uid/prom/health"),
            Some(json!({"status":"OK","message":PROVIDER_KEY}))
        );
        assert_eq!(
            get_route(&fixture, "/api/datasources/uid/cw/resources/namespaces"),
            Some(json!([{"value":"fixture"}]))
        );
        assert_eq!(
            get_route(
                &fixture,
                "/api/plugins/grafana-agento11y-app/resources/eval/rules"
            ),
            Some(json!({"items":[],"rows":[]}))
        );
        assert_eq!(get_route(&fixture, "/unknown"), None);
    }

    #[test]
    fn native_namespace_bootstrap_keeps_dashboard_and_notebook_routes_reachable() {
        let fixture = FixtureState::new(true, false);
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
