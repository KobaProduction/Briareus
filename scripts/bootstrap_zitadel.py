"""Provision only the isolated local Briareus ZITADEL instance; never print secrets."""

from __future__ import annotations

import argparse
import json
import os
import secrets
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass, field, fields, replace
from pathlib import Path
from urllib.parse import urlsplit


@dataclass(frozen=True)
class ApiItem:
    identifier: str
    name: str
    role_keys: tuple[str, ...] = ()


@dataclass(frozen=True)
class ApiReply:
    identifier: str = ""
    client_id: str = ""
    client_secret: str = field(default="", repr=False)
    items: tuple[ApiItem, ...] = ()
    organization_id: str = ""
    confidential_client: bool = False


@dataclass(frozen=True)
class BootstrapState:
    project_id: str = ""
    subject: str = ""
    app_id: str = ""
    client_id: str = ""  # Historical public app; never reused or changed.
    web_app_id: str = ""
    web_client_id: str = ""
    web_client_secret: str = field(default="", repr=False)
    machine_user_id: str = ""
    machine_client_id: str = ""
    machine_client_secret: str = field(default="", repr=False)


def text_field(payload: object, name: str) -> str:
    if not isinstance(payload, dict):
        return ""
    value = payload.get(name)
    return value if isinstance(value, str) else ""


def role_keys(payload: object) -> tuple[str, ...]:
    value = payload.get("roleKeys", payload.get("roles", [])) if isinstance(payload, dict) else []
    if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
        raise ValueError("provider role keys must be a list of strings")
    return tuple(value)


def parse_reply(payload: object) -> ApiReply:
    if not isinstance(payload, dict):
        raise ValueError("provider response must be a JSON object")
    items: list[ApiItem] = []
    results = payload.get("result", [])
    if not isinstance(results, list):
        raise ValueError("provider search response is invalid")
    for item in results:
        identifier = text_field(item, "id") or text_field(item, "userId")
        items.append(
            ApiItem(
                identifier,
                text_field(item, "name") or text_field(item, "userName") or text_field(item, "key"),
                role_keys(item),
            )
        )
    return ApiReply(
        text_field(payload, "id") or text_field(payload, "userId") or text_field(payload, "appId"),
        text_field(payload, "clientId"),
        text_field(payload, "clientSecret"),
        tuple(items),
        text_field(payload.get("org"), "id"),
        isinstance(payload.get("app"), dict)
        and text_field(payload["app"].get("oidcConfig"), "authMethodType")
        == "OIDC_AUTH_METHOD_TYPE_BASIC",
    )


class LocalIdentityApi:
    def __init__(self, issuer: str, token: str) -> None:
        origin = urlsplit(issuer)
        if (
            origin.scheme != "http"
            or not origin.hostname
            or not origin.hostname.endswith(".localhost")
            or origin.port != 18081
            or origin.username
            or origin.password
            or origin.query
            or origin.fragment
            or origin.path not in ("", "/")
        ):
            raise ValueError("bootstrap is restricted to the isolated local identity issuer")
        self.issuer = issuer
        self.token = token

    def request(self, path: str, payload: object, *, method: str = "POST") -> ApiReply:
        request = urllib.request.Request(
            "http://127.0.0.1:18081" + path,
            data=json.dumps(payload).encode() if method != "GET" else None,
            headers={
                "Authorization": "Bearer " + self.token,
                "Content-Type": "application/json",
                "Host": urlsplit(self.issuer).netloc,
            },
            method=method,
        )
        try:
            with urllib.request.urlopen(request, timeout=20) as response:
                return parse_reply(json.load(response))
        except urllib.error.HTTPError as error:
            raise RuntimeError(
                f"local identity API rejected {method} {path}: HTTP {error.code}"
            ) from None

    def find(self, path: str, query_name: str, name: str) -> str:
        query = {
            "queries": [
                {
                    query_name: {
                        "name" if query_name == "nameQuery" else "userName": name,
                        "method": "TEXT_QUERY_METHOD_EQUALS",
                    }
                }
            ]
        }
        reply = self.request(path, query)
        if len(reply.items) > 1:
            raise RuntimeError("ambiguous existing local identity resource; refusing replacement")
        return reply.items[0].identifier if reply.items else ""


def write_private(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(content, encoding="utf-8")
    os.chmod(temporary, 0o600)
    temporary.replace(path)


def load_state(path: Path) -> BootstrapState:
    if not path.exists():
        return BootstrapState()
    payload = json.loads(path.read_text(encoding="utf-8"))
    return BootstrapState(
        **{item.name: text_field(payload, item.name) for item in fields(BootstrapState)}
    )


def save_state(path: Path, state: BootstrapState) -> None:
    write_private(path, json.dumps(asdict(state), indent=2))


def provision_project(api: LocalIdentityApi, state: BootstrapState) -> str:
    project = state.project_id or api.find(
        "/management/v1/projects/_search", "nameQuery", "Briareus Local"
    )
    if not project:
        project = api.request("/management/v1/projects", {"name": "Briareus Local"}).identifier
    api.request(
        "/management/v1/projects/" + project,
        # Authenticate first; Briareus denies missing grants with a localized error after callback.
        {"name": "Briareus Local", "projectRoleAssertion": True, "projectRoleCheck": False},
        method="PUT",
    )
    return project


def provision_subject(api: LocalIdentityApi, state: BootstrapState, directory: Path) -> str:
    if state.subject:
        api.request("/management/v1/users/" + state.subject, None, method="GET")
        return state.subject
    found = api.find("/management/v1/users/_search", "userNameQuery", "briareus-local-admin")
    if found:
        return found
    password_file = directory / "secrets" / "initial-admin-password"
    if not password_file.exists():
        write_private(password_file, "Bri1!" + secrets.token_urlsafe(24))
    reply = api.request(
        "/v2/users/human",
        {
            "username": "briareus-local-admin",
            "profile": {"givenName": "Briareus", "familyName": "Local Admin"},
            "email": {"email": "admin@briareus.localhost", "isVerified": True},
            "password": {
                "password": password_file.read_text(encoding="utf-8"),
                "changeRequired": False,
            },
        },
    )
    if not reply.identifier:
        raise RuntimeError("ZITADEL did not return a subject for the new local human")
    return reply.identifier


def provision_client(
    api: LocalIdentityApi, state: BootstrapState, public_url: str
) -> BootstrapState:
    path = f"/management/v1/projects/{state.project_id}/apps"
    saved = (state.web_app_id, state.web_client_id, state.web_client_secret)
    if any(saved):
        if not all(saved):
            raise RuntimeError("Incomplete saved Web identity; refusing credential rotation")
        existing = api.request(f"{path}/{state.web_app_id}", None, method="GET")
        if not existing.confidential_client:
            raise RuntimeError(
                "Saved Web identity no longer has the expected authentication method"
            )
        return state
    if api.find(path + "/_search", "nameQuery", "Briareus Local Gateway"):
        raise RuntimeError(
            "Local Web identity exists without saved credentials; refusing replacement"
        )
    reply = api.request(
        path + "/oidc",
        {
            "name": "Briareus Local Gateway",
            "redirectUris": [public_url + "/api/identity/callback"],
            "responseTypes": ["OIDC_RESPONSE_TYPE_CODE"],
            "grantTypes": ["OIDC_GRANT_TYPE_AUTHORIZATION_CODE", "OIDC_GRANT_TYPE_REFRESH_TOKEN"],
            "appType": "OIDC_APP_TYPE_WEB",
            "authMethodType": "OIDC_AUTH_METHOD_TYPE_BASIC",
            "version": "OIDC_VERSION_1_0",
            "devMode": True,
            "accessTokenType": "OIDC_TOKEN_TYPE_JWT",
            "accessTokenRoleAssertion": True,
        },
    )
    if not reply.identifier or not reply.client_id or not reply.client_secret:
        raise RuntimeError("ZITADEL did not return a complete local Web identity")
    return replace(
        state,
        web_app_id=reply.identifier,
        web_client_id=reply.client_id,
        web_client_secret=reply.client_secret,
    )


def provision_machine(api: LocalIdentityApi, state: BootstrapState) -> BootstrapState:
    saved = (state.machine_user_id, state.machine_client_id, state.machine_client_secret)
    if any(saved):
        if not all(saved):
            raise RuntimeError("Incomplete saved machine identity; refusing credential rotation")
        api.request(f"/management/v1/users/{state.machine_user_id}", None, method="GET")
        return state
    name = "briareus-local-gateway"
    if api.find("/management/v1/users/_search", "userNameQuery", name):
        raise RuntimeError(
            "Local machine identity exists without saved credentials; refusing replacement"
        )
    user = api.request(
        "/management/v1/users/machine",
        {
            "userName": name,
            "name": "Briareus Local Gateway",
            "accessTokenType": "ACCESS_TOKEN_TYPE_JWT",
        },
    )
    if not user.identifier:
        raise RuntimeError("ZITADEL did not return the local machine user")
    secret = api.request(f"/management/v1/users/{user.identifier}/secret", {}, method="PUT")
    if not secret.client_id or not secret.client_secret:
        raise RuntimeError("ZITADEL did not return a complete local machine credential")
    return replace(
        state,
        machine_user_id=user.identifier,
        machine_client_id=secret.client_id,
        machine_client_secret=secret.client_secret,
    )


def provision_machine_membership(api: LocalIdentityApi, state: BootstrapState) -> None:
    path = f"/management/v1/projects/{state.project_id}/members"
    members = api.request(
        path + "/_search",
        {
            "queries": [{"userIdQuery": {"userId": state.machine_user_id}}],
        },
    )
    matching = [member for member in members.items if member.identifier == state.machine_user_id]
    if matching:
        if len(matching) != 1 or matching[0].role_keys != ("PROJECT_OWNER",):
            raise RuntimeError("Unexpected local machine project membership; refusing change")
        return
    api.request(path, {"userId": state.machine_user_id, "roles": ["PROJECT_OWNER"]})


def provision_roles(api: LocalIdentityApi, state: BootstrapState) -> None:
    """Create provider-owned roles and grant them only to the isolated fixture human."""
    roles = ("localhost",)
    prefix = f"/management/v1/projects/{state.project_id}/roles"
    existing = {item.name for item in api.request(prefix + "/_search", {}).items}
    for role in roles:
        if role not in existing:
            api.request(prefix, {"roleKey": role, "displayName": role})
    grants = f"/management/v1/users/{state.subject}/grants"
    reply = api.request(
        "/management/v1/users/grants/_search",
        {
            "queries": [
                {"projectIdQuery": {"projectId": state.project_id}},
                {"userIdQuery": {"userId": state.subject}},
            ]
        },
    )
    if reply.items:
        if set(reply.items[0].role_keys) != set(roles):
            api.request(
                grants + "/" + reply.items[0].identifier, {"roleKeys": list(roles)}, method="PUT"
            )
    else:
        api.request(grants, {"projectId": state.project_id, "roleKeys": list(roles)})


def bootstrap(directory: Path, issuer: str, public_url: str) -> None:
    state_path = directory / "identity-state.json"
    token_path = directory / "zitadel-bootstrap" / "admin.pat"
    if not token_path.exists():
        raise RuntimeError("start isolated local ZITADEL first; bootstrap PAT is not available")
    api = LocalIdentityApi(issuer, token_path.read_text(encoding="utf-8").strip())
    state = load_state(state_path)
    state = replace(state, project_id=provision_project(api, state))
    save_state(state_path, state)
    state = replace(state, subject=provision_subject(api, state, directory))
    save_state(state_path, state)
    state = provision_client(api, state, public_url)
    save_state(state_path, state)
    state = provision_machine(api, state)
    save_state(state_path, state)
    provision_machine_membership(api, state)
    organization_id = api.request("/management/v1/orgs/me", None, method="GET").organization_id
    if not organization_id:
        raise RuntimeError("ZITADEL did not identify the local organization")
    provision_roles(api, state)
    write_private(
        directory / "identity.env",
        "\n".join(
            (
                "OIDC_ISSUER_URL=" + issuer,
                "OIDC_CLIENT_ID=" + state.web_client_id,
                "OIDC_CLIENT_SECRET=" + state.web_client_secret,
                "MACHINE_OAUTH_CLIENT_ID=" + state.machine_client_id,
                "MACHINE_OAUTH_CLIENT_SECRET=" + state.machine_client_secret,
                "OIDC_AUDIENCE=" + state.project_id,
                "BRIAREUS_NODE_ID=localhost",
                "OIDC_ROLES_ORGANIZATION_ID=" + organization_id,
                "MCP_PUBLIC_BASE_URL=" + public_url,
                "",
            )
        ),
    )
    print("Local ZITADEL project, roles, Web and machine identities are provisioned.")
    print("Credentials remain in the ignored local state directory; no secret values were printed.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--issuer", default="http://auth.briareus.localhost:18081")
    parser.add_argument("--state-dir", type=Path, default=Path(".local/briareus-v1"))
    parser.add_argument("--public-url", default="http://localhost:18080")
    args = parser.parse_args()
    if args.public_url != "http://localhost:18080":
        raise SystemExit("bootstrap supports only the isolated local Briareus origin")
    try:
        bootstrap(args.state_dir.resolve(), args.issuer, args.public_url)
    except (OSError, ValueError, RuntimeError) as error:
        raise SystemExit(str(error)) from None


if __name__ == "__main__":
    main()
