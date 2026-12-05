from __future__ import annotations

from collections.abc import Callable, Sequence
from datetime import UTC, datetime, timedelta
from functools import wraps
from typing import Literal, NotRequired, ParamSpec, TypedDict, TypeVar, cast

from briareus_browser_policy import BrowserRuntimePolicy
from briareus_github_policy import GitHubRuntimePolicy
from briareus_gitlab_policy import GitLabRuntimePolicy
from briareus_json_values import json_loads
from briareus_mcp_policy import McpRuntimePolicy
from briareus_terminal_policy import TerminalRuntimePolicy
from opentelemetry import trace
from opentelemetry.trace import SpanKind
from pydantic import TypeAdapter
from sqlalchemy import and_, delete, func, or_, select, update
from sqlalchemy.engine import CursorResult
from sqlalchemy.orm import Session, sessionmaker
from sqlalchemy.sql.elements import ColumnElement

from control_panel_api.domain.accounts import Account, AccountConflictError, AuthType, Provider
from control_panel_api.domain.admin_data import AnalysisOverview, CoverageResult, FileStats
from control_panel_api.domain.configuration import ControlPanelConfig
from control_panel_api.domain.grafana_policy import GrafanaPolicy, GrafanaPolicyConflict
from control_panel_api.domain.snapshots import (
    CachedSnapshot,
    CoverageSnapshotParameters,
    EmptySnapshotParameters,
    SnapshotCategory,
    SnapshotParameters,
    SnapshotPayload,
    validate_snapshot_contract,
)
from control_panel_api.domain.telemetry import (
    Invocation,
    InvocationPage,
    InvocationQuery,
    InvocationSummary,
)

from .database import (
    BrowserRuntimeSettingsRecord,
    CachedSnapshotRecord,
    ControlPanelConfigRecord,
    CoolifyAccountRecord,
    GitHubAccountRecord,
    GitHubRuntimeSettingsRecord,
    GitLabAccountRecord,
    GitLabRuntimeSettingsRecord,
    GrafanaAccountRecord,
    GrafanaRuntimeSettingsRecord,
    InvocationRecord,
    McpRuntimeSettingsRecord,
    RuntimeSettingsRecord,
    SigNozAccountRecord,
)


class AccountUpdateValues(TypedDict):
    alias: str
    auth_type: str
    enabled: bool
    updated_at: datetime
    app_id: NotRequired[str]
    base_url: NotRequired[str]
    verify_tls: NotRequired[bool]
    ca_cert_pem: NotRequired[str]
    encrypted_credential: NotRequired[str]


_P = ParamSpec("_P")
_R = TypeVar("_R")
_DB_TRACER = trace.get_tracer("briareus.control-panel-db")


def _db_span(operation: str) -> Callable[[Callable[_P, _R]], Callable[_P, _R]]:

    def decorate(function: Callable[_P, _R]) -> Callable[_P, _R]:

        @wraps(function)
        def wrapped(*args: _P.args, **kwargs: _P.kwargs) -> _R:
            with _DB_TRACER.start_as_current_span(
                f"management.db.{operation}",
                kind=SpanKind.INTERNAL,
                attributes={"db.namespace": "management", "db.operation.name": operation},
            ):
                return function(*args, **kwargs)

        return wrapped

    return decorate


AccountRecord = (
    GitHubAccountRecord
    | GitLabAccountRecord
    | SigNozAccountRecord
    | CoolifyAccountRecord
    | GrafanaAccountRecord
)


class SqlAlchemyAccountRepository:
    def __init__(self, sessions: sessionmaker[Session]) -> None:
        self.sessions = sessions

    @staticmethod
    def _github_domain(record: GitHubAccountRecord) -> Account:
        return Account(
            id=record.id,
            alias=record.alias,
            provider=Provider.GITHUB,
            auth_type=AuthType(record.auth_type),
            base_url="https://api.github.com",
            external_id=record.app_id,
            verify_tls=True,
            ca_cert_pem="",
            enabled=record.enabled,
            created_at=record.created_at,
            updated_at=record.updated_at,
        )

    @staticmethod
    def _gitlab_domain(record: GitLabAccountRecord) -> Account:
        return Account(
            id=record.id,
            alias=record.alias,
            provider=Provider.GITLAB,
            auth_type=AuthType(record.auth_type),
            base_url=record.base_url,
            verify_tls=record.verify_tls,
            ca_cert_pem=record.ca_cert_pem,
            enabled=record.enabled,
            created_at=record.created_at,
            updated_at=record.updated_at,
        )

    @staticmethod
    def _signoz_domain(record: SigNozAccountRecord) -> Account:
        return Account(
            id=record.id,
            alias=record.alias,
            provider=Provider.SIGNOZ,
            auth_type=AuthType(record.auth_type),
            base_url=record.base_url,
            verify_tls=record.verify_tls,
            ca_cert_pem=record.ca_cert_pem,
            enabled=record.enabled,
            created_at=record.created_at,
            updated_at=record.updated_at,
        )

    @staticmethod
    def _coolify_domain(record: CoolifyAccountRecord) -> Account:
        return Account(
            id=record.id,
            alias=record.alias,
            provider=Provider.COOLIFY,
            auth_type=AuthType(record.auth_type),
            base_url=record.base_url,
            verify_tls=record.verify_tls,
            ca_cert_pem=record.ca_cert_pem,
            enabled=record.enabled,
            created_at=record.created_at,
            updated_at=record.updated_at,
        )

    @staticmethod
    def _grafana_domain(record: GrafanaAccountRecord) -> Account:
        return Account(
            id=record.id,
            alias=record.alias,
            provider=Provider.GRAFANA,
            auth_type=AuthType(record.auth_type),
            base_url=record.base_url,
            verify_tls=record.verify_tls,
            ca_cert_pem=record.ca_cert_pem,
            enabled=record.enabled,
            created_at=record.created_at,
            updated_at=record.updated_at,
        )

    @_db_span("accounts.list")
    def list(
        self, *, provider: Provider | None = None, enabled_only: bool = True
    ) -> Sequence[Account]:
        accounts: list[Account] = []
        with self.sessions() as session:
            if provider in {None, Provider.GITHUB}:
                accounts.extend(self._list_github(session, enabled_only))
            if provider in {None, Provider.GITLAB}:
                accounts.extend(self._list_gitlab(session, enabled_only))
            if provider in {None, Provider.SIGNOZ}:
                accounts.extend(self._list_signoz(session, enabled_only))
            if provider in {None, Provider.GRAFANA}:
                accounts.extend(self._list_grafana(session, enabled_only))
            if provider in {None, Provider.COOLIFY}:
                accounts.extend(self._list_coolify(session, enabled_only))
        return sorted(accounts, key=lambda item: (item.provider.value, item.alias))

    @_db_span("accounts.get")
    def get(self, selector: str, *, provider: Provider, enabled_only: bool = True) -> Account:
        value = selector.strip()
        if not value:
            raise KeyError("account selector is required")
        with self.sessions() as session:
            if provider is Provider.GITHUB:
                return self._find_github(session, value, selector, enabled_only)
            if provider is Provider.GITLAB:
                return self._find_gitlab(session, value, selector, enabled_only)
            if provider is Provider.SIGNOZ:
                return self._find_signoz(session, value, selector, enabled_only)
            if provider is Provider.GRAFANA:
                return self._find_grafana(session, value, selector, enabled_only)
            return self._find_coolify(session, value, selector, enabled_only)

    @_db_span("accounts.save")
    def save(
        self,
        account: Account,
        *,
        encrypted_credential: str | None = None,
        expected_updated_at: datetime | None = None,
    ) -> Account:
        if expected_updated_at is not None:
            return self._save_expected(account, encrypted_credential, expected_updated_at)
        with self.sessions.begin() as session:
            record: AccountRecord
            if account.provider is Provider.GITHUB:
                record = session.get(GitHubAccountRecord, account.id) or GitHubAccountRecord(
                    id=account.id
                )
                session.add(record)
                record.app_id = account.external_id
            elif account.provider is Provider.GITLAB:
                record = session.get(GitLabAccountRecord, account.id) or GitLabAccountRecord(
                    id=account.id
                )
                session.add(record)
                record.base_url = account.base_url
                record.verify_tls = account.verify_tls
                record.ca_cert_pem = account.ca_cert_pem
            elif account.provider is Provider.SIGNOZ:
                record = session.get(SigNozAccountRecord, account.id) or SigNozAccountRecord(
                    id=account.id
                )
                session.add(record)
                record.base_url = account.base_url
                record.verify_tls = account.verify_tls
                record.ca_cert_pem = account.ca_cert_pem
            elif account.provider is Provider.GRAFANA:
                record = session.get(GrafanaAccountRecord, account.id) or GrafanaAccountRecord(
                    id=account.id
                )
                session.add(record)
                record.base_url = account.base_url
                record.verify_tls = account.verify_tls
                record.ca_cert_pem = account.ca_cert_pem
            else:
                record = session.get(CoolifyAccountRecord, account.id) or CoolifyAccountRecord(
                    id=account.id
                )
                session.add(record)
                record.base_url = account.base_url
                record.verify_tls = account.verify_tls
                record.ca_cert_pem = account.ca_cert_pem
            record.alias = account.alias
            record.auth_type = account.auth_type.value
            record.enabled = account.enabled
            record.created_at = account.created_at
            record.updated_at = account.updated_at
            if encrypted_credential is not None:
                record.encrypted_credential = encrypted_credential
        return account

    @_db_span("accounts.delete")
    def delete(self, account_id: str, *, provider: Provider) -> None:
        with self.sessions.begin() as session:
            record: AccountRecord | None
            if provider is Provider.GITHUB:
                record = session.get(GitHubAccountRecord, account_id)
            elif provider is Provider.GITLAB:
                record = session.get(GitLabAccountRecord, account_id)
            elif provider is Provider.SIGNOZ:
                record = session.get(SigNozAccountRecord, account_id)
            elif provider is Provider.GRAFANA:
                record = session.get(GrafanaAccountRecord, account_id)
            else:
                record = session.get(CoolifyAccountRecord, account_id)
            if record is not None:
                session.delete(record)

    @_db_span("accounts.set_credential")
    def set_credential(self, account_id: str, encrypted_value: str, *, provider: Provider) -> None:
        with self.sessions.begin() as session:
            record: AccountRecord | None
            if provider is Provider.GITHUB:
                record = session.get(GitHubAccountRecord, account_id)
            elif provider is Provider.GITLAB:
                record = session.get(GitLabAccountRecord, account_id)
            elif provider is Provider.SIGNOZ:
                record = session.get(SigNozAccountRecord, account_id)
            elif provider is Provider.GRAFANA:
                record = session.get(GrafanaAccountRecord, account_id)
            else:
                record = session.get(CoolifyAccountRecord, account_id)
            if record is None:
                raise KeyError(f"account not found: {account_id}")
            record.encrypted_credential = encrypted_value
            record.updated_at = datetime.now(UTC)

    @_db_span("accounts.credential")
    def credential(self, account_id: str, *, provider: Provider) -> str:
        with self.sessions() as session:
            record: AccountRecord | None
            if provider is Provider.GITHUB:
                record = session.get(GitHubAccountRecord, account_id)
            elif provider is Provider.GITLAB:
                record = session.get(GitLabAccountRecord, account_id)
            elif provider is Provider.SIGNOZ:
                record = session.get(SigNozAccountRecord, account_id)
            elif provider is Provider.GRAFANA:
                record = session.get(GrafanaAccountRecord, account_id)
            else:
                record = session.get(CoolifyAccountRecord, account_id)
            if record is None or not record.encrypted_credential:
                raise KeyError(f"credential not configured for account: {account_id}")
            return str(record.encrypted_credential)

    def _find_github(
        self, session: Session, value: str, selector: str, enabled_only: bool
    ) -> Account:
        stmt = select(GitHubAccountRecord).where(
            or_(GitHubAccountRecord.id == value, GitHubAccountRecord.alias == value.casefold())
        )
        if enabled_only:
            stmt = stmt.where(GitHubAccountRecord.enabled.is_(True))
        record = session.scalar(stmt)
        if record is None:
            raise KeyError(f"GitHub account not found: {selector}")
        return self._github_domain(record)

    def _find_gitlab(
        self, session: Session, value: str, selector: str, enabled_only: bool
    ) -> Account:
        stmt = select(GitLabAccountRecord).where(
            or_(GitLabAccountRecord.id == value, GitLabAccountRecord.alias == value.casefold())
        )
        if enabled_only:
            stmt = stmt.where(GitLabAccountRecord.enabled.is_(True))
        record = session.scalar(stmt)
        if record is None:
            raise KeyError(f"GitLab account not found: {selector}")
        return self._gitlab_domain(record)

    def _find_signoz(
        self, session: Session, value: str, selector: str, enabled_only: bool
    ) -> Account:
        stmt = select(SigNozAccountRecord).where(
            or_(SigNozAccountRecord.id == value, SigNozAccountRecord.alias == value.casefold())
        )
        if enabled_only:
            stmt = stmt.where(SigNozAccountRecord.enabled.is_(True))
        record = session.scalar(stmt)
        if record is None:
            raise KeyError(f"SigNoz account not found: {selector}")
        return self._signoz_domain(record)

    def _find_coolify(
        self, session: Session, value: str, selector: str, enabled_only: bool
    ) -> Account:
        stmt = select(CoolifyAccountRecord).where(
            or_(CoolifyAccountRecord.id == value, CoolifyAccountRecord.alias == value.casefold())
        )
        if enabled_only:
            stmt = stmt.where(CoolifyAccountRecord.enabled.is_(True))
        record = session.scalar(stmt)
        if record is None:
            raise KeyError(f"Coolify account not found: {selector}")
        return self._coolify_domain(record)

    def _find_grafana(
        self, session: Session, value: str, selector: str, enabled_only: bool
    ) -> Account:
        stmt = select(GrafanaAccountRecord).where(
            or_(GrafanaAccountRecord.id == value, GrafanaAccountRecord.alias == value.casefold())
        )
        if enabled_only:
            stmt = stmt.where(GrafanaAccountRecord.enabled.is_(True))
        record = session.scalar(stmt)
        if record is None:
            raise KeyError(f"Grafana account not found: {selector}")
        return self._grafana_domain(record)

    def _save_expected(
        self, account: Account, encrypted_credential: str | None, expected_updated_at: datetime
    ) -> Account:
        model: (
            type[GitHubAccountRecord]
            | type[GitLabAccountRecord]
            | type[SigNozAccountRecord]
            | type[CoolifyAccountRecord]
            | type[GrafanaAccountRecord]
        )
        values: AccountUpdateValues = {
            "alias": account.alias,
            "auth_type": account.auth_type.value,
            "enabled": account.enabled,
            "updated_at": account.updated_at,
        }
        if account.provider is Provider.GITHUB:
            model = GitHubAccountRecord
            values["app_id"] = account.external_id
        elif account.provider is Provider.GITLAB:
            model = GitLabAccountRecord
            values["base_url"] = account.base_url
            values["verify_tls"] = account.verify_tls
            values["ca_cert_pem"] = account.ca_cert_pem
        elif account.provider is Provider.SIGNOZ:
            model = SigNozAccountRecord
            values["base_url"] = account.base_url
            values["verify_tls"] = account.verify_tls
            values["ca_cert_pem"] = account.ca_cert_pem
        elif account.provider is Provider.GRAFANA:
            model = GrafanaAccountRecord
            values["base_url"] = account.base_url
            values["verify_tls"] = account.verify_tls
            values["ca_cert_pem"] = account.ca_cert_pem
        else:
            model = CoolifyAccountRecord
            values["base_url"] = account.base_url
            values["verify_tls"] = account.verify_tls
            values["ca_cert_pem"] = account.ca_cert_pem
        if encrypted_credential is not None:
            values["encrypted_credential"] = encrypted_credential
        with self.sessions.begin() as session:
            result = cast(
                CursorResult[object],
                session.execute(
                    update(model)
                    .where(model.id == account.id, model.updated_at == expected_updated_at)
                    .values(**values)
                ),
            )
            if result.rowcount != 1:
                raise AccountConflictError("account changed since it was loaded")
        return account

    def _list_github(self, session: Session, enabled_only: bool) -> Sequence[Account]:
        github_stmt = select(GitHubAccountRecord)
        if enabled_only:
            github_stmt = github_stmt.where(GitHubAccountRecord.enabled.is_(True))
        return [self._github_domain(row) for row in session.scalars(github_stmt).all()]

    def _list_gitlab(self, session: Session, enabled_only: bool) -> Sequence[Account]:
        gitlab_stmt = select(GitLabAccountRecord)
        if enabled_only:
            gitlab_stmt = gitlab_stmt.where(GitLabAccountRecord.enabled.is_(True))
        return [self._gitlab_domain(row) for row in session.scalars(gitlab_stmt).all()]

    def _list_signoz(self, session: Session, enabled_only: bool) -> Sequence[Account]:
        signoz_stmt = select(SigNozAccountRecord)
        if enabled_only:
            signoz_stmt = signoz_stmt.where(SigNozAccountRecord.enabled.is_(True))
        return [self._signoz_domain(row) for row in session.scalars(signoz_stmt).all()]

    def _list_coolify(self, session: Session, enabled_only: bool) -> Sequence[Account]:
        coolify_stmt = select(CoolifyAccountRecord)
        if enabled_only:
            coolify_stmt = coolify_stmt.where(CoolifyAccountRecord.enabled.is_(True))
        return [self._coolify_domain(row) for row in session.scalars(coolify_stmt).all()]

    def _list_grafana(self, session: Session, enabled_only: bool) -> Sequence[Account]:
        grafana_stmt = select(GrafanaAccountRecord)
        if enabled_only:
            grafana_stmt = grafana_stmt.where(GrafanaAccountRecord.enabled.is_(True))
        return [self._grafana_domain(row) for row in session.scalars(grafana_stmt).all()]


class SqlAlchemyInvocationRepository:
    def __init__(self, sessions: sessionmaker[Session]) -> None:
        self.sessions = sessions

    @staticmethod
    def _config(session: Session) -> ControlPanelConfigRecord:
        config = session.get(ControlPanelConfigRecord, 1)
        if config is None:
            config = ControlPanelConfigRecord(id=1)
            session.add(config)
            session.flush()
        return config

    @staticmethod
    def _cleanup_in_session(session: Session, config: ControlPanelConfigRecord) -> int:
        cutoff = datetime.now(UTC) - timedelta(days=max(config.logging_retention_days, 1))
        removed_result = cast(
            CursorResult[object],
            session.execute(delete(InvocationRecord).where(InvocationRecord.occurred_at < cutoff)),
        )
        removed = removed_result.rowcount or 0
        count = session.scalar(select(func.count()).select_from(InvocationRecord)) or 0
        overflow = count - max(config.logging_max_records, 100)
        if overflow > 0:
            stale_ids = (
                select(InvocationRecord.id)
                .order_by(InvocationRecord.occurred_at.asc(), InvocationRecord.id.asc())
                .limit(overflow)
            )
            overflow_result = cast(
                CursorResult[object],
                session.execute(delete(InvocationRecord).where(InvocationRecord.id.in_(stale_ids))),
            )
            removed += overflow_result.rowcount or 0
        return int(removed)

    @staticmethod
    def _record(invocation: Invocation, *, capture_payloads: bool) -> InvocationRecord:
        return InvocationRecord(
            id=invocation.id,
            request_id=invocation.request_id,
            module=invocation.module,
            tool=invocation.tool,
            account_id=invocation.account_id,
            provider=invocation.provider,
            status=invocation.status,
            duration_ms=invocation.duration_ms,
            error_type=invocation.error_type,
            arguments_json=invocation.arguments_json if capture_payloads else "",
            result_json=invocation.result_json if capture_payloads else "",
            error_message=invocation.error_message if capture_payloads else "",
            occurred_at=invocation.occurred_at,
        )

    def append(self, invocation: Invocation, *, capture_payloads: bool = True) -> None:
        self.append_many([invocation], capture_payloads=capture_payloads)

    @_db_span("audit.append_many")
    def append_many(
        self, invocations: Sequence[Invocation], *, capture_payloads: bool = True
    ) -> None:
        if not invocations:
            return
        trace.get_current_span().set_attribute("db.batch.size", len(invocations))
        with self.sessions.begin() as session:
            session.add_all(
                [
                    self._record(invocation, capture_payloads=capture_payloads)
                    for invocation in invocations
                ]
            )

    @staticmethod
    def _invocation(row: InvocationRecord) -> Invocation:
        return Invocation(
            id=row.id,
            request_id=row.request_id,
            module=row.module,
            tool=row.tool,
            account_id=row.account_id,
            provider=row.provider,
            status=cast(Literal["success", "error"], row.status),
            duration_ms=row.duration_ms,
            error_type=row.error_type,
            arguments_json=row.arguments_json,
            result_json=row.result_json,
            error_message=row.error_message,
            occurred_at=row.occurred_at,
        )

    def query(self, query: InvocationQuery) -> InvocationPage:
        filters: list[ColumnElement[bool]] = []
        if query.module:
            filters.append(InvocationRecord.module == query.module)
        if query.tool:
            filters.append(InvocationRecord.tool == query.tool)
        if query.provider:
            filters.append(InvocationRecord.provider == query.provider)
        if query.account_id:
            filters.append(InvocationRecord.account_id == query.account_id)
        if query.status is not None:
            filters.append(InvocationRecord.status == query.status)
        if query.search:
            pattern = f"%{query.search.strip()}%"
            filters.append(
                or_(
                    InvocationRecord.module.ilike(pattern),
                    InvocationRecord.tool.ilike(pattern),
                    InvocationRecord.request_id.ilike(pattern),
                    InvocationRecord.provider.ilike(pattern),
                    InvocationRecord.account_id.ilike(pattern),
                )
            )
        with self.sessions() as session:
            total = (
                session.scalar(select(func.count()).select_from(InvocationRecord).where(*filters))
                or 0
            )
            stmt = select(InvocationRecord).where(*filters)
            if query.cursor_at is not None and query.cursor_id:
                stmt = stmt.where(
                    or_(
                        InvocationRecord.occurred_at < query.cursor_at,
                        and_(
                            InvocationRecord.occurred_at == query.cursor_at,
                            InvocationRecord.id < query.cursor_id,
                        ),
                    )
                )
            elif query.offset:
                stmt = stmt.offset(query.offset)
            rows = session.scalars(
                stmt.order_by(
                    InvocationRecord.occurred_at.desc(), InvocationRecord.id.desc()
                ).limit(query.limit + 1)
            ).all()
        has_more = len(rows) > query.limit
        visible = rows[: query.limit]
        events = [self._invocation(row) for row in visible]
        tail = visible[-1] if visible and has_more else None
        return InvocationPage(
            events=events,
            total=int(total),
            count=len(events),
            has_more=has_more,
            next_cursor_at=tail.occurred_at if tail is not None else None,
            next_cursor_id=tail.id if tail is not None else "",
        )

    def recent(self, *, limit: int = 100) -> Sequence[Invocation]:
        return self.query(InvocationQuery(limit=max(1, min(limit, 500)))).events

    def clear(self) -> int:
        with self.sessions.begin() as session:
            count = session.scalar(select(func.count()).select_from(InvocationRecord)) or 0
            session.execute(delete(InvocationRecord))
            return int(count)

    def delete(self, invocation_id: str) -> bool:
        with self.sessions.begin() as session:
            result = cast(
                CursorResult[object],
                session.execute(
                    delete(InvocationRecord).where(InvocationRecord.id == invocation_id)
                ),
            )
            return bool(result.rowcount)

    def summary(self) -> InvocationSummary:
        with self.sessions() as session:
            total = session.scalar(select(func.count()).select_from(InvocationRecord)) or 0
            errors = (
                session.scalar(
                    select(func.count())
                    .select_from(InvocationRecord)
                    .where(InvocationRecord.status == "error")
                )
                or 0
            )
            average = session.scalar(select(func.avg(InvocationRecord.duration_ms))) or 0.0
        return InvocationSummary(
            total=int(total),
            errors=int(errors),
            error_rate=round(float(errors) * 100.0 / float(total), 1) if total else 0.0,
            average_duration_ms=round(float(average), 1),
        )

    @_db_span("audit.cleanup")
    def cleanup(self) -> int:
        with self.sessions.begin() as session:
            return self._cleanup_in_session(session, self._config(session))


class SqlAlchemySnapshotRepository:
    def __init__(self, sessions: sessionmaker[Session]) -> None:
        self.sessions = sessions

    @staticmethod
    def _contract(
        record: CachedSnapshotRecord,
    ) -> tuple[SnapshotCategory, SnapshotParameters, type[SnapshotPayload]]:
        category: SnapshotCategory = TypeAdapter(SnapshotCategory).validate_python(record.category)
        parameters_model = (
            CoverageSnapshotParameters
            if category == "reverse_coverage"
            else EmptySnapshotParameters
        )
        payload_model: type[SnapshotPayload]
        if category == "workspace_stats":
            payload_model = FileStats
        elif category == "reverse_overview":
            payload_model = AnalysisOverview
        else:
            payload_model = CoverageResult
        return category, parameters_model.model_validate_json(record.parameters_json), payload_model

    @classmethod
    def _domain(cls, record: CachedSnapshotRecord) -> CachedSnapshot:
        category, parameters, payload_model = cls._contract(record)
        snapshot = CachedSnapshot(
            key=record.key,
            category=category,
            parameters=parameters,
            refresh_after_seconds=record.refresh_after_seconds,
            status=record.status,
            updated_at=record.updated_at,
            attempted_at=record.attempted_at,
            error_type=record.error_type,
            error_message=record.error_message,
            created_at=record.created_at,
        )
        try:
            raw_payload = json_loads(record.payload_json, context="cached snapshot payload")
            snapshot.payload = (
                None if raw_payload == {} else payload_model.model_validate(raw_payload)
            )
        except ValueError:
            snapshot.status = "pending"
            snapshot.updated_at = None
            snapshot.attempted_at = None
            snapshot.error_type = "SnapshotContractMismatch"
            snapshot.error_message = (
                "Cached snapshot does not match its contract; refresh required."
            )
            record.payload_json = "{}"
            record.status = snapshot.status
            record.updated_at = None
            record.attempted_at = None
            record.error_type = snapshot.error_type
            record.error_message = snapshot.error_message
        return snapshot

    @_db_span("snapshots.ensure")
    def ensure(
        self,
        key: str,
        *,
        category: SnapshotCategory,
        parameters: SnapshotParameters | None = None,
        refresh_after_seconds: int,
    ) -> CachedSnapshot:
        arguments = parameters if parameters is not None else EmptySnapshotParameters()
        validate_snapshot_contract(category, arguments, None)
        now = datetime.now(UTC)
        with self.sessions.begin() as session:
            record = session.get(CachedSnapshotRecord, key)
            if record is None:
                record = CachedSnapshotRecord(
                    key=key,
                    category=category,
                    parameters_json=arguments.model_dump_json(),
                    refresh_after_seconds=refresh_after_seconds,
                    created_at=now,
                )
                session.add(record)
            else:
                record.category = category
                record.parameters_json = arguments.model_dump_json()
                record.refresh_after_seconds = refresh_after_seconds
            session.flush()
            return self._domain(record)

    @_db_span("snapshots.get")
    def get(self, key: str) -> CachedSnapshot | None:
        with self.sessions.begin() as session:
            record = session.get(CachedSnapshotRecord, key)
            return self._domain(record) if record is not None else None

    @_db_span("snapshots.list_category")
    def list_category(
        self, category: SnapshotCategory, *, limit: int = 1000
    ) -> Sequence[CachedSnapshot]:
        size = max(1, min(limit, 5000))
        with self.sessions.begin() as session:
            rows = session.scalars(
                select(CachedSnapshotRecord)
                .where(CachedSnapshotRecord.category == category)
                .order_by(CachedSnapshotRecord.created_at.asc())
                .limit(size)
            ).all()
            return [self._domain(row) for row in rows]

    @_db_span("snapshots.mark_attempt")
    def mark_attempt(self, key: str, *, status: str = "refreshing") -> None:
        with self.sessions.begin() as session:
            record = session.get(CachedSnapshotRecord, key)
            if record is None:
                raise KeyError(key)
            record.attempted_at = datetime.now(UTC)
            record.status = status

    @_db_span("snapshots.store_success")
    def store_success(self, key: str, payload: SnapshotPayload) -> CachedSnapshot:
        now = datetime.now(UTC)
        with self.sessions.begin() as session:
            record = session.get(CachedSnapshotRecord, key)
            if record is None:
                raise KeyError(key)
            category, parameters, _ = self._contract(record)
            validate_snapshot_contract(category, parameters, payload)
            record.payload_json = payload.model_dump_json(exclude_unset=True)
            record.status = "ready"
            record.updated_at = now
            record.attempted_at = now
            record.error_type = ""
            record.error_message = ""
            session.flush()
            return self._domain(record)

    @_db_span("snapshots.store_error")
    def store_error(self, key: str, exc: Exception) -> CachedSnapshot:
        now = datetime.now(UTC)
        with self.sessions.begin() as session:
            record = session.get(CachedSnapshotRecord, key)
            if record is None:
                raise KeyError(key)
            record.status = "error"
            record.attempted_at = now
            record.error_type = type(exc).__name__
            record.error_message = str(exc)[:4096]
            session.flush()
            return self._domain(record)


class SqlAlchemyControlPanelConfigRepository:
    def __init__(self, sessions: sessionmaker[Session]) -> None:
        self.sessions = sessions

    @staticmethod
    def _domain(record: ControlPanelConfigRecord) -> ControlPanelConfig:
        return ControlPanelConfig(
            logging_enabled=record.logging_enabled,
            logging_capture_payloads=record.logging_capture_payloads,
            logging_retention_days=record.logging_retention_days,
            logging_max_records=record.logging_max_records,
            maintenance_interval_minutes=record.maintenance_interval_minutes,
        )

    @_db_span("config.get")
    def get(self) -> ControlPanelConfig:
        with self.sessions.begin() as session:
            record = session.get(ControlPanelConfigRecord, 1)
            if record is None:
                record = ControlPanelConfigRecord(id=1)
                session.add(record)
                session.flush()
            return self._domain(record)

    @_db_span("config.save")
    def save(self, config: ControlPanelConfig) -> ControlPanelConfig:
        with self.sessions.begin() as session:
            record = session.get(ControlPanelConfigRecord, 1)
            if record is None:
                record = ControlPanelConfigRecord(id=1)
                session.add(record)
            for name, value in config.model_dump().items():
                setattr(record, name, value)
        return config


class SqlAlchemyRuntimeSettingsRepository:
    def __init__(self, sessions: sessionmaker[Session]) -> None:
        self.sessions = sessions

    @staticmethod
    def _domain(record: RuntimeSettingsRecord) -> TerminalRuntimePolicy:
        return TerminalRuntimePolicy(
            max_concurrent_processes=record.terminal_max_concurrent_processes,
            max_exec_timeout_seconds=record.terminal_max_exec_timeout_seconds,
            max_job_runtime_seconds=record.terminal_max_job_runtime_seconds,
        )

    @_db_span("runtime.terminal.get")
    def get_terminal_policy(self) -> TerminalRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(RuntimeSettingsRecord, 1)
            if record is None:
                record = RuntimeSettingsRecord(id=1)
                session.add(record)
                session.flush()
            elif (
                record.terminal_max_exec_timeout_seconds == 300
                and record.terminal_max_job_runtime_seconds == 3600
            ):
                record.terminal_max_exec_timeout_seconds = 21600
                record.terminal_max_job_runtime_seconds = 43200
                session.flush()
            return self._domain(record)

    @_db_span("runtime.terminal.save")
    def save_terminal_policy(self, policy: TerminalRuntimePolicy) -> TerminalRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(RuntimeSettingsRecord, 1)
            if record is None:
                record = RuntimeSettingsRecord(id=1)
                session.add(record)
            record.terminal_max_concurrent_processes = policy.max_concurrent_processes
            record.terminal_max_exec_timeout_seconds = policy.max_exec_timeout_seconds
            record.terminal_max_job_runtime_seconds = policy.max_job_runtime_seconds
        return policy

    @_db_span("runtime.mcp.get")
    def get_mcp_policy(self) -> McpRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(McpRuntimeSettingsRecord, 1)
            if record is None:
                record = McpRuntimeSettingsRecord(id=1)
                session.add(record)
                session.flush()
            return McpRuntimePolicy(call_timeout_seconds=record.call_timeout_seconds)

    @_db_span("runtime.mcp.save")
    def save_mcp_policy(self, policy: McpRuntimePolicy) -> McpRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(McpRuntimeSettingsRecord, 1)
            if record is None:
                record = McpRuntimeSettingsRecord(id=1)
                session.add(record)
            record.call_timeout_seconds = policy.call_timeout_seconds
        return policy

    @_db_span("runtime.grafana.get")
    def get_grafana_policy(self) -> GrafanaPolicy:
        with self.sessions.begin() as session:
            record = session.get(GrafanaRuntimeSettingsRecord, 1)
            if record is None:
                # Missing authority must never silently enable tools.
                raise RuntimeError("Grafana policy row missing")
            return GrafanaPolicy.model_validate(
                {
                    "enabled_categories": json_loads(record.enabled_categories_json),
                    "writes_enabled": record.writes_enabled,
                    "revision": record.revision,
                }
            )

    @_db_span("runtime.grafana.save")
    def save_grafana_policy(self, policy: GrafanaPolicy) -> GrafanaPolicy:
        import json

        with self.sessions.begin() as session:
            result = session.execute(
                update(GrafanaRuntimeSettingsRecord)
                .where(
                    GrafanaRuntimeSettingsRecord.id == 1,
                    GrafanaRuntimeSettingsRecord.revision == policy.revision,
                )
                .values(
                    enabled_categories_json=json.dumps(policy.enabled_categories),
                    writes_enabled=policy.writes_enabled,
                    revision=policy.revision + 1,
                )
                .returning(GrafanaRuntimeSettingsRecord.revision)
            )
            if result.scalar_one_or_none() != policy.revision + 1:
                raise GrafanaPolicyConflict("Grafana policy revision changed")
        return policy.model_copy(update={"revision": policy.revision + 1})

    @_db_span("runtime.github.get")
    def get_github_policy(self) -> GitHubRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(GitHubRuntimeSettingsRecord, 1)
            if record is None:
                record = GitHubRuntimeSettingsRecord(id=1)
                session.add(record)
                session.flush()
            return GitHubRuntimePolicy(
                local_first_guidance=record.local_first_guidance,
                local_git_transport_enabled=record.local_git_transport_enabled,
                remote_source_mutations_enabled=record.remote_source_mutations_enabled,
            )

    @_db_span("runtime.github.save")
    def save_github_policy(self, policy: GitHubRuntimePolicy) -> GitHubRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(GitHubRuntimeSettingsRecord, 1)
            if record is None:
                record = GitHubRuntimeSettingsRecord(id=1)
                session.add(record)
            record.local_first_guidance = policy.local_first_guidance
            record.local_git_transport_enabled = policy.local_git_transport_enabled
            record.remote_source_mutations_enabled = policy.remote_source_mutations_enabled
        return policy

    @_db_span("runtime.gitlab.get")
    def get_gitlab_policy(self) -> GitLabRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(GitLabRuntimeSettingsRecord, 1)
            if record is None:
                record = GitLabRuntimeSettingsRecord(id=1)
                session.add(record)
                session.flush()
            return GitLabRuntimePolicy(
                local_first_guidance=record.local_first_guidance,
                local_git_transport_enabled=record.local_git_transport_enabled,
                remote_source_mutations_enabled=record.remote_source_mutations_enabled,
            )

    @_db_span("runtime.gitlab.save")
    def save_gitlab_policy(self, policy: GitLabRuntimePolicy) -> GitLabRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(GitLabRuntimeSettingsRecord, 1)
            if record is None:
                record = GitLabRuntimeSettingsRecord(id=1)
                session.add(record)
            record.local_first_guidance = policy.local_first_guidance
            record.local_git_transport_enabled = policy.local_git_transport_enabled
            record.remote_source_mutations_enabled = policy.remote_source_mutations_enabled
        return policy

    @staticmethod
    def _browser_domain(record: BrowserRuntimeSettingsRecord) -> BrowserRuntimePolicy:
        return BrowserRuntimePolicy(
            external_enabled=record.external_enabled,
            external_mcp_url=record.external_mcp_url,
            call_timeout_seconds=record.call_timeout_seconds,
            auto_disconnect_enabled=record.auto_disconnect_enabled,
            idle_timeout_seconds=record.idle_timeout_seconds,
            profile_dir_name=record.profile_dir_name,
            extension_token_configured=bool(record.encrypted_extension_token),
        )

    @_db_span("runtime.browser.get")
    def get_browser_policy(self) -> BrowserRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(BrowserRuntimeSettingsRecord, 1)
            if record is None:
                record = BrowserRuntimeSettingsRecord(id=1)
                session.add(record)
                session.flush()
            return self._browser_domain(record)

    @_db_span("runtime.browser.save")
    def save_browser_policy(
        self,
        policy: BrowserRuntimePolicy,
        *,
        encrypted_extension_token: str | None = None,
        clear_extension_token: bool = False,
    ) -> BrowserRuntimePolicy:
        with self.sessions.begin() as session:
            record = session.get(BrowserRuntimeSettingsRecord, 1)
            if record is None:
                record = BrowserRuntimeSettingsRecord(id=1)
                session.add(record)
            record.external_enabled = policy.external_enabled
            record.external_mcp_url = policy.external_mcp_url
            record.call_timeout_seconds = policy.call_timeout_seconds
            record.auto_disconnect_enabled = policy.auto_disconnect_enabled
            record.idle_timeout_seconds = policy.idle_timeout_seconds
            record.profile_dir_name = policy.profile_dir_name
            if clear_extension_token:
                record.encrypted_extension_token = ""
            elif encrypted_extension_token is not None:
                record.encrypted_extension_token = encrypted_extension_token
            session.flush()
            return self._browser_domain(record)

    @_db_span("runtime.browser.token")
    def browser_extension_token(self) -> str:
        with self.sessions.begin() as session:
            record = session.get(BrowserRuntimeSettingsRecord, 1)
            if record is None or not record.encrypted_extension_token:
                return ""
            return str(record.encrypted_extension_token)
