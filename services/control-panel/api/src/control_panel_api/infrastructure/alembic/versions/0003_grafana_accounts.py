"""Add Grafana accounts without altering existing provider records."""

from __future__ import annotations

import sqlalchemy as sa
from alembic import op

revision: str = "0003_grafana_accounts"
down_revision: str | None = "0002_terminal_concurrency"
branch_labels: str | None = None
depends_on: str | None = None


def upgrade() -> None:
    op.create_table(
        "grafana_accounts",
        sa.Column("id", sa.String(36), nullable=False, primary_key=True),
        sa.Column("alias", sa.String(128), nullable=False),
        sa.Column("auth_type", sa.String(32), nullable=False),
        sa.Column("base_url", sa.String(2048), nullable=False),
        sa.Column("verify_tls", sa.Boolean(), nullable=False),
        sa.Column("ca_cert_pem", sa.Text(), nullable=False),
        sa.Column("enabled", sa.Boolean(), nullable=False),
        sa.Column("encrypted_credential", sa.Text(), nullable=False),
        sa.Column("created_at", sa.DateTime(), nullable=False),
        sa.Column("updated_at", sa.DateTime(), nullable=False),
    )
    op.create_index("ix_grafana_accounts_alias", "grafana_accounts", ["alias"], unique=True)
    op.create_index("ix_grafana_accounts_enabled", "grafana_accounts", ["enabled"])


def downgrade() -> None:
    op.drop_table("grafana_accounts")
