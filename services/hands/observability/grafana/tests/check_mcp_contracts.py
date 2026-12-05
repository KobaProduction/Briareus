"""Synthetic Grafana and account directory; no live credentials or Docker."""

from __future__ import annotations

import asyncio
import json
import os
import socket
import subprocess
import threading
import time
import unittest
from collections.abc import Iterator
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

import httpx
from fastmcp import Client

BINARY = Path(
    os.environ.get(
        "BRIAREUS_TEST_GRAFANA_BINARY",
        str(Path(__file__).resolve().parents[1] / "target/debug/briareus-grafana"),
    )
)
TOKEN = "fixture-grafana-token"
PANEL = "fixture-panel-token"
READ = {
    "sources",
    "connection",
    "search_dashboards",
    "search_folders",
    "get_dashboard_by_uid",
    "get_dashboard_summary",
    "get_dashboard_property",
    "get_dashboard_panel_queries",
    "list_dashboard_versions",
    "list_datasources",
    "get_datasource",
    "check_datasources_health",
    "query_prometheus",
    "query_loki_logs",
    "list_alert_rules",
    "get_annotations",
    "get_annotation_tags",
    "list_snapshots",
    "get_snapshot",
    "list_prometheus_label_names",
    "list_prometheus_label_values",
    "list_prometheus_metric_names",
    "list_prometheus_metric_metadata",
    "list_loki_label_names",
    "list_loki_label_values",
    "query_loki_stats",
    "query_loki_patterns",
    "search_tempo_traces",
    "get_tempo_trace",
    "list_tempo_attribute_names",
    "list_tempo_attribute_values",
    "query_tempo_metrics",
    "alerting_rules_read",
    "alerting_manage_routing",
    "alerting_silences_read",
    "list_teams",
    "list_users_by_org",
    "list_all_roles",
    "get_role_details",
    "get_role_assignments",
    "list_user_roles",
    "list_team_roles",
    "get_resource_permissions",
    "get_resource_description",
    "user_info",
    "get_plugin",
    "generate_deeplink",
    "query_graphite",
    "query_graphite_density",
    "list_graphite_metrics",
    "list_graphite_tags",
}
WRITE = {
    "update_dashboard",
    "create_folder",
    "create_annotation",
    "update_annotation",
    "delete_annotation",
    "create_snapshot",
    "delete_snapshot",
    "alerting_rules_write",
    "alerting_routing_write",
    "alerting_silences_write",
    "create_datasource",
    "update_datasource",
}

EXTRA_READ = {
    "list_cloudwatch_log_groups",
    "get_notebook_by_uid",
    "query_quickwit",
    "query_cloudwatch",
    "list_pyroscope_label_values",
    "query_pyroscope",
    "search_xray_traces",
    "list_notebooks",
    "query_prometheus_histogram",
    "list_pyroscope_label_names",
    "get_dbo11y_instance_detail",
    "list_dbo11y_recommendations",
    "query_azure_log_analytics",
    "get_xray_trace",
    "query_azure_resource_graph",
    "list_cloudwatch_log_group_fields",
    "list_cloudwatch_dimension_values",
    "list_cloud_logging_buckets",
    "list_provisioning_repositories",
    "list_cloudwatch_metrics",
    "list_cloud_logging_views",
    "query_cloud_logging",
    "list_dbo11y_instances",
    "list_dbo11y_top_queries",
    "list_cloudwatch_namespaces",
    "search_notebooks",
    "get_dbo11y_query_detail",
    "validate_provisioning_file",
    "list_cloudwatch_dimensions",
    "list_pyroscope_profile_types",
    "list_cloud_logging_projects",
    "query_azure_monitor_metrics",
    "get_tempo_traceql_docs",
    "get_dbo11y_instance",
}
AGENT_READ = {
    "agento11y_manage_conversations",
    "agento11y_manage_generations",
    "agento11y_manage_agents",
    "agento11y_manage_evaluators",
    "agento11y_manage_eval_rules",
    "agento11y_manage_eval_collections",
    "agento11y_manage_experiments",
    "agento11y_manage_test_suites",
    "get_query_examples",
    "suggest_loki_alloy_label_config",
    "get_assertions",
    "run_panel_query",
}
EXTRA_WRITE = {"create_notebook", "update_notebook", "delete_notebook"}
MORE_READ = {
    "analyze_loki_labels",
    "query_cloudwatch_logs",
    "query_influxdb",
    "query_elasticsearch",
    "search_plugin_information",
    "list_incidents",
    "get_incident",
    "list_incident_custom_fields",
}
MORE_WRITE = {"install_plugin", "create_incident", "update_incident", "add_activity_to_incident"}
LAST_WRITE = {"ask_assistant", "update_alert_group"}
FINAL_READ = {
    "render_grafana_app",
    "api_request",
    "list_oncall_schedules",
    "get_oncall_shift",
    "get_current_oncall_users",
    "list_oncall_teams",
    "list_oncall_users",
    "list_alert_groups",
    "get_alert_group",
    "search_docs",
    "get_doc",
    "diff_tempo_traces",
    "query_tempo_exceptions",
    "get_panel_image",
    "render_notebook_pdf",
    "list_sql_databases",
    "list_sql_tables",
    "describe_sql_table",
    "query_sql",
}


ALL_CATEGORIES = sorted(
    {
        item["category"].rstrip("*")
        for item in json.loads(
            (Path(__file__).resolve().parents[1] / "upstream-tools.json").read_text()
        )["tools"]
    }
    | {"Connection"}
)
CORE_CATEGORIES = [
    "Alerting",
    "Connection",
    "Dashboard",
    "Datasources",
    "Navigation",
    "Prometheus",
    "RunPanelQuery",
    "Search",
]


class FixtureHandler(BaseHTTPRequestHandler):
    base: str
    native: bool
    external_oncall: bool
    policy: dict
    routing_policy: dict
    rule_group: dict
    requests: list[tuple[str, str, object]]

    def log_message(self, _format: str, *_args: object) -> None:
        pass

    def respond(self, payload: object, status: int = 200) -> None:
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        path = urlsplit(self.path).path
        if path.startswith("/internal/"):
            if self.headers.get("Authorization") != f"Bearer {PANEL}":
                self.respond({}, 401)
                return
            if path == "/internal/runtime-settings/grafana":
                self.respond(self.policy, 503 if self.policy.get("unavailable") else 200)
                return
            account = {
                "id": "test-id",
                "alias": "fixture",
                "provider": "grafana",
                "auth_type": "grafana_service_token",
                "base_url": self.base,
                "credential": TOKEN,
                "verify_tls": True,
                "enabled": True,
                "created_at": "created",
                "updated_at": "updated",
            }
            if path == "/internal/accounts":
                self.respond({"accounts": [account], "count": 1})
            elif path == "/internal/accounts/test-id/resolve":
                self.respond(account)
            else:
                self.respond({}, 404)
            return
        if path.startswith("/oncall/api/v1/"):
            if (
                self.headers.get("Authorization") != TOKEN
                or self.headers.get("X-Grafana-URL") != self.base
            ):
                self.respond({}, 401)
                return
            self.requests.append(("GET", path, None))
            self.oncall_get(path)
            return
        if self.headers.get("Authorization") != f"Bearer {TOKEN}":
            self.respond({}, 401)
            return
        self.requests.append(("GET", path, None))
        if path == "/api/plugins/grafana-irm-app/settings":
            endpoint = (
                "http://127.0.0.1:1/oncall" if self.external_oncall else self.base + "/oncall"
            )
            self.respond({"jsonData": {"onCallApiUrl": endpoint}})
            return
        if path in {"/render/d-solo/cpu", "/render/notebooks/nb/render"}:
            body, content_type = (
                (b"\x89PNG\r\n\x1a\nfixture", "image/png")
                if path.startswith("/render/d-solo/")
                else (b"%PDF-1.7\nfixture", "application/pdf")
            )
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if path == "/api/v1/provisioning/folder/ops/rule-groups/ops":
            self.respond(self.rule_group)
            return
        if path == "/api/v1/provisioning/policies":
            self.respond(self.routing_policy)
            return
        if path == "/api/org":
            self.respond({"id": 42, "name": "Fixture"})
            return
        prom = {
            "uid": "prom",
            "name": "Prometheus",
            "type": "prometheus",
            "secureJsonData": {"secret": TOKEN},
            "secureJsonFields": {"basicAuthPassword": True},
            "version": 4,
            "url": "http://prometheus:9090",
            "access": "proxy",
            "jsonData": {"httpMethod": "GET"},
        }
        loki = {"uid": "loki", "name": "Loki", "type": "loki"}
        tempo = {"uid": "tempo", "name": "Tempo", "type": "tempo"}
        dashboard = {
            "uid": "cpu",
            "id": 7,
            "version": 4,
            "title": "CPU",
            "panels": [
                {
                    "id": 1,
                    "type": "timeseries",
                    "title": "CPU load",
                    "targets": [
                        {
                            "refId": "A",
                            "expr": "up",
                            "datasource": {"uid": "prom", "type": "prometheus"},
                        }
                    ],
                }
            ],
        }
        results = {
            "/api/search": [{"uid": "cpu", "title": "CPU"}],
            "/api/dashboards/uid/cpu": {"dashboard": dashboard, "meta": {"folderUid": "ops"}},
            "/api/dashboards/uid/cpu/versions": [{"version": 4, "createdBy": "fixture"}],
            "/api/dashboards/uid/cpu/versions/3": {
                "data": {**dashboard, "version": 3},
                "version": 3,
            },
            "/api/datasources": [prom, loki, tempo],
            "/api/datasources/uid/prom": prom,
            "/api/datasources/uid/loki": loki,
            "/api/datasources/uid/tempo": tempo,
            "/api/datasources/uid/graphite": {"uid": "graphite", "type": "graphite"},
            "/api/datasources/proxy/uid/graphite/metrics/find": [
                {"id": "cpu", "text": "cpu", "leaf": 1, "expandable": 0}
            ],
            "/api/datasources/uid/graphite/resources/tags": [{"tag": "env"}],
            "/api/datasources/uid/prom/health": {"status": "OK", "message": TOKEN},
            "/api/v1/provisioning/alert-rules": [],
            "/api/annotations": [{"id": 12, "text": "deploy"}],
            "/api/annotations/tags": {"tags": [{"tag": "deploy"}]},
            "/api/dashboard/snapshots": [{"key": "snap", "name": "CPU"}],
            "/api/snapshots/snap": {"dashboard": dashboard},
            "/api/datasources/uid/prom/resources/api/v1/labels": {
                "status": "success",
                "data": ["job"],
            },
            # Test resources -> proxy fallback with a 404 (primary omitted).
            "/api/datasources/proxy/uid/prom/api/v1/label/job/values": {
                "status": "success",
                "data": ["api"],
            },
            "/api/datasources/uid/prom/resources/api/v1/label/__name__/values": {
                "status": "success",
                "data": ["up"],
            },
            "/api/datasources/uid/prom/resources/api/v1/metadata": {
                "status": "success",
                "data": {"up": [{"type": "gauge"}]},
            },
            "/api/datasources/proxy/uid/loki/loki/api/v1/labels": {
                "status": "success",
                "data": ["app"],
            },
            # Test Loki prefix stripping on the resources fallback.
            "/api/datasources/uid/loki/resources/label/app/values": {
                "status": "success",
                "data": ["api"],
            },
            "/api/datasources/proxy/uid/loki/loki/api/v1/index/stats": {
                "streams": 1,
                "bytes": 100,
            },
            "/api/datasources/proxy/uid/loki/loki/api/v1/patterns": {
                "data": [{"pattern": "log <_>"}]
            },
            "/api/datasources/proxy/uid/tempo/api/search": {"traces": [{"traceID": "a" * 32}]},
            "/api/datasources/proxy/uid/tempo/api/v2/search/tags": {
                "scopes": [{"name": "resource", "tags": ["service.name"]}]
            },
            "/api/datasources/proxy/uid/tempo/api/v2/search/tag/resource.service.name/values": {
                "tagValues": []
            },
            "/api/datasources/proxy/uid/tempo/api/metrics/query_range": {"series": []},
        }
        results.update(
            {
                "/api/prometheus/grafana/api/v1/rules": {
                    "status": "success",
                    "data": {
                        "groups": [
                            {
                                "name": "ops",
                                "folderUid": "ops",
                                "rules": [
                                    {
                                        "uid": "rule",
                                        "name": "CPU",
                                        "state": "firing",
                                        "health": "ok",
                                    }
                                ],
                            }
                        ]
                    },
                },
                "/api/v1/provisioning/alert-rules/rule": {
                    "uid": "rule",
                    "title": "CPU",
                    "folderUID": "ops",
                    "ruleGroup": "ops",
                },
                "/api/ruler/grafana/api/v1/rule/rule/versions": [{"version": 1}],
                "/api/v1/provisioning/policies": {"receiver": "ops"},
                "/api/v1/provisioning/contact-points": [
                    {
                        "uid": "receiver",
                        "name": "ops",
                        "type": "webhook",
                        "settings": {"url": TOKEN},
                    }
                ],
                "/api/v1/provisioning/mute-timings": [{"name": "weekend"}],
                "/api/v1/provisioning/mute-timings/weekend": {"name": "weekend"},
                "/api/alertmanager/grafana/api/v2/silences": [{"id": "silence"}],
                "/api/alertmanager/grafana/api/v2/silence/silence": {"id": "silence"},
                "/api/teams/search": {"teams": [{"id": 1, "name": "ops"}], "totalCount": 1},
                "/api/org/users/search": {
                    "orgUsers": [{"userId": 2, "login": "fixture"}],
                    "totalCount": 1,
                },
                "/api/access-control/roles": [{"uid": "role"}],
                "/api/access-control/roles/role": {"uid": "role", "permissions": []},
                "/api/access-control/roles/role/assignments": {"users": [2]},
                "/api/access-control/dashboards/cpu": [{"permission": "View"}],
                "/api/access-control/dashboards/description": {"permissions": ["View"]},
                "/api/user": {
                    "login": "fixture",
                    "orgId": 1,
                    "isGrafanaAdmin": False,
                    "authToken": TOKEN,
                },
                "/api/org": {"id": 1},
                "/api/user/orgs": [{"orgId": 1, "name": "ops", "role": "Viewer"}],
                "/api/plugins/prometheus/settings": {
                    "id": "prometheus",
                    "name": "Prometheus",
                    "type": "datasource",
                    "enabled": True,
                    "info": {"version": "1"},
                    "jsonData": {"secret": TOKEN},
                },
            }
        )
        if self.native:
            metadata = {
                "name": "cpu",
                "namespace": "stacks-42",
                "resourceVersion": "123",
                "generation": 4,
                "annotations": {"grafana.app/folder": "ops"},
            }
            results.update(
                {
                    "/apis/dashboard.grafana.app": {
                        "versions": [{"version": "v1beta1"}, {"version": "v2beta1"}]
                    },
                    "/api/frontend/settings": {"namespace": "stacks-42"},
                    "/apis/dashboard.grafana.app/v1beta1/namespaces/stacks-42/dashboards/cpu": {
                        "apiVersion": "dashboard.grafana.app/v1beta1",
                        "metadata": metadata,
                        "spec": dashboard,
                        "status": {"conversion": {"storedVersion": "v1"}},
                    },
                    "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/dashboards/cpu": {
                        "apiVersion": "dashboard.grafana.app/v2beta1",
                        "metadata": metadata,
                        "spec": {
                            "title": "CPU native",
                            "layout": {"kind": "AutoGridLayout"},
                            "elements": {
                                "p1": {
                                    "kind": "Panel",
                                    "spec": {
                                        "id": 1,
                                        "title": "CPU load",
                                        "vizConfig": {"group": "timeseries"},
                                        "data": {
                                            "spec": {
                                                "queries": [
                                                    {
                                                        "spec": {
                                                            "refId": "A",
                                                            "query": {
                                                                "group": "prometheus",
                                                                "datasource": {"name": "prom"},
                                                                "spec": {"expr": "up"},
                                                            },
                                                        }
                                                    }
                                                ]
                                            }
                                        },
                                    },
                                }
                            },
                            "variables": [
                                {"kind": "QueryVariable", "spec": {"name": "job", "label": "Job"}}
                            ],
                            "timeSettings": {"from": "now-6h", "to": "now"},
                        },
                    },
                }
            )
        results.update(self.extra_get())
        self.respond(results.get(path, {}), 200 if path in results else 404)

    def extra_get(self) -> dict:
        ds_types = {
            "cw": "cloudwatch",
            "gcl": "googlecloud-logging-datasource",
            "pyro": "grafana-pyroscope-datasource",
            "azure": "grafana-azure-monitor-datasource",
            "xray": "grafana-x-ray-datasource",
            "qw": "quickwit-quickwit-datasource",
            "es": "elasticsearch",
            "influx": "influxdb",
            "pg": "grafana-postgresql-datasource",
        }
        result = {
            f"/api/datasources/uid/{name}": {
                "uid": name,
                "type": kind,
                "jsonData": {"index": "logs"},
            }
            for name, kind in ds_types.items()
        }
        for route in ["namespaces", "dimension-keys", "dimension-values"]:
            result[f"/api/datasources/uid/cw/resources/{route}"] = [{"value": "fixture"}]
        for route in ["metrics", "log-groups", "log-group-fields"]:
            result[f"/api/datasources/uid/cw/resources/{route}"] = [
                {"value": {"name": "fixture", "arn": "arn:fixture"}}
            ]
        for route in ["projects", "logbuckets", "logviews"]:
            result[f"/api/datasources/uid/gcl/resources/{route}"] = ["fixture"]
        root = "/api/plugins/grafana-dbo11y-app/resources/api/v1"
        result.update(
            {
                root + "/instances": {"data": [{"server_id": "db"}]},
                root + "/instances/db": {"data": {"server_id": "db"}},
                root + "/instances/db/sessions": {"data": {"sessions": 2}},
                root + "/instances/db/wait-events": {"data": {"events": []}},
                root + "/instances/db/queries": {"data": {"queries": []}},
                root + "/recommendations": {"data": {"recommendations": []}},
            }
        )
        for op in ["samples", "explain-plan", "wait-events", "schema", "timeline"]:
            result[root + "/instances/db/queries/q/" + op] = {"data": {"rows": []}}
        nb = {
            "apiVersion": "dashboard.grafana.app/v2beta1",
            "kind": "Notebook",
            "metadata": {"name": "nb", "namespace": "stacks-42", "resourceVersion": "7"},
            "spec": {
                "title": "Notebook",
                "elements": {},
                "layout": {"kind": "NotebookLayout", "spec": {"cells": []}},
            },
        }
        result.update(
            {
                "/api/frontend/settings": {"namespace": "stacks-42"},
                "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/notebooks": {
                    "items": [nb]
                },
                "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/notebooks/nb": nb,
                "/apis/provisioning.grafana.app/v0alpha1/namespaces/stacks-42/repositories": {
                    "items": [
                        {
                            "metadata": {"name": "repo"},
                            "spec": {
                                "type": "github",
                                "github": {"url": "https://example.test/repo", "token": TOKEN},
                            },
                        }
                    ]
                },
                (
                    "/apis/provisioning.grafana.app/v0alpha1/namespaces/stacks-42/"
                    "repositories/repo/files/folder/dashboard.json"
                ): {
                    "resource": {"action": "create", "type": {"kind": "Dashboard"}},
                    "errors": [],
                },
            }
        )
        root = "/api/plugins/grafana-agento11y-app/resources/"
        for route in [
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
        ]:
            result[root + route] = {"items": [], "rows": []}
        return result

    def incident_rpc(self, body: dict) -> None:
        method = self.path.rsplit("/", 1)[1]
        field = {
            "uuid": "f",
            "name": "Status",
            "type": "single-select",
            "selectoptions": [{"uuid": "option-ok", "label": "OK", "value": "ok"}],
        }
        incident = {"incidentID": "i", "title": "test", "status": "active"}
        replies = {
            "FieldsService.GetFields": {"fields": [field]},
            "FieldsService.GetFieldValues": {
                "fieldValues": [{"field": field, "value": "option-ok"}]
            },
            "FieldsService.RecordFieldValue": {},
            "IncidentsService.GetIncident": {"incident": incident},
            "IncidentsService.CreateIncident": {"incident": incident},
            "IncidentsService.UpdateStatus": {"incident": incident},
            "IncidentsService.UpdateTitle": {"incident": incident},
            "IncidentsService.UpdateSeverity": {"incident": incident},
            "IncidentsService.QueryIncidentPreviews": {
                "incidentPreviews": [
                    {
                        **incident,
                        "severityLabel": "minor",
                        "fieldValues": [{"fieldUUID": "f", "value": "option-ok"}],
                    }
                ],
                "cursor": {"hasMore": False},
            },
            "ActivityService.AddActivity": {"activityItem": {"body": body.get("body")}},
        }
        self.respond(replies.get(method, {}), 200 if method in replies else 404)

    def extra_mutation(self, method: str, body: dict) -> bool:
        if method == "POST" and self.path.startswith(
            "/api/plugins/grafana-irm-app/resources/api/v1/"
        ):
            self.incident_rpc(body)
            return True
        if method == "POST" and self.path == "/api/plugins/fixture-plugin/install":
            self.respond({})
            return True
        if method == "POST" and self.path in {
            "/api/plugins/grafana-agento11y-app/resources/query/conversations/search",
            "/api/plugins/grafana-asserts-app/resources/asserts/api-server/v1/assertions/llm-summary",
        }:
            self.respond({"items": []})
            return True
        if self.path.startswith("/api/datasources/proxy/uid/pyro/querier.v1.QuerierService/"):
            operation = self.path.rsplit("/", 1)[1]
            if operation == "ProfileTypes":
                self.respond(
                    {
                        "profileTypes": [
                            {
                                "name": "process_cpu",
                                "sampleType": "cpu",
                                "sampleUnit": "nanoseconds",
                                "periodType": "cpu",
                                "periodUnit": "nanoseconds",
                            }
                        ]
                    }
                )
            else:
                self.respond({"names": ["fixture"]})
            return True
        root = "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/notebooks"
        if self.path == root + "/search":
            self.respond(
                {
                    "items": [
                        {"resource": {"name": "nb"}, "fields": {"title": "Notebook", "tags": []}}
                    ]
                }
            )
            return True
        if self.path == root and method == "POST":
            self.respond(
                {
                    **body,
                    "metadata": {"name": "nb", "namespace": "stacks-42", "resourceVersion": "7"},
                },
                201,
            )
            return True
        if self.path == root + "/nb" and method == "PUT":
            self.respond({**body, "metadata": {**body["metadata"], "resourceVersion": "8"}})
            return True
        if self.path == root + "/nb" and method == "DELETE":
            self.respond({"status": "Success"})
            return True
        return False

    def oncall_get(self, path: str) -> None:
        schedule = {"id": "s", "name": "Schedule", "on_call_now": ["u"], "shifts": ["shift"]}
        user = {"id": "u", "username": "fixture"}
        group = {"id": "a", "state": "acknowledged", "title": "Alert"}
        replies = {
            "schedules/": {"results": [schedule]},
            "schedules/s/": schedule,
            "on_call_shifts/shift/": {"id": "shift", "name": "Shift"},
            "users/": {"results": [user]},
            "users/u/": user,
            "teams/": {"results": [{"id": "team", "name": "Team"}]},
            "alert_groups/": {"results": [group]},
            "alert_groups/a/": group,
        }
        route = path.removeprefix("/oncall/api/v1/")
        self.respond(replies.get(route, {}), 200 if route in replies else 404)

    def assistant_response(self, body: dict) -> None:
        if self.headers.get("Accept") != "text/event-stream":
            self.respond({}, 400)
            return
        event = {"jsonrpc": "2.0", "id": body["id"]}
        updates = [
            {
                "kind": "artifact-update",
                "taskId": "t",
                "contextId": "c",
                "artifact": {"name": "step.message", "parts": [{"kind": "text", "text": "answer"}]},
            },
            {
                "kind": "status-update",
                "taskId": "t",
                "contextId": "c",
                "status": {"state": "completed"},
            },
        ]
        if body["params"]["message"]["parts"][0]["text"] == "incomplete":
            updates.pop()
        data = "".join(
            "data: " + json.dumps({**event, "result": u}) + "\r\n\r\n" for u in updates
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def oncall_mutation(self, method: str) -> bool:
        if self.path != "/oncall/api/v1/alert_groups/a/acknowledge" or method != "POST":
            return False
        if (
            self.headers.get("Authorization") != TOKEN
            or self.headers.get("X-Grafana-URL") != self.base
        ):
            self.respond({}, 401)
        else:
            self.requests.append((method, self.path, None))
            self.respond({})
        return True

    def routing_mutation(self, method: str, body: dict) -> bool:
        root = "/api/v1/provisioning/"
        if self.path == root + "folder/ops/rule-groups/ops" and method == "PUT":
            self.rule_group.clear()
            self.rule_group.update(body)
            self.respond({})
            return True
        if self.path == root + "policies" and method in {"PUT", "DELETE"}:
            self.routing_policy.clear()
            self.routing_policy.update(body if method == "PUT" else {"receiver": "default"})
            self.respond({})
            return True
        if self.path == root + "contact-points/receiver" and method in {"PUT", "DELETE"}:
            self.respond({"uid": "receiver"})
            return True
        if self.path.startswith(root + "mute-timings") and method in {"POST", "PUT", "DELETE"}:
            self.respond({})
            return True
        return False

    def special_mutation(self, method: str, body: dict) -> bool:
        if self.path.endswith("/a2a/agents/grafana_assistant_api") and method == "POST":
            self.assistant_response(body)
            return True
        return self.routing_mutation(method, body) or self.extra_mutation(method, body)

    def mutation(self, method: str) -> None:
        if self.oncall_mutation(method):
            return
        if self.headers.get("Authorization") != f"Bearer {TOKEN}":
            self.respond({}, 401)
            return
        size = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(size)) if size else None
        self.requests.append((method, self.path, body))
        if self.special_mutation(method, body):
            return
        self.base_mutation(method, body)

    def base_mutation(self, method: str, body: dict) -> None:
        if self.path == "/api/datasources/proxy/uid/tempo/api/v2/traces/diff" and method == "POST":
            self.respond({"format": body["format"], "summary": {}})
            return
        if self.path == "/api/ds/query" and method == "POST":
            self.query_result(body)
        elif self.path == "/api/snapshots" and method == "POST":
            self.respond(
                {"key": "snap", "id": 4, "deleteKey": TOKEN, "url": "/dashboard/snapshot/snap"}
            )
        elif self.native and self.path.startswith(
            "/apis/dashboard.grafana.app/v2beta1/namespaces/stacks-42/dashboards"
        ):
            self.native_mutation(body, method)
        elif self.path == "/api/datasources" and method == "POST":
            self.respond(
                {
                    "id": 8,
                    "name": body["name"],
                    "datasource": {"uid": "created", "secureJsonData": {"secret": TOKEN}},
                }
            )
        elif self.path == "/api/datasources/uid/prom" and method == "PUT":
            if body.get("version") != 4 or "secureJsonData" in body or "secureJsonFields" in body:
                self.respond({}, 400)
                return
            self.respond(
                {
                    "datasource": {
                        "uid": "prom",
                        "name": body["name"],
                        "secureJsonData": {"secret": TOKEN},
                    }
                }
            )
        elif self.path in {
            "/api/access-control/users/roles/search",
            "/api/access-control/teams/roles/search",
        }:
            self.respond({"2": [{"uid": "role"}]})
        elif self.path == "/api/v1/provisioning/contact-points" and method == "POST":
            if self.headers.get("X-Disable-Provenance") != "true":
                self.respond({}, 400)
                return
            self.respond(
                {
                    "uid": "receiver",
                    "name": body["name"],
                    "type": body["type"],
                    "settings": body["settings"],
                }
            )
        elif self.path in {
            "/api/v1/provisioning/alert-rules",
            "/api/v1/provisioning/alert-rules/rule",
        }:
            if method in {"POST", "PUT"} and self.headers.get("X-Disable-Provenance") != "true":
                self.respond({}, 400)
                return
            self.respond({"uid": "rule"})
        elif self.path in {
            "/api/alertmanager/grafana/api/v2/silences",
            "/api/alertmanager/grafana/api/v2/silence/silence",
        }:
            self.respond({"silenceID": "silence"})
        elif self.path in {
            "/api/ds/query",
            "/api/dashboards/db",
            "/api/folders",
            "/api/annotations",
            "/api/annotations/12",
            "/api/snapshots/snap",
        }:
            self.respond({"request": body})
        else:
            self.respond({}, 404)

    def query_result(self, body: dict) -> None:
        query = body["queries"][0]
        if query.get("type") == "logAction":
            if self.headers.get("X-Cache-Skip") != "true":
                self.respond({}, 400)
                return
            action = query["subtype"]
            if action == "StartQuery":
                frame = {"schema": {"fields": [{"name": "queryId"}]}, "data": {"values": [["q"]]}}
            elif action == "GetQueryResults":
                frame = {
                    "schema": {
                        "fields": [{"name": "@message"}, {"name": "@ptr"}],
                        "meta": {"custom": {"Status": "Complete"}},
                    },
                    "data": {"values": [["hello"], ["internal"]]},
                }
            else:
                self.respond({"results": {"A": {"status": 200, "frames": []}}})
                return
            self.respond({"results": {"A": {"status": 200, "frames": [frame]}}})
        elif query.get("expr") == "fixture-error":
            self.respond({"results": {"A": {"status": 400, "error": TOKEN}}})
        elif query["datasource"]["type"] == "graphite":
            self.respond(
                {
                    "results": {
                        "A": {
                            "status": 200,
                            "frames": [
                                {
                                    "schema": {
                                        "fields": [
                                            {"type": "time"},
                                            {"type": "number", "name": "cpu"},
                                        ]
                                    },
                                    "data": {
                                        "values": [[1000, 2000, 3000, 4000], [1, None, None, 2]]
                                    },
                                }
                            ],
                        }
                    }
                }
            )
        else:
            self.respond({"results": {"A": {"status": 200, "frames": []}}})

    def native_mutation(self, body: dict, method: str) -> None:
        if method == "POST" and self.path.endswith("/dashboards"):
            if body["metadata"].get("name") == "cpu":
                self.respond({}, 409)
                return
            self.respond(
                {
                    **body,
                    "metadata": {
                        **body["metadata"],
                        "name": body["metadata"].get("name", "generated"),
                        "generation": 1,
                        "resourceVersion": "124",
                    },
                },
                201,
            )
            return
        if method != "PUT" or not self.path.endswith("/cpu"):
            self.respond({}, 404)
            return
        if body["metadata"]["resourceVersion"] != "123" or body["spec"]["title"] == "conflict":
            self.respond({}, 409)
            return
        self.respond(
            {**body, "metadata": {**body["metadata"], "generation": 5, "resourceVersion": "125"}}
        )

    def do_POST(self) -> None:
        self.mutation("POST")

    def do_PUT(self) -> None:
        self.mutation("PUT")

    def do_PATCH(self) -> None:
        self.mutation("PATCH")

    def do_DELETE(self) -> None:
        self.mutation("DELETE")


@contextmanager
def fixture(
    native: bool = False,
    external_oncall: bool = False,
    policy: dict | None = None,
    telemetry_records: list[tuple[str, bytes]] | None = None,
) -> Iterator[tuple[str, list[tuple[str, str, object]]]]:
    requests: list[tuple[str, str, object]] = []

    class Handler(FixtureHandler):
        def do_GET(self) -> None:
            if (
                telemetry_records is not None
                and urlsplit(self.path).path == "/api/datasources/uid/telemetry-error"
                and self.headers.get("Authorization") == f"Bearer {TOKEN}"
            ):
                self.respond({"message": "synthetic-private-upstream-error"}, 500)
                return
            super().do_GET()

        def do_POST(self) -> None:
            path = urlsplit(self.path).path
            if telemetry_records is not None and path in {"/v1/traces", "/v1/logs", "/v1/metrics"}:
                if self.headers.get("Authorization") != "Bearer fixture-otel-token":
                    self.respond({}, 401)
                    return
                body = self.rfile.read(int(self.headers["Content-Length"]))
                telemetry_records.append((path, body))
                self.send_response(200)
                self.send_header("Content-Type", "application/x-protobuf")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            super().do_POST()

    Handler.native = native
    Handler.routing_policy = {"receiver": "ops"}
    Handler.rule_group = {
        "folderUid": "ops",
        "title": "ops",
        "interval": 60,
        "rules": [{"uid": "rule", "title": "CPU"}],
    }
    Handler.external_oncall = external_oncall
    Handler.requests = requests
    Handler.policy = (
        policy
        if policy is not None
        else {"enabled_categories": ALL_CATEGORIES, "writes_enabled": True, "revision": 1}
    )
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    base = f"http://127.0.0.1:{server.server_port}"
    Handler.base = base
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    env = {
        **os.environ,
        "BRIAREUS_SERVICE_TOKEN": PANEL,
        "CONTROL_PANEL_URL": base,
        "PORT": str(port),
        "BIND_HOST": "127.0.0.1",
        "PRIVATE_MCP_ALLOWED_HOSTS": "127.0.0.1:*",
        "RUST_MCP_DISCOVERY_ENABLED": "false",
        "RUST_MCP_AUDIT_ENABLED": "false",
        "OTEL_ENDPOINT": base if telemetry_records is not None else "",
        "OTEL_BEARER_TOKEN": "fixture-otel-token" if telemetry_records is not None else "",
        "OTEL_METRIC_EXPORT_INTERVAL_MS": "1000",
        "OTEL_SERVICE_NAME": "briareus-grafana-fixture",
        "OTEL_NAMESPACE": "briareus",
        "DEPLOYMENT_ENVIRONMENT": "test",
    }
    process = subprocess.Popen([str(BINARY)], env=env)
    try:
        for _ in range(100):
            if process.poll() is not None:
                raise RuntimeError("Grafana Hand exited")
            try:
                if httpx.get(url + "/health", timeout=0.2).status_code == 200:
                    break
            except httpx.HTTPError:
                pass
            time.sleep(0.05)
        else:
            raise RuntimeError("Grafana Hand readiness timed out")
        yield url + "/mcp", requests
    finally:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        server.shutdown()
        server.server_close()


class GrafanaContracts(unittest.TestCase):
    def test_extended_backends(self) -> None:
        asyncio.run(self.extended_backends())

    async def extended_backends(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id"}
                cw = {
                    **a,
                    "datasourceUid": "cw",
                    "region": "us-east-1",
                    "namespace": "AWS/EC2",
                    "metricName": "CPUUtilization",
                    "dimensionKey": "InstanceId",
                    "logGroupName": "logs",
                }
                gcl = {
                    **a,
                    "datasourceUid": "gcl",
                    "projectId": "project",
                    "bucketId": "global/buckets/_Default",
                }
                pyro = {**a, "data_source_uid": "pyro"}
                dbo = {**a, "server_id": "db", "query_id": "q"}
                azure = {**a, "datasourceUid": "azure"}
                xray = {**a, "datasourceUid": "xray"}
                cases = [
                    *(
                        ("list_cloudwatch_" + suffix, cw)
                        for suffix in [
                            "namespaces",
                            "metrics",
                            "dimensions",
                            "dimension_values",
                            "log_groups",
                            "log_group_fields",
                        ]
                    ),
                    ("list_cloud_logging_projects", gcl),
                    ("list_cloud_logging_buckets", gcl),
                    ("list_cloud_logging_views", gcl),
                    ("list_pyroscope_label_names", pyro),
                    ("list_pyroscope_label_values", {**pyro, "name": "service_name"}),
                    ("list_pyroscope_profile_types", pyro),
                    (
                        "query_cloudwatch",
                        {
                            **a,
                            "datasourceUid": "cw",
                            "region": "us-east-1",
                            "namespace": "AWS/EC2",
                            "metricName": "CPUUtilization",
                        },
                    ),
                    ("query_cloud_logging", gcl),
                    (
                        "query_pyroscope",
                        {**pyro, "profile_type": "process_cpu:cpu:nanoseconds:cpu:nanoseconds"},
                    ),
                    ("list_dbo11y_instances", a),
                    ("get_dbo11y_instance", dbo),
                    ("get_dbo11y_instance_detail", {**dbo, "operation": "sessions"}),
                    ("get_dbo11y_instance_detail", {**dbo, "operation": "wait_events"}),
                    ("list_dbo11y_top_queries", dbo),
                    *(
                        ("get_dbo11y_query_detail", {**dbo, "operation": op})
                        for op in ["samples", "explain_plan", "wait_events", "schema", "timeline"]
                    ),
                    ("list_dbo11y_recommendations", a),
                    (
                        "query_prometheus_histogram",
                        {**a, "datasourceUid": "prom", "metric": "latency", "percentile": 95},
                    ),
                    ("get_tempo_traceql_docs", {**a, "topic": "metrics"}),
                    ("list_notebooks", a),
                    ("search_notebooks", {**a, "query": "Notebook"}),
                    ("get_notebook_by_uid", {**a, "uid": "nb"}),
                    ("list_provisioning_repositories", a),
                    (
                        "validate_provisioning_file",
                        {**a, "repo": "repo", "path": "folder/dashboard.json"},
                    ),
                    (
                        "query_azure_log_analytics",
                        {
                            **azure,
                            "query": "Logs | project Message",
                            "resources": [
                                "/subscriptions/sub/resourceGroups/rg/providers/Microsoft.OperationalInsights/workspaces/ws"
                            ],
                        },
                    ),
                    ("query_azure_resource_graph", {**azure, "query": "resources | project name"}),
                    (
                        "query_azure_monitor_metrics",
                        {
                            **azure,
                            "resourceId": (
                                "/subscriptions/sub/resourceGroups/rg/providers/"
                                "Microsoft.Compute/virtualMachines/vm"
                            ),
                            "metricName": "CPU",
                            "aggregation": "Average",
                            "timeGrain": "PT1M",
                        },
                    ),
                    ("search_xray_traces", xray),
                    ("get_xray_trace", {**xray, "traceId": "1-5759e988-bd862e3fe1be46a994272793"}),
                    ("query_quickwit", {**a, "datasourceUid": "qw", "query": "severity:ERROR"}),
                ]
                self.assertEqual({name for name, _ in cases}, EXTRA_READ)
                for name, args in cases:
                    result = await mcp.call_tool("grafana_" + name, args)
                    self.assertFalse(result.is_error, name)
                    self.assertNotIn(TOKEN, str(result.structured_content), name)
                post = [b for m, p, b in requests if m == "POST" and p == "/api/ds/query"]
                self.assertTrue(any("histogram_quantile(0.95" in str(b) for b in post))
                self.assertTrue(any(b["queries"][0].get("queryType") == "getTrace" for b in post))
                self.assertTrue(
                    any(b["queries"][0].get("queryType") == "Azure Monitor" for b in post)
                )

    def test_agent_and_helpers(self) -> None:
        asyncio.run(self.agent_and_helpers())

    async def agent_and_helpers(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id"}
                cases = [
                    ("agento11y_manage_conversations", {"operation": "list"}),
                    ("agento11y_manage_conversations", {"operation": "search"}),
                    ("agento11y_manage_generations", {"operation": "get", "generation_id": "g"}),
                    ("agento11y_manage_agents", {"operation": "get", "agent_name": "agent"}),
                    ("agento11y_manage_evaluators", {"operation": "list_evaluators"}),
                    ("agento11y_manage_eval_rules", {"operation": "list_rules"}),
                    ("agento11y_manage_eval_collections", {"operation": "list_collections"}),
                    ("agento11y_manage_experiments", {"operation": "list"}),
                    ("agento11y_manage_test_suites", {"operation": "list_suites"}),
                    ("get_query_examples", {"datasourceType": "prometheus"}),
                    ("suggest_loki_alloy_label_config", {"approvedLabels": ["job"]}),
                    (
                        "get_assertions",
                        {
                            "entityType": "Service",
                            "entityName": "api",
                            "startTime": "now-1h",
                            "endTime": "now",
                        },
                    ),
                    ("run_panel_query", {"dashboardUid": "cpu", "panelIds": [1]}),
                ]
                self.assertEqual({name for name, _ in cases}, AGENT_READ)
                for name, args in cases:
                    result = await mcp.call_tool("grafana_" + name, {**a, **args})
                    self.assertFalse(result.is_error, name)
                    self.assertNotIn(TOKEN, str(result.structured_content), name)
                denied = await mcp.call_tool(
                    "grafana_agento11y_manage_evaluators",
                    {**a, "operation": "create"},
                    raise_on_error=False,
                )
                self.assertTrue(denied.is_error)
                self.assertFalse(any(m in {"PUT", "DELETE", "PATCH"} for m, _, _ in requests))

    def test_correlated_telemetry(self) -> None:
        records: list[tuple[str, bytes]] = []
        policy = {
            "enabled_categories": CORE_CATEGORIES.copy(),
            "writes_enabled": False,
            "revision": 1,
        }

        async def calls(url: str) -> None:
            async with Client(url, timeout=8) as c:
                a = {"account_id": "test-id"}
                ok = await c.call_tool("grafana_get_datasource", {**a, "uid": "prom"})
                self.assertFalse(ok.is_error)
                failure = await c.call_tool(
                    "grafana_get_datasource",
                    {**a, "uid": "telemetry-error"},
                    raise_on_error=False,
                )
                self.assertTrue(failure.is_error)
                self.assertIn("HTTP 500", str(failure.content))
                denied = await c.call_tool(
                    "grafana_create_folder",
                    {**a, "title": "not-created", "confirm": True},
                    raise_on_error=False,
                )
                self.assertTrue(denied.is_error)
                self.assertIn("disabled in Briareus Control Panel", str(denied.content))

        with fixture(policy=policy, telemetry_records=records) as (url, requests):
            asyncio.run(calls(url))
            self.assertFalse(any(method != "GET" for method, _, _ in requests))
            # The periodic exporter has a one-second interval; shutdown flushes
            # trace/log queues while the fixture collector is still running.
            time.sleep(1.2)

        self.assert_correlated_telemetry(records)

    def assert_correlated_telemetry(self, records: list[tuple[str, bytes]]) -> None:
        spans, logs, metrics = self.decode_telemetry(records)
        parent = next(
            span
            for span in spans
            if span.name == "mcp.tool.grafana_get_datasource" and span.status.code == 2
        )
        children = [
            span
            for span in spans
            if span.trace_id == parent.trace_id and span.parent_span_id == parent.span_id
        ]
        self.assertEqual(len(children), 1)
        child = children[0]
        self.assertEqual(child.name, "provider.grafana.http")
        self.assertEqual(child.status.code, 2)
        self.assertEqual(
            {a.key: a.value.int_value for a in child.attributes}["http.response.status_code"],
            500,
        )
        error = next(log for log in logs if log.severity_text == "ERROR")
        self.assertEqual(error.trace_id, parent.trace_id)
        self.assertEqual(error.span_id, parent.span_id)
        self.assertEqual(
            {a.key: a.value.string_value for a in error.attributes}["error.type"], "500"
        )
        warning = next(log for log in logs if log.severity_text == "WARNING")
        rejected = next(span for span in spans if span.name == "mcp.tool.grafana_create_folder")
        self.assertEqual(warning.trace_id, rejected.trace_id)
        self.assertEqual(warning.span_id, rejected.span_id)
        self.assertNotEqual(rejected.status.code, 2)
        self.assertEqual(
            {a.key: a.value.string_value for a in warning.attributes}["mcp.outcome"],
            "caller_rejected",
        )
        self.assertEqual(sum(log.severity_text == "ERROR" for log in logs), 1)
        self.assertEqual(sum(log.severity_text == "WARNING" for log in logs), 1)
        names = {metric.name for metric in metrics}
        self.assertTrue(
            {
                "mcp.tool.calls",
                "mcp.tool.errors",
                "mcp.tool.rejections",
                "mcp.tool.duration",
            }.issubset(names)
        )
        for _, body in records:
            self.assertNotIn(TOKEN.encode(), body)
            self.assertNotIn(b"synthetic-private-upstream-error", body)

    @staticmethod
    def decode_telemetry(records: list[tuple[str, bytes]]) -> tuple[list, list, list]:
        from opentelemetry.proto.collector.logs.v1.logs_service_pb2 import (
            ExportLogsServiceRequest,
        )
        from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import (
            ExportMetricsServiceRequest,
        )
        from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import (
            ExportTraceServiceRequest,
        )

        spans = [
            span
            for path, body in records
            if path == "/v1/traces"
            for resource in ExportTraceServiceRequest.FromString(body).resource_spans
            for scope in resource.scope_spans
            for span in scope.spans
        ]
        logs = [
            log
            for path, body in records
            if path == "/v1/logs"
            for resource in ExportLogsServiceRequest.FromString(body).resource_logs
            for scope in resource.scope_logs
            for log in scope.log_records
        ]
        metrics = [
            metric
            for path, body in records
            if path == "/v1/metrics"
            for resource in ExportMetricsServiceRequest.FromString(body).resource_metrics
            for scope in resource.scope_metrics
            for metric in scope.metrics
        ]
        return spans, logs, metrics

    def test_dynamic_policy(self) -> None:
        asyncio.run(self.dynamic_policy())

    async def dynamic_policy(self) -> None:
        policy = {
            "enabled_categories": CORE_CATEGORIES.copy(),
            "writes_enabled": False,
            "revision": 1,
        }
        with fixture(policy=policy) as (url, requests):
            async with Client(url, timeout=8) as c:
                a = {"account_id": "test-id"}
                names = {t.name for t in await c.list_tools()}
                self.assertIn("grafana_query_prometheus", names)
                self.assertIn("grafana_run_panel_query", names)
                panel = await c.call_tool(
                    "grafana_run_panel_query", {**a, "dashboardUid": "cpu", "panelIds": [1]}
                )
                self.assertFalse(panel.is_error)
                requests.clear()
                self.assertIn("grafana_alerting_rules_read", names)
                self.assertIn("grafana_query_loki_logs", names)
                self.assertIn("grafana_alerting_routing_write", names)
                self.assertIn("grafana_ask_assistant", names)
                args = {
                    **a,
                    "operation": "delete_contact_point",
                    "uid": "receiver",
                    "confirm": True,
                }
                denied = await c.call_tool(
                    "grafana_alerting_routing_write", args, raise_on_error=False
                )
                self.assertTrue(denied.is_error)
                self.assertIn("disabled in Briareus Control Panel", str(denied.content))
                self.assertFalse(requests)
                policy.update(writes_enabled=True, revision=2)
                self.assertIn(
                    "grafana_alerting_routing_write", {t.name for t in await c.list_tools()}
                )
                saved = await c.call_tool("grafana_alerting_routing_write", args)
                self.assertFalse(saved.is_error)
                policy["enabled_categories"].remove("Alerting")
                policy["revision"] = 3
                before = len(requests)
                denied = await c.call_tool(
                    "grafana_alerting_routing_write", args, raise_on_error=False
                )
                self.assertTrue(denied.is_error)
                self.assertIn("disabled in Briareus Control Panel", str(denied.content))
                self.assertEqual(len(requests), before)
                self.assertEqual({t.name for t in await c.list_tools()}, names)
                policy["unavailable"] = True
                denied = await c.call_tool("grafana_list_datasources", a, raise_on_error=False)
                self.assertTrue(denied.is_error)
                self.assertEqual(len(requests), before)
                self.assertIn("policy is unavailable", str(denied.content))
                self.assertEqual({t.name for t in await c.list_tools()}, names)

    def test_rule_group_interval(self) -> None:
        asyncio.run(self.rule_group_interval())

    async def rule_group_interval(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as c:
                a = {"account_id": "test-id", "folder_uid": "ops", "rule_group": "ops"}
                group = await c.call_tool(
                    "grafana_alerting_rules_read", {**a, "operation": "get_group"}
                )
                expected = group.structured_content["result"]
                args = {
                    **a,
                    "operation": "set_group_interval",
                    "interval_seconds": 120,
                    "expected_group": expected,
                    "confirm": True,
                }
                result = await c.call_tool("grafana_alerting_rules_write", args)
                self.assertEqual(result.structured_content["result"]["group"]["interval"], 120)
                self.assertEqual(
                    result.structured_content["result"]["group"]["rules"], expected["rules"]
                )
                before = len([m for m, _, _ in requests if m == "PUT"])
                result = await c.call_tool(
                    "grafana_alerting_rules_write", args, raise_on_error=False
                )
                self.assertTrue(result.is_error)
                self.assertEqual(len([m for m, _, _ in requests if m == "PUT"]), before)

    def test_complete_routing_writes(self) -> None:
        asyncio.run(self.complete_routing_writes())

    async def complete_routing_writes(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as c:
                a = {"account_id": "test-id", "confirm": True}
                interval = {
                    "name": "weekend",
                    "time_intervals": [{"weekdays": ["saturday", "sunday"]}],
                }
                cases = [
                    {
                        "operation": "update_contact_point",
                        "uid": "receiver",
                        "name": "ops",
                        "type": "webhook",
                        "settings": {"url": "https://example.test/notify"},
                    },
                    {"operation": "delete_contact_point", "uid": "receiver"},
                    {"operation": "create_time_interval", "interval": interval},
                    {"operation": "update_time_interval", "name": "weekend", "interval": interval},
                    {"operation": "delete_time_interval", "name": "weekend"},
                    {
                        "operation": "update_notification_policies",
                        "expected_policy": {"receiver": "ops"},
                        "policy": {"receiver": "ops", "routes": [{"receiver": "other"}]},
                    },
                    {
                        "operation": "reset_notification_policies",
                        "expected_policy": {"receiver": "ops", "routes": [{"receiver": "other"}]},
                    },
                ]
                for args in cases:
                    result = await c.call_tool("grafana_alerting_routing_write", {**a, **args})
                    self.assertFalse(result.is_error, str(result.content))
                before = len([m for m, _, _ in requests if m != "GET"])
                result = await c.call_tool(
                    "grafana_alerting_routing_write",
                    {
                        **a,
                        "operation": "update_notification_policies",
                        "expected_policy": {"receiver": "stale"},
                        "policy": {"receiver": "ops"},
                    },
                    raise_on_error=False,
                )
                self.assertTrue(result.is_error)
                self.assertEqual(len([m for m, _, _ in requests if m != "GET"]), before)

    def test_mcp_app(self) -> None:
        asyncio.run(self.mcp_app())

    async def mcp_app(self) -> None:
        from mcp import ClientSession
        from mcp.client.streamable_http import streamable_http_client

        with fixture() as (url, requests):
            args = {
                "account_id": "test-id",
                "toolName": "query_prometheus",
                "arguments": {"datasourceUid": "prom", "expr": "up", "queryType": "instant"},
            }
            async with Client(url, timeout=8) as c:
                before = len(requests)
                result = await c.call_tool("grafana_render_grafana_app", args, raise_on_error=False)
                self.assertTrue(result.is_error)
                self.assertEqual(len(requests), before)
            async with (
                streamable_http_client(url) as streams,
                ClientSession(
                    streams[0],
                    streams[1],
                    extensions={"io.modelcontextprotocol/ui": {}},
                    read_timeout_seconds=8,
                ) as session,
            ):
                await session.discover()
                resources = await session.list_resources()
                self.assertEqual(
                    [str(r.uri) for r in resources.resources], ["ui://grafana/app.html"]
                )
                content = await session.read_resource("ui://grafana/app.html")
                self.assertIn("ui/notifications/tool-result", content.contents[0].text)
                tools = await session.list_tools()
                tool = next(t for t in tools.tools if t.name == "grafana_render_grafana_app")
                self.assertEqual(tool.meta["ui"]["resourceUri"], "ui://grafana/app.html")
                before = len(requests)
                result = await session.call_tool(
                    "grafana_render_grafana_app",
                    {**args, "arguments": {**args["arguments"], "account_id": "other"}},
                )
                self.assertTrue(result.is_error)
                self.assertEqual(len(requests), before)
                result = await session.call_tool("grafana_render_grafana_app", args)
                self.assertFalse(result.is_error, str(result.content))
                self.assertEqual(result.structured_content["source"], "query_prometheus")

    def test_oncall_cross_origin_refusal(self) -> None:
        asyncio.run(self.oncall_cross_origin_refusal())

    async def oncall_cross_origin_refusal(self) -> None:
        with fixture(external_oncall=True) as (url, requests):
            async with Client(url, timeout=8) as c:
                result = await c.call_tool(
                    "grafana_list_oncall_schedules", {"account_id": "test-id"}, raise_on_error=False
                )
                self.assertTrue(result.is_error)
                self.assertIn("cross-origin", str(result.content))
                self.assertEqual(requests, [("GET", "/api/plugins/grafana-irm-app/settings", None)])

    def test_last_transports(self) -> None:
        asyncio.run(self.last_transports())

    async def last_transports(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as c:
                a = {"account_id": "test-id"}
                cases = [
                    ("list_oncall_schedules", {}),
                    ("get_oncall_shift", {"shiftId": "shift"}),
                    ("get_current_oncall_users", {"scheduleId": "s"}),
                    ("list_oncall_teams", {}),
                    ("list_oncall_users", {}),
                    ("list_alert_groups", {}),
                    ("get_alert_group", {"alertGroupId": "a"}),
                    ("api_request", {"endpoint": "/api/datasources/uid/prom"}),
                ]
                for name, args in cases:
                    result = await c.call_tool("grafana_" + name, {**a, **args})
                    self.assertFalse(result.is_error, name)
                    self.assertNotIn(TOKEN, str(result.structured_content))
                before = len(requests)
                for name, args in [
                    ("ask_assistant", {"prompt": "hello"}),
                    ("update_alert_group", {"alertGroupId": "a", "state": "acknowledged"}),
                    ("api_request", {"endpoint": "/api/admin/settings"}),
                    ("api_request", {"endpoint": "/api/org", "headers": {"Authorization": TOKEN}}),
                ]:
                    result = await c.call_tool(
                        "grafana_" + name, {**a, **args}, raise_on_error=False
                    )
                    self.assertTrue(result.is_error, name)
                self.assertEqual(len(requests), before)
                result = await c.call_tool(
                    "grafana_ask_assistant", {**a, "prompt": "hello", "confirm": True}
                )
                self.assertIn("answer", str(result.structured_content))
                result = await c.call_tool(
                    "grafana_ask_assistant",
                    {**a, "prompt": "incomplete", "confirm": True},
                    raise_on_error=False,
                )
                self.assertTrue(result.is_error)
                result = await c.call_tool(
                    "grafana_update_alert_group",
                    {**a, "alertGroupId": "a", "state": "acknowledged", "confirm": True},
                )
                self.assertFalse(result.is_error)
                self.assertEqual(
                    sum(
                        m == "POST" and p.endswith("/a2a/agents/grafana_assistant_api")
                        for m, p, _ in requests
                    ),
                    2,
                )

    def test_sql_backends(self) -> None:
        asyncio.run(self.sql_backends())

    async def sql_backends(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as c:
                a = {"account_id": "test-id", "datasourceUid": "pg"}
                for name, args in [
                    ("list_sql_databases", a),
                    ("list_sql_tables", {**a, "schema": "public"}),
                    ("describe_sql_table", {**a, "table": "metrics"}),
                    (
                        "query_sql",
                        {**a, "query": "SELECT id FROM public.metrics LIMIT 100", "limit": 10},
                    ),
                ]:
                    result = await c.call_tool("grafana_" + name, args)
                    self.assertFalse(result.is_error, name)
                denied = await c.call_tool(
                    "grafana_query_sql",
                    {**a, "query": "SELECT pg_sleep(10) FROM public.metrics"},
                    raise_on_error=False,
                )
                self.assertTrue(denied.is_error)
                queries = [
                    b["queries"][0]["rawSql"]
                    for m, p, b in requests
                    if m == "POST" and p == "/api/ds/query" and "rawSql" in b["queries"][0]
                ]
                self.assertEqual(len(queries), 4)
                self.assertTrue(queries[-1].endswith("LIMIT 10"))

    def test_final_backends(self) -> None:
        asyncio.run(self.final_backends())

    async def final_backends(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as c:
                a = {"account_id": "test-id"}
                for name, args in [
                    (
                        "diff_tempo_traces",
                        {
                            **a,
                            "datasourceUid": "tempo",
                            "base_trace_id": "a" * 32,
                            "compare_trace_id": "b" * 32,
                        },
                    ),
                    ("query_tempo_exceptions", {**a, "datasourceUid": "tempo"}),
                    ("get_panel_image", {**a, "dashboardUid": "cpu", "panelId": 1}),
                    ("render_notebook_pdf", {**a, "uid": "nb"}),
                ]:
                    result = await c.call_tool("grafana_" + name, args)
                    self.assertFalse(result.is_error, name)
                    if name == "get_panel_image":
                        self.assertEqual(result.content[0].type, "image")
                    elif name == "render_notebook_pdf":
                        self.assertEqual(result.content[0].type, "resource")
                for name, args in [
                    ("search_docs", {**a, "limit": 0}),
                    ("get_doc", {**a, "url": "https://example.invalid/docs/"}),
                ]:
                    result = await c.call_tool("grafana_" + name, args, raise_on_error=False)
                    self.assertTrue(result.is_error, name)
                self.assertIn(("GET", "/render/d-solo/cpu", None), requests)

    def test_more_backends(self) -> None:
        asyncio.run(self.more_backends())

    async def more_backends(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id"}
                cases = [
                    ("analyze_loki_labels", {"labels": [{"name": "trace_id", "uniqueValues": 5}]}),
                    ("analyze_loki_labels", {"datasourceUid": "loki"}),
                    (
                        "query_cloudwatch_logs",
                        {
                            "datasourceUid": "cw",
                            "region": "us-east-1",
                            "logGroups": ["/aws/test"],
                            "queryString": "fields @message",
                        },
                    ),
                    (
                        "query_influxdb",
                        {
                            "datasourceUid": "influx",
                            "query": "SELECT mean(value) FROM cpu",
                        },
                    ),
                    (
                        "query_elasticsearch",
                        {
                            "datasourceUid": "es",
                            "index": "logs",
                            "query": "severity:ERROR",
                        },
                    ),
                    ("list_incidents", {"includeCustomFields": True}),
                    ("get_incident", {"id": "i"}),
                    ("list_incident_custom_fields", {}),
                ]
                self.assertEqual(
                    {name for name, _ in cases}, MORE_READ - {"search_plugin_information"}
                )
                for name, args in cases:
                    result = await mcp.call_tool("grafana_" + name, {**a, **args})
                    self.assertFalse(result.is_error, name)
                    self.assertNotIn(TOKEN, str(result.structured_content), name)
                denied = [
                    ("search_plugin_information", {"query": ""}),
                    (
                        "query_influxdb",
                        {"datasourceUid": "influx", "query": "DROP DATABASE metrics"},
                    ),
                    (
                        "query_elasticsearch",
                        {
                            "datasourceUid": "es",
                            "index": "other",
                            "query": "*",
                        },
                    ),
                ]
                for name, args in denied:
                    result = await mcp.call_tool(
                        "grafana_" + name,
                        {**a, **args},
                        raise_on_error=False,
                    )
                    self.assertTrue(result.is_error, name)
                log_actions = [
                    b["queries"][0]["subtype"]
                    for m, p, b in requests
                    if m == "POST"
                    and p == "/api/ds/query"
                    and b["queries"][0].get("type") == "logAction"
                ]
                self.assertEqual(log_actions, ["StartQuery", "GetQueryResults"])

    def test_more_writes(self) -> None:
        asyncio.run(self.more_writes())

    async def more_writes(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id"}
                fields = [{"field": "Status", "values": ["OK"]}]
                cases = [
                    ("install_plugin", {"pluginId": "fixture-plugin", "version": "1.0.0"}),
                    (
                        "create_incident",
                        {
                            "title": "Test",
                            "severity": "minor",
                            "roomPrefix": "test",
                            "customFields": fields,
                        },
                    ),
                    (
                        "update_incident",
                        {
                            "incidentId": "i",
                            "title": "Updated",
                            "customFields": fields,
                        },
                    ),
                    ("add_activity_to_incident", {"incidentId": "i", "body": "note"}),
                ]
                self.assertEqual({name for name, _ in cases}, MORE_WRITE)
                for name, args in cases:
                    before = len(requests)
                    denied = await mcp.call_tool(
                        "grafana_" + name,
                        {**a, **args},
                        raise_on_error=False,
                    )
                    self.assertTrue(denied.is_error, name)
                    self.assertEqual(len(requests), before)
                    result = await mcp.call_tool("grafana_" + name, {**a, **args, "confirm": True})
                    self.assertFalse(result.is_error, name)
                recorded = [
                    b for m, p, b in requests if p.endswith("FieldsService.RecordFieldValue")
                ]
                self.assertEqual(len(recorded), 2)
                self.assertTrue(all(b["value"] == "option-ok" for b in recorded))

    def test_notebook_writes(self) -> None:
        asyncio.run(self.notebook_writes())

    async def notebook_writes(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id"}
                create = {**a, "title": "Notebook", "cells": [{"kind": "markdown", "text": "test"}]}
                spec = {
                    "title": "Notebook",
                    "elements": {},
                    "layout": {"kind": "NotebookLayout", "spec": {"cells": []}},
                }
                update = {**a, "uid": "nb", "expectedResourceVersion": "7", "spec": spec}
                for name, args in [
                    ("create_notebook", create),
                    ("update_notebook", update),
                    ("delete_notebook", {**a, "uid": "nb"}),
                ]:
                    before = len(requests)
                    denied = await mcp.call_tool("grafana_" + name, args, raise_on_error=False)
                    self.assertTrue(denied.is_error)
                    self.assertEqual(len(requests), before)
                    result = await mcp.call_tool("grafana_" + name, {**args, "confirm": True})
                    self.assertFalse(result.is_error, name)
                before = len([m for m, _, _ in requests if m == "PUT"])
                denied = await mcp.call_tool(
                    "grafana_update_notebook",
                    {**update, "expectedResourceVersion": "stale", "confirm": True},
                    raise_on_error=False,
                )
                self.assertTrue(denied.is_error)
                self.assertEqual(len([m for m, _, _ in requests if m == "PUT"]), before)

    def test_reads(self) -> None:
        asyncio.run(self.reads())

    async def reads(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as mcp:
                tools = await mcp.list_tools()
                self.assertEqual(
                    {t.name for t in tools},
                    {
                        "grafana_" + n
                        for n in READ
                        | WRITE
                        | EXTRA_READ
                        | EXTRA_WRITE
                        | AGENT_READ
                        | MORE_READ
                        | MORE_WRITE
                        | LAST_WRITE
                        | FINAL_READ
                    },
                )
                for t in tools:
                    self.assertEqual(
                        t.annotations.read_only_hint,
                        t.name.removeprefix("grafana_")
                        in READ | EXTRA_READ | AGENT_READ | MORE_READ | FINAL_READ,
                    )
                a = {"account_id": "test-id"}
                d = {**a, "uid": "cpu"}
                prom = {**a, "datasourceUid": "prom"}
                loki = {**a, "datasourceUid": "loki"}
                tempo = {**a, "datasourceUid": "tempo"}
                window = {"start": "2026-12-01T00:00:00Z", "end": "2026-12-01T01:00:00Z"}
                time = {"startTime": window["start"], "endTime": window["end"]}
                cases = [
                    ("sources", {}),
                    ("connection", a),
                    ("search_dashboards", a),
                    ("search_folders", a),
                    ("get_dashboard_by_uid", d),
                    ("get_dashboard_by_uid", {**d, "version": 3}),
                    ("get_dashboard_summary", d),
                    ("get_dashboard_panel_queries", d),
                    ("get_dashboard_property", {**d, "jsonPath": "$.panels[0].title"}),
                    ("list_dashboard_versions", d),
                    ("list_datasources", a),
                    ("get_datasource", {**a, "uid": "prom"}),
                    ("get_datasource", {**a, "name": "Prometheus"}),
                    ("check_datasources_health", {**a, "uids": ["prom"]}),
                    ("list_alert_rules", a),
                    ("get_annotations", a),
                    ("get_annotation_tags", a),
                    ("list_snapshots", a),
                    ("get_snapshot", {**a, "key": "snap"}),
                    ("list_prometheus_label_names", prom),
                    ("list_prometheus_label_values", {**prom, "labelName": "job"}),
                    ("list_prometheus_metric_names", prom),
                    ("list_prometheus_metric_metadata", prom),
                    ("list_loki_label_names", loki),
                    ("list_loki_label_values", {**loki, "labelName": "app"}),
                    ("query_loki_stats", {**loki, "logql": '{app="api"}'}),
                    ("query_loki_patterns", {**loki, "logql": '{app="api"}'}),
                    ("search_tempo_traces", {**tempo, **window, "query": "{}"}),
                    ("get_tempo_trace", {**tempo, "trace_id": "a" * 32}),
                    ("list_tempo_attribute_names", {**tempo, **window, "scope": "resource"}),
                    (
                        "list_tempo_attribute_values",
                        {**tempo, **window, "name": "resource.service.name"},
                    ),
                    ("query_tempo_metrics", {**tempo, **window, "query": "{} | rate()"}),
                    ("query_prometheus", {**prom, **time, "expr": "up", "stepSeconds": 60}),
                    ("query_loki_logs", {**loki, "logql": '{app="api"}', "limit": 10}),
                ]
                cases.extend(
                    [
                        ("alerting_rules_read", {**a, "operation": "list"}),
                        ("alerting_rules_read", {**a, "operation": "get", "rule_uid": "rule"}),
                        ("alerting_rules_read", {**a, "operation": "versions", "rule_uid": "rule"}),
                        (
                            "alerting_manage_routing",
                            {**a, "operation": "get_notification_policies"},
                        ),
                        ("alerting_manage_routing", {**a, "operation": "get_contact_points"}),
                        (
                            "alerting_manage_routing",
                            {**a, "operation": "get_contact_point", "contact_point_title": "ops"},
                        ),
                        ("alerting_manage_routing", {**a, "operation": "get_time_intervals"}),
                        (
                            "alerting_manage_routing",
                            {
                                **a,
                                "operation": "get_time_interval",
                                "time_interval_name": "weekend",
                            },
                        ),
                        ("alerting_silences_read", {**a, "operation": "list", "rule_uid": "rule"}),
                        (
                            "alerting_silences_read",
                            {**a, "operation": "get", "silence_id": "silence"},
                        ),
                        ("list_teams", a),
                        ("list_users_by_org", a),
                        ("list_all_roles", a),
                        ("get_role_details", {**a, "roleUID": "role"}),
                        ("get_role_assignments", {**a, "roleUID": "role"}),
                        ("list_user_roles", {**a, "userIds": [2]}),
                        ("list_team_roles", {**a, "teamIds": [1]}),
                        (
                            "get_resource_permissions",
                            {**a, "resource": "dashboards", "resourceId": "cpu"},
                        ),
                        ("get_resource_description", {**a, "resourceType": "dashboards"}),
                        ("user_info", a),
                        ("get_plugin", {**a, "pluginId": "prometheus"}),
                        ("get_plugin", {**a, "pluginId": "not-installed"}),
                        (
                            "generate_deeplink",
                            {**a, "resourceType": "panel", "dashboardUid": "cpu", "panelId": 1},
                        ),
                    ]
                )
                graphite = {**a, "datasourceUid": "graphite"}
                cases.extend(
                    [
                        ("query_graphite", {**graphite, "target": "cpu"}),
                        ("query_graphite_density", {**graphite, "target": "cpu"}),
                        ("list_graphite_metrics", graphite),
                        ("list_graphite_tags", graphite),
                    ]
                )
                self.assertEqual({name for name, _ in cases}, READ)
                for name, args in cases:
                    result = await mcp.call_tool("grafana_" + name, args)
                    self.assertFalse(result.is_error, name)
                    self.assertNotIn(TOKEN, str(result.structured_content), name)
                paths = [path for _, path, _ in requests]
                self.assertIn("/api/datasources/uid/prom/resources/api/v1/label/job/values", paths)
                self.assertIn("/api/datasources/proxy/uid/prom/api/v1/label/job/values", paths)
                self.assertIn("/api/datasources/uid/loki/resources/label/app/values", paths)
                posts = [
                    body
                    for method, path, body in requests
                    if method == "POST" and path == "/api/ds/query"
                ]
                self.assertEqual(posts[1]["queries"][0]["intervalMs"], 60_000)
                self.assertEqual(posts[1]["queries"][0]["expr"], "up")
                self.assertEqual(posts[2]["queries"][0]["maxLines"], 10)
                error = await mcp.call_tool(
                    "grafana_query_prometheus",
                    {**prom, **time, "expr": "fixture-error", "stepSeconds": 60},
                    raise_on_error=False,
                )
                self.assertTrue(error.is_error)
                self.assertNotIn(TOKEN, str(error.content))
                before = len(requests)
                result = await mcp.call_tool(
                    "grafana_query_prometheus",
                    {**loki, **time, "expr": "up", "stepSeconds": 60},
                    raise_on_error=False,
                )
                self.assertTrue(result.is_error)
                self.assertEqual(len(requests), before + 1)
                result = await mcp.call_tool(
                    "grafana_get_dashboard_by_uid", {**a, "uid": "../bad"}, raise_on_error=False
                )
                self.assertTrue(result.is_error)
                self.assertEqual(len(requests), before + 1)

    def test_native_dashboard_v2(self) -> None:
        asyncio.run(self.native_dashboard_v2())

    async def native_dashboard_v2(self) -> None:
        with fixture(native=True) as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id", "uid": "cpu"}
                result = await mcp.call_tool("grafana_get_dashboard_by_uid", a)
                data = result.structured_content["result"]
                self.assertTrue(data["isV2"])
                self.assertEqual(data["dashboard"]["layout"]["kind"], "AutoGridLayout")
                self.assertEqual(data["meta"]["resourceVersion"], "123")
                result = await mcp.call_tool(
                    "grafana_get_dashboard_property", {**a, "jsonPath": "$.layout.kind"}
                )
                self.assertEqual(result.structured_content["result"], "AutoGridLayout")
                denied = await mcp.call_tool(
                    "grafana_update_dashboard",
                    {
                        "account_id": "test-id",
                        "dashboard": {"uid": "cpu", "id": 7, "version": 4, "title": "classic"},
                        "confirm": True,
                        "folderUid": "ops",
                    },
                    raise_on_error=False,
                )
                self.assertTrue(denied.is_error)
                self.assertFalse(any(m != "GET" for m, _, _ in requests))
                patch = {
                    **a,
                    "operations": [{"op": "replace", "path": "$.title", "value": "Native updated"}],
                    "confirm": True,
                }
                result = await mcp.call_tool("grafana_update_dashboard", patch)
                self.assertFalse(result.is_error)
                self.assertEqual(requests[-1][0], "PUT")
                body = requests[-1][2]
                self.assertEqual(body["metadata"]["resourceVersion"], "123")
                self.assertEqual(body["metadata"]["annotations"]["grafana.app/folder"], "ops")
                self.assertEqual(body["spec"]["layout"]["kind"], "AutoGridLayout")
                self.assertEqual(body["spec"]["links"], [])
                self.assertEqual(body["spec"]["title"], "Native updated")
                before = len([m for m, _, _ in requests if m == "PUT"])
                result = await mcp.call_tool(
                    "grafana_update_dashboard",
                    {
                        **patch,
                        "operations": [{"op": "replace", "path": "$.title", "value": "conflict"}],
                    },
                    raise_on_error=False,
                )
                self.assertTrue(result.is_error)
                self.assertEqual(len([m for m, _, _ in requests if m == "PUT"]), before + 1)
                self.assertFalse(
                    any(m == "POST" and p == "/api/dashboards/db" for m, p, _ in requests)
                )

    def test_native_full_dashboard_and_graphite(self) -> None:
        asyncio.run(self.native_full_dashboard_and_graphite())

    async def native_full_dashboard_and_graphite(self) -> None:
        with fixture(native=True) as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id", "uid": "cpu"}
                summary = (
                    await mcp.call_tool("grafana_get_dashboard_summary", a)
                ).structured_content["result"]
                self.assertEqual(summary["panelCount"], 1)
                self.assertEqual(summary["panels"][0]["type"], "timeseries")
                self.assertEqual(summary["variables"][0]["name"], "job")
                queries = (
                    await mcp.call_tool("grafana_get_dashboard_panel_queries", {**a, "panelId": 1})
                ).structured_content["result"]
                self.assertEqual(queries[0]["query"], "up")
                self.assertEqual(queries[0]["datasource"], {"uid": "prom", "type": "prometheus"})
                body = {"title": "New native", "layout": {"kind": "AutoGridLayout"}, "elements": {}}
                create = {
                    "account_id": "test-id",
                    "uid": "new",
                    "dashboard": body,
                    "folderUid": "ops",
                }
                rejected = await mcp.call_tool(
                    "grafana_update_dashboard", create, raise_on_error=False
                )
                self.assertTrue(rejected.is_error)
                self.assertFalse(any(m != "GET" for m, _, _ in requests))
                result = await mcp.call_tool(
                    "grafana_update_dashboard", {**create, "confirm": True}
                )
                self.assertEqual(result.structured_content["result"]["uid"], "new")
                self.assertEqual(requests[-1][0], "POST")
                self.assertEqual(
                    requests[-1][2]["metadata"]["annotations"]["grafana.app/folder"], "ops"
                )
                replace = {**create, "uid": "cpu", "overwrite": True, "confirm": True}
                for extra in [{}, {"expectedResourceVersion": "stale"}]:
                    before = len([m for m, _, _ in requests if m == "PUT"])
                    denied = await mcp.call_tool(
                        "grafana_update_dashboard", {**replace, **extra}, raise_on_error=False
                    )
                    self.assertTrue(denied.is_error)
                    self.assertEqual(len([m for m, _, _ in requests if m == "PUT"]), before)
                result = await mcp.call_tool(
                    "grafana_update_dashboard", {**replace, "expectedResourceVersion": "123"}
                )
                self.assertEqual(result.structured_content["result"]["resourceVersion"], "125")
                self.assertEqual(requests[-1][0], "PUT")
                self.assertEqual(requests[-1][2]["metadata"]["resourceVersion"], "123")
                duplicate = await mcp.call_tool(
                    "grafana_update_dashboard",
                    {**create, "uid": "cpu", "confirm": True},
                    raise_on_error=False,
                )
                self.assertTrue(duplicate.is_error)
                self.assertEqual(requests[-1][0], "POST")
                graphite = {"account_id": "test-id", "datasourceUid": "graphite", "target": "cpu"}
                data = (
                    await mcp.call_tool("grafana_query_graphite_density", graphite)
                ).structured_content["result"]["series"][0]
                self.assertEqual(data["fillRatio"], 0.5)
                self.assertEqual(data["longestGapSec"], 2)

    def test_datasource_schema_and_mutations(self) -> None:
        asyncio.run(self.datasource_schema_and_mutations())

    async def datasource_schema_and_mutations(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id"}
                create = {
                    **a,
                    "type": "prometheus",
                    "name": "New",
                    "fields": {"url": "http://prometheus:9090", "httpMethod": "POST"},
                }
                update = {**a, "uid": "prom", "name": "Renamed"}
                for name, args in [("create_datasource", create), ("update_datasource", update)]:
                    result = await mcp.call_tool("grafana_" + name, args)
                    self.assertFalse(result.is_error)
                    self.assertNotIn(TOKEN, str(result.structured_content))
                    self.assertIn("schema", str(result.structured_content))
                    self.assertNotIn("basicAuthPassword", str(result.structured_content))
                    denied = await mcp.call_tool(
                        "grafana_" + name, {**args, "schemaReviewed": True}, raise_on_error=False
                    )
                    self.assertTrue(denied.is_error)
                self.assertFalse(any(method != "GET" for method, _, _ in requests))
                for name, args in [
                    (
                        "create_datasource",
                        {**create, "fields": {"url": "https://user:pass@example.com"}},
                    ),
                    (
                        "create_datasource",
                        {**create, "fields": {**create["fields"], "basicAuthPassword": TOKEN}},
                    ),
                    ("update_datasource", {**update, "url": "http://different:9090"}),
                ]:
                    denied = await mcp.call_tool(
                        "grafana_" + name,
                        {**args, "schemaReviewed": True, "confirm": True},
                        raise_on_error=False,
                    )
                    self.assertTrue(denied.is_error, name)
                self.assertFalse(any(method != "GET" for method, _, _ in requests))
                for name, args in [("create_datasource", create), ("update_datasource", update)]:
                    result = await mcp.call_tool(
                        "grafana_" + name, {**args, "schemaReviewed": True, "confirm": True}
                    )
                    self.assertFalse(result.is_error, name)
                    self.assertNotIn(TOKEN, str(result.structured_content))
                mutations = [
                    (method, path, body) for method, path, body in requests if method != "GET"
                ]
                self.assertEqual(len(mutations), 2)
                self.assertEqual(mutations[0][2]["jsonData"], {"httpMethod": "POST"})
                self.assertEqual(mutations[1][2]["version"], 4)
                self.assertEqual(mutations[1][2]["jsonData"], {"httpMethod": "GET"})
                self.assertNotIn(TOKEN, str(mutations))

    def test_writes_require_confirmation(self) -> None:
        asyncio.run(self.writes())

    async def writes(self) -> None:
        with fixture() as (url, requests):
            async with Client(url, timeout=8) as mcp:
                a = {"account_id": "test-id"}
                p = {
                    **a,
                    "folderUid": "ops",
                    "dashboard": {"title": "CPU", "uid": "cpu", "version": 4, "id": 7},
                }
                cases = [
                    ("update_dashboard", p, "POST", "/api/dashboards/db"),
                    (
                        "update_dashboard",
                        {
                            **a,
                            "uid": "cpu",
                            "operations": [
                                {"op": "replace", "path": "$.panels[0].title", "value": "Load"}
                            ],
                        },
                        "POST",
                        "/api/dashboards/db",
                    ),
                    (
                        "create_folder",
                        {**a, "title": "Operations", "parentUid": "ops"},
                        "POST",
                        "/api/folders",
                    ),
                    (
                        "create_annotation",
                        {**a, "text": "deploy", "dashboardUid": "cpu"},
                        "POST",
                        "/api/annotations",
                    ),
                    (
                        "update_annotation",
                        {**a, "id": 12, "text": "changed"},
                        "PATCH",
                        "/api/annotations/12",
                    ),
                    ("delete_annotation", {**a, "id": 12}, "DELETE", "/api/annotations/12"),
                    (
                        "create_snapshot",
                        {**a, "dashboard": p["dashboard"]},
                        "POST",
                        "/api/snapshots",
                    ),
                    ("delete_snapshot", {**a, "key": "snap"}, "DELETE", "/api/snapshots/snap"),
                ]
                rule = {
                    **a,
                    "title": "CPU",
                    "rule_group": "ops",
                    "folder_uid": "ops",
                    "condition": "A",
                    "data": [{"datasourceUid": "prom", "model": {"expr": "up"}}],
                    "no_data_state": "NoData",
                    "exec_err_state": "Error",
                    "for": "5m",
                    "org_id": 1,
                }
                now = datetime.now(UTC)
                silence = {
                    **a,
                    "matchers": [{"name": "severity", "value": "critical"}],
                    "starts_at": now.isoformat(),
                    "ends_at": (now + timedelta(hours=1)).isoformat(),
                    "comment": "fixture maintenance",
                }
                cases.extend(
                    [
                        (
                            "alerting_rules_write",
                            {**rule, "operation": "create"},
                            "POST",
                            "/api/v1/provisioning/alert-rules",
                        ),
                        (
                            "alerting_rules_write",
                            {**rule, "operation": "update", "rule_uid": "rule"},
                            "PUT",
                            "/api/v1/provisioning/alert-rules/rule",
                        ),
                        (
                            "alerting_rules_write",
                            {**a, "operation": "delete", "rule_uid": "rule"},
                            "DELETE",
                            "/api/v1/provisioning/alert-rules/rule",
                        ),
                        (
                            "alerting_routing_write",
                            {
                                **a,
                                "operation": "create_contact_point",
                                "name": "ops",
                                "type": "webhook",
                                "settings": {"url": TOKEN},
                            },
                            "POST",
                            "/api/v1/provisioning/contact-points",
                        ),
                        (
                            "alerting_silences_write",
                            {**silence, "operation": "create"},
                            "POST",
                            "/api/alertmanager/grafana/api/v2/silences",
                        ),
                        (
                            "alerting_silences_write",
                            {**silence, "operation": "update", "silence_id": "silence"},
                            "POST",
                            "/api/alertmanager/grafana/api/v2/silences",
                        ),
                        (
                            "alerting_silences_write",
                            {**a, "operation": "delete", "silence_id": "silence"},
                            "DELETE",
                            "/api/alertmanager/grafana/api/v2/silence/silence",
                        ),
                    ]
                )
                self.assertEqual(
                    {name for name, _, _, _ in cases},
                    WRITE - {"create_datasource", "update_datasource"},
                )
                for name, args, method, path in cases:
                    before = len(requests)
                    denied = await mcp.call_tool("grafana_" + name, args, raise_on_error=False)
                    self.assertTrue(denied.is_error, name)
                    self.assertEqual(len(requests), before, name)
                    result = await mcp.call_tool("grafana_" + name, {**args, "confirm": True})
                    self.assertFalse(result.is_error, name)
                    self.assertNotIn(TOKEN, str(result.structured_content), name)
                    self.assertEqual(requests[-1][:2], (method, path))
                    if name == "update_dashboard":
                        self.assertFalse(requests[-1][2]["overwrite"])
                        self.assertEqual(requests[-1][2]["folderUid"], "ops")
                for name, args in [
                    (
                        "alerting_rules_write",
                        {**rule, "operation": "create", "condition": "MISSING"},
                    ),
                    (
                        "alerting_silences_write",
                        {**silence, "operation": "create", "silence_id": "silence"},
                    ),
                    ("alerting_silences_write", {**silence, "operation": "create", "matchers": []}),
                    (
                        "alerting_rules_write",
                        {**rule, "operation": "create", "managed_by": "datasource"},
                    ),
                ]:
                    before = len(requests)
                    denied = await mcp.call_tool(
                        "grafana_" + name, {**args, "confirm": True}, raise_on_error=False
                    )
                    self.assertTrue(denied.is_error, name)
                    self.assertEqual(len(requests), before)
                for field, value in [("version", 3), ("id", 8)]:
                    result = await mcp.call_tool(
                        "grafana_update_dashboard",
                        {
                            **p,
                            "confirm": True,
                            "dashboard": {**p["dashboard"], field: value},
                        },
                        raise_on_error=False,
                    )
                    self.assertTrue(result.is_error)
                    self.assertEqual(requests[-1][0], "GET")


if __name__ == "__main__":
    unittest.main()
