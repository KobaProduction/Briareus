from __future__ import annotations

import urllib.parse
from datetime import UTC, datetime
from enum import StrEnum
from uuid import uuid4

from briareus_account_contracts import AccountPublic
from briareus_json_values import StrictModel
from pydantic import Field, field_validator, model_validator


class AccountConflictError(RuntimeError):
    """Raised when an account update targets a stale persisted revision."""


class Provider(StrEnum):
    GITHUB = "github"
    GITLAB = "gitlab"
    SIGNOZ = "signoz"
    COOLIFY = "coolify"
    GRAFANA = "grafana"


class AuthType(StrEnum):
    GITHUB_APP = "github_app"
    GITHUB_TOKEN = "github_token"
    PRIVATE_TOKEN = "private_token"
    BEARER = "bearer"
    JOB_TOKEN = "job_token"
    SIGNOZ_API_KEY = "signoz_api_key"
    COOLIFY_API_TOKEN = "coolify_api_token"
    GRAFANA_SERVICE_TOKEN = "grafana_service_token"


class Account(StrictModel):
    id: str = Field(default_factory=lambda: str(uuid4()), pattern="^[0-9a-f-]{36}$")
    alias: str = Field(min_length=1, max_length=128, pattern="^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
    provider: Provider
    auth_type: AuthType
    base_url: str = Field(default="", max_length=2048)
    external_id: str = Field(default="", max_length=512)
    verify_tls: bool = True
    ca_cert_pem: str = Field(default="", max_length=65536)
    enabled: bool = True
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))
    updated_at: datetime = Field(default_factory=lambda: datetime.now(UTC))

    @field_validator("alias", mode="before")
    @classmethod
    def _normalize_alias(cls, value: str) -> str:
        return value.strip().casefold()

    @field_validator("base_url", "external_id", "ca_cert_pem")
    @classmethod
    def _strip_strings(cls, value: str) -> str:
        return value.strip()

    @model_validator(mode="after")
    def _validate_provider_contract(self) -> Account:
        if self.provider is Provider.GITHUB:
            return self._validate_github_contract()
        default_url = self._external_default_url()
        base_url = (self.base_url or default_url).rstrip("/")
        parsed = urllib.parse.urlsplit(base_url)
        if (
            parsed.scheme not in {"http", "https"}
            or not parsed.hostname
            or parsed.username is not None
            or (parsed.password is not None)
            or parsed.query
            or parsed.fragment
        ):
            raise ValueError(
                f"{self.provider.value} base_url must be an http(s) URL without credentials/query"
            )
        object.__setattr__(self, "base_url", base_url)
        object.__setattr__(self, "external_id", "")
        return self

    def public(self) -> AccountPublic:

        def utc_iso(value: datetime) -> str:
            normalized = (
                value.replace(tzinfo=UTC) if value.tzinfo is None else value.astimezone(UTC)
            )
            return normalized.isoformat()

        return AccountPublic(
            id=self.id,
            alias=self.alias,
            provider=self.provider.value,
            auth_type=self.auth_type.value,
            base_url=self.base_url,
            external_id=self.external_id or None,
            verify_tls=self.verify_tls,
            ca_cert_pem=self.ca_cert_pem or None,
            enabled=self.enabled,
            created_at=utc_iso(self.created_at),
            updated_at=utc_iso(self.updated_at),
        )

    def _validate_github_contract(self) -> Account:
        if self.auth_type not in {AuthType.GITHUB_APP, AuthType.GITHUB_TOKEN}:
            raise ValueError("GitHub auth_type must be github_app or github_token")
        if self.auth_type is AuthType.GITHUB_APP and (not self.external_id):
            raise ValueError("GitHub App accounts require external_id=APP_ID")
        if self.auth_type is AuthType.GITHUB_TOKEN:
            object.__setattr__(self, "external_id", "")
        object.__setattr__(self, "base_url", "https://api.github.com")
        object.__setattr__(self, "verify_tls", True)
        object.__setattr__(self, "ca_cert_pem", "")
        return self

    def _external_default_url(self) -> str:
        if self.provider is Provider.GITLAB:
            if self.auth_type not in {AuthType.PRIVATE_TOKEN, AuthType.BEARER, AuthType.JOB_TOKEN}:
                raise ValueError("GitLab auth_type must be token based")
            default_url = "https://gitlab.com"
        elif self.provider is Provider.SIGNOZ:
            if self.auth_type is not AuthType.SIGNOZ_API_KEY:
                raise ValueError("SigNoz auth_type must be signoz_api_key")
            default_url = ""
        elif self.provider is Provider.GRAFANA:
            if self.auth_type is not AuthType.GRAFANA_SERVICE_TOKEN:
                raise ValueError("Grafana auth_type must be grafana_service_token")
            default_url = ""
        elif self.provider is Provider.COOLIFY:
            if self.auth_type is not AuthType.COOLIFY_API_TOKEN:
                raise ValueError("Coolify auth_type must be coolify_api_token")
            default_url = ""
        else:
            raise ValueError(f"unsupported provider: {self.provider.value}")
        return default_url
