"""Persist Grafana tool policy in the existing Control Panel database."""

from __future__ import annotations

import sqlalchemy as sa
from alembic import op

revision: str = "0004_grafana_policy"
down_revision: str | None = "0003_grafana_accounts"
branch_labels: str | None = None
depends_on: str | None = None


def upgrade() -> None:
    table = op.create_table(
        "grafana_runtime_settings",
        sa.Column("id", sa.Integer(), primary_key=True, nullable=False),
        sa.Column("enabled_categories_json", sa.Text(), nullable=False),
        sa.Column("writes_enabled", sa.Boolean(), nullable=False),
        sa.Column("revision", sa.Integer(), nullable=False),
    )
    op.bulk_insert(
        table,
        [
            {
                "id": 1,
                "enabled_categories_json": (
                    '["Alerting","Connection","Dashboard","Datasources",'
                    '"Navigation","Prometheus","RunPanelQuery","Search"]'
                ),
                "writes_enabled": False,
                "revision": 1,
            }
        ],
    )


def downgrade() -> None:
    op.drop_table("grafana_runtime_settings")
