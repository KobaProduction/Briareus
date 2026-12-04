"""Grafana Hand runtime authorization, owned by Control Panel."""

from typing import Literal, get_args

from briareus_json_values import StrictModel
from pydantic import Field, field_validator

GrafanaCategory = Literal[
    "API",
    "Admin",
    "Agent Observability",
    "Alerting",
    "Annotations",
    "Asserts",
    "Assistant",
    "Azure Monitor",
    "Cloud Logging",
    "CloudWatch",
    "Config",
    "Connection",
    "Dashboard",
    "Database Observability",
    "Datasources",
    "Docs",
    "Elasticsearch/OpenSearch",
    "Examples",
    "Graphite",
    "Incident",
    "InfluxDB",
    "Loki",
    "Navigation",
    "Notebook",
    "OnCall",
    "Plugins",
    "Prometheus",
    "Provisioning",
    "Pyroscope",
    "Quickwit",
    "Rendering",
    "RunPanelQuery",
    "SQL",
    "Search",
    "Snapshot",
    "Tempo",
    "User",
    "X-Ray",
]
GRAFANA_CATEGORIES: tuple[str, ...] = get_args(GrafanaCategory)
CORE_GRAFANA_CATEGORIES: tuple[GrafanaCategory, ...] = (
    "Alerting",
    "Connection",
    "Dashboard",
    "Datasources",
    "Navigation",
    "Prometheus",
    "RunPanelQuery",
    "Search",
)


class GrafanaPolicy(StrictModel):
    enabled_categories: list[GrafanaCategory]
    writes_enabled: bool
    revision: int = Field(ge=1)

    @field_validator("enabled_categories")
    @classmethod
    def unique_categories(cls, values: list[GrafanaCategory]) -> list[GrafanaCategory]:
        if len(values) != len(set(values)):
            raise ValueError("duplicate Grafana categories")
        return sorted(values)


class GrafanaPolicySnapshot(GrafanaPolicy):
    available_categories: list[str] = Field(default_factory=lambda: list(GRAFANA_CATEGORIES))
    core_categories: list[GrafanaCategory] = Field(
        default_factory=lambda: list(CORE_GRAFANA_CATEGORIES)
    )


class GrafanaPolicyConflict(RuntimeError):
    pass
