from __future__ import annotations

import ssl
import time
import urllib.error
import urllib.parse
import urllib.request

import jwt
from briareus_json_values import json_loads, json_object

from control_panel_api.domain.accounts import Account, AuthType, Provider
from control_panel_api.domain.verification import (
    ConnectionVerification,
    CoolifyVerification,
    GitHubIdentity,
    GitHubVerification,
    GitLabIdentity,
    GitLabVerification,
    GrafanaVerification,
    SigNozVerification,
)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(
        self,
        req: urllib.request.Request,
        fp: object,
        code: int,
        msg: str,
        headers: object,
        newurl: str,
    ) -> None:
        del req, fp, code, msg, headers, newurl
        return


class ProviderConnectionVerifier:
    def verify(self, account: Account, credential: str) -> ConnectionVerification:
        if account.provider is Provider.GITHUB:
            return self._verify_github(account, credential)
        if account.provider is Provider.GITLAB:
            return self._verify_gitlab(account, credential)
        if account.provider is Provider.SIGNOZ:
            return self._verify_signoz(account, credential)
        if account.provider is Provider.GRAFANA:
            return self._verify_grafana(account, credential)
        return self._verify_coolify(account, credential)

    @staticmethod
    def _verify_github(account: Account, credential: str) -> GitHubVerification:
        headers = {
            "Accept": "application/vnd.github+json",
            "User-Agent": "briareus-control-panel-api",
            "X-GitHub-Api-Version": "2026-03-10",
        }
        endpoint = "/user"
        if account.auth_type is AuthType.GITHUB_APP:
            if not account.external_id.isdigit():
                raise ValueError("GitHub App external_id must be numeric APP_ID")
            now = int(time.time())
            token = jwt.encode(
                {"iat": now - 60, "exp": now + 9 * 60, "iss": account.external_id},
                credential.replace("\\n", "\n"),
                algorithm="RS256",
            )
            headers["Authorization"] = f"Bearer {token}"
            endpoint = "/app"
        elif account.auth_type is AuthType.GITHUB_TOKEN:
            headers["Authorization"] = f"Bearer {credential.strip()}"
        else:
            raise ValueError("unsupported GitHub auth type")
        request = urllib.request.Request(
            account.base_url.rstrip("/") + endpoint,
            method="GET",
            headers=headers,
        )
        try:
            with urllib.request.urlopen(request, timeout=15) as response:
                raw = response.read()
        except urllib.error.HTTPError as exc:
            detail = exc.read()[:2048].decode("utf-8", "replace")
            raise ValueError(f"GitHub verification failed HTTP {exc.code}: {detail}") from exc
        except urllib.error.URLError as exc:
            raise ValueError(f"GitHub verification transport error: {exc.reason}") from exc
        data = GitHubIdentity.model_validate_json(raw)
        return GitHubVerification(
            account=account.alias,
            auth_type=account.auth_type.value,
            app_id=account.external_id or None,
            login=data.login,
            slug=data.slug,
            name=data.name,
        )

    @staticmethod
    def _context(account: Account) -> ssl.SSLContext | None:
        parsed = urllib.parse.urlsplit(account.base_url)
        if parsed.scheme != "https":
            return None
        if not account.verify_tls:
            return ssl._create_unverified_context()
        if account.ca_cert_pem:
            return ssl.create_default_context(cadata=account.ca_cert_pem.replace("\\n", "\n"))
        return ssl.create_default_context()

    @classmethod
    def _verify_signoz(cls, account: Account, token: str) -> SigNozVerification:
        request = urllib.request.Request(
            account.base_url.rstrip("/") + "/api/v1/service_accounts/me",
            method="GET",
            headers={
                "Accept": "application/json",
                "SIGNOZ-API-KEY": token.strip(),
                "User-Agent": "briareus-control-panel-api",
            },
        )
        try:
            with urllib.request.urlopen(
                request,
                timeout=15,
                context=cls._context(account),
            ) as response:
                raw = response.read()
        except urllib.error.HTTPError as exc:
            detail = exc.read()[:2048].decode("utf-8", "replace")
            raise ValueError(f"SigNoz verification failed HTTP {exc.code}: {detail}") from exc
        except urllib.error.URLError as exc:
            raise ValueError(f"SigNoz verification transport error: {exc.reason}") from exc
        data = json_object(json_loads(raw, context="SigNoz service account verification"))
        return SigNozVerification(
            account=account.alias, base_url=account.base_url, service_account=data
        )

    @classmethod
    def _verify_grafana(cls, account: Account, token: str) -> GrafanaVerification:
        # A health endpoint is often public: verify authenticated dashboard search.
        request = urllib.request.Request(
            account.base_url.rstrip("/") + "/api/search?limit=1",
            method="GET",
            headers={
                "Accept": "application/json",
                "Authorization": f"Bearer {token.strip()}",
                "User-Agent": "briareus-control-panel-api",
            },
        )
        opener = urllib.request.build_opener(
            _NoRedirect(), urllib.request.HTTPSHandler(context=cls._context(account))
        )
        try:
            with opener.open(request, timeout=15) as response:
                raw = response.read(1024 * 1024 + 1)
        except urllib.error.HTTPError as exc:
            raise ValueError(f"Grafana verification failed HTTP {exc.code}") from exc
        except urllib.error.URLError as exc:
            raise ValueError("Grafana verification transport error") from exc
        if len(raw) > 1024 * 1024 or not isinstance(
            json_loads(raw, context="Grafana verification"), list
        ):
            raise ValueError("Grafana verification returned invalid search results")
        return GrafanaVerification(account=account.alias, base_url=account.base_url)

    @classmethod
    def _verify_coolify(cls, account: Account, token: str) -> CoolifyVerification:
        request = urllib.request.Request(
            account.base_url.rstrip("/") + "/api/v1/teams/current",
            method="GET",
            headers={
                "Accept": "application/json",
                "Authorization": f"Bearer {token.strip()}",
                "User-Agent": "briareus-control-panel-api",
            },
        )
        try:
            with urllib.request.urlopen(
                request,
                timeout=15,
                context=cls._context(account),
            ) as response:
                raw = response.read()
        except urllib.error.HTTPError as exc:
            detail = exc.read()[:2048].decode("utf-8", "replace")
            raise ValueError(f"Coolify verification failed HTTP {exc.code}: {detail}") from exc
        except urllib.error.URLError as exc:
            raise ValueError(f"Coolify verification transport error: {exc.reason}") from exc
        data = json_object(json_loads(raw, context="Coolify team verification"))
        return CoolifyVerification(account=account.alias, base_url=account.base_url, team=data)

    @staticmethod
    def _verify_gitlab(account: Account, token: str) -> GitLabVerification:
        parsed = urllib.parse.urlsplit(account.base_url)
        if parsed.scheme not in {"http", "https"} or not parsed.hostname:
            raise ValueError("GitLab base_url must be an http(s) origin")
        headers = {"Accept": "application/json", "User-Agent": "briareus-control-panel-api"}
        if account.auth_type is AuthType.PRIVATE_TOKEN:
            headers["PRIVATE-TOKEN"] = token
        elif account.auth_type is AuthType.BEARER:
            headers["Authorization"] = f"Bearer {token}"
        elif account.auth_type is AuthType.JOB_TOKEN:
            headers["JOB-TOKEN"] = token
        else:
            raise ValueError("unsupported GitLab auth type")

        context: ssl.SSLContext | None = None
        if parsed.scheme == "https":
            if not account.verify_tls:
                context = ssl._create_unverified_context()
            elif account.ca_cert_pem:
                context = ssl.create_default_context(
                    cadata=account.ca_cert_pem.replace("\\n", "\n")
                )
            else:
                context = ssl.create_default_context()
        request = urllib.request.Request(
            account.base_url.rstrip("/") + "/api/v4/user",
            method="GET",
            headers=headers,
        )
        try:
            with urllib.request.urlopen(request, timeout=15, context=context) as response:
                raw = response.read()
        except urllib.error.HTTPError as exc:
            detail = exc.read()[:2048].decode("utf-8", "replace")
            raise ValueError(f"GitLab verification failed HTTP {exc.code}: {detail}") from exc
        except urllib.error.URLError as exc:
            raise ValueError(f"GitLab verification transport error: {exc.reason}") from exc
        data = GitLabIdentity.model_validate_json(raw)
        return GitLabVerification(
            account=account.alias,
            user_id=data.id,
            username=data.username,
            name=data.name,
            base_url=account.base_url,
        )
