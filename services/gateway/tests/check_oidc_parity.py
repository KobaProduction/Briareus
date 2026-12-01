"""Cryptographic OIDC JWT and role-contract comparison: isolated issuer, no live credentials."""

from __future__ import annotations

import asyncio
import base64
import json
import os
import socket
import sys
import time
import unittest
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path

import httpx
import jwt
import uvicorn
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec, ed25519, rsa
from fixture_server import FixtureServer
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse
from starlette.routing import Route

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "shared/identity/token-verification/src"))
sys.path.insert(0, str(ROOT / "shared/python/environment-models/src"))
sys.path.insert(0, str(ROOT / "shared/python/environment-parsing/src"))
sys.path.insert(0, str(ROOT / "shared/contracts/json-values/src"))
sys.path.insert(0, str(ROOT / "shared/contracts/identity/src"))
sys.path.insert(0, str(ROOT / "tests/support"))
from briareus_oidc import OidcTokenSettings, OidcTokenVerifier, TokenVerificationError  # noqa: E402
from machine_assertion_fixture import MachineAssertionFixture  # noqa: E402

BINARY = Path(
    os.environ.get(
        "BRIAREUS_TEST_GATEWAY_BINARY", str(ROOT / "services/gateway/target/debug/briareus-gateway")
    )
)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def b64(number: int) -> str:
    value = number.to_bytes((number.bit_length() + 7) // 8, "big")
    return base64.urlsafe_b64encode(value).rstrip(b"=").decode()


def signing_fixture(algorithm: str) -> tuple[bytes, dict[str, object]]:
    if algorithm.startswith("RS"):
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        numbers = key.public_key().public_numbers()
        public = {"kty": "RSA", "n": b64(numbers.n), "e": b64(numbers.e)}
    elif algorithm == "EdDSA":
        key = ed25519.Ed25519PrivateKey.generate()
        point = key.public_key().public_bytes(
            serialization.Encoding.Raw,
            serialization.PublicFormat.Raw,
        )
        public = {
            "kty": "OKP",
            "crv": "Ed25519",
            "x": base64.urlsafe_b64encode(point).rstrip(b"=").decode(),
        }
    else:
        curve = {"ES256": ec.SECP256R1(), "ES384": ec.SECP384R1(), "ES512": ec.SECP521R1()}[
            algorithm
        ]
        key = ec.generate_private_key(curve)
        numbers = key.public_key().public_numbers()
        width = (curve.key_size + 7) // 8
        public = {
            "kty": "EC",
            "crv": {"ES256": "P-256", "ES384": "P-384", "ES512": "P-521"}[algorithm],
            "x": base64.urlsafe_b64encode(numbers.x.to_bytes(width, "big")).rstrip(b"=").decode(),
            "y": base64.urlsafe_b64encode(numbers.y.to_bytes(width, "big")).rstrip(b"=").decode(),
        }
    pem = key.private_bytes(
        encoding=serialization.Encoding.PEM,
        format=serialization.PrivateFormat.PKCS8,
        encryption_algorithm=serialization.NoEncryption(),
    )
    return pem, {**public, "kid": "fixture-key-1", "alg": algorithm, "use": "sig"}


@asynccontextmanager
async def issuer_fixture(
    introspection_replies: dict[str, dict[str, object]] | None = None,
    *,
    algorithm: str = "RS256",
    published_keys: list[dict[str, object]] | None = None,
    machine: MachineAssertionFixture | None = None,
) -> AsyncIterator[tuple[str, bytes]]:
    pem, public = signing_fixture(algorithm)
    port = free_port()
    url = f"http://127.0.0.1:{port}"
    if published_keys is None:
        published_keys = [public]
    else:
        published_keys[:] = [public]

    async def metadata(_: Request) -> JSONResponse:
        return JSONResponse(
            {
                "issuer": url,
                "jwks_uri": url + "/keys",
                "introspection_endpoint": url + "/introspect",
                "authorization_endpoint": url + "/authorize",
                "token_endpoint": url + "/token",
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": [algorithm],
                "token_endpoint_auth_methods_supported": ["none", "client_secret_basic"],
                "code_challenge_methods_supported": ["S256"],
            }
        )

    async def keys(_: Request) -> JSONResponse:
        return JSONResponse({"keys": published_keys})

    async def introspect(request: Request) -> JSONResponse:
        import base64 as _base64

        expected = _base64.b64encode(b"fixture+client:s3cret%2Bwith+space").decode()
        data = await request.form()
        authorization = request.headers.get("authorization")
        if authorization != "Basic " + expected and not (
            machine and machine.accept(data, url, authorization)
        ):
            return JSONResponse({"error": "bad_fixture_credentials"}, status_code=401)
        if data.get("token_type_hint") != "access_token":
            return JSONResponse({"error": "invalid_fixture_hint"}, status_code=400)
        token = data.get("token", "")
        payload = (introspection_replies or {}).get(str(token), {"active": False})
        return JSONResponse(payload)

    app = Starlette(
        routes=[
            Route("/.well-known/openid-configuration", metadata),
            Route("/keys", keys),
            Route("/introspect", introspect, methods=["POST"]),
        ]
    )
    server = FixtureServer(
        uvicorn.Config(
            app,
            host="127.0.0.1",
            port=port,
            log_level="error",
            lifespan="off",
            access_log=False,
        )
    )
    task = asyncio.create_task(server.serve())
    try:
        for _ in range(120):
            if server.started:
                break
            await asyncio.sleep(0.025)
        else:
            raise RuntimeError("OIDC fixture did not start")
        yield url, pem
    finally:
        server.should_exit = True
        await asyncio.wait_for(task, 6)


@asynccontextmanager
async def rust_gateway(
    issuer: str,
    roles_format: str,
    role_path: str,
    organization: str,
    *,
    targets: dict[str, str] | None = None,
    panel_url: str = "http://127.0.0.1:1",
    verification_mode: str = "jwt",
    machine_credential: str | None = None,
    identity_contract: bool = False,
    algorithms: str = "RS256",
) -> AsyncIterator[tuple[httpx.AsyncClient, str]]:
    expected_role_path = (
        '["urn:zitadel:iam:org:project:fixture-project:roles"]' if organization else '["roles"]'
    )
    assert roles_format == ("organization_grants" if organization else "list")
    assert json.loads(role_path) == json.loads(expected_role_path)
    port = free_port()
    env = {
        "GATEWAY_TEST_MODE": "true",
        "BIND_HOST": "127.0.0.1",
        "PORT": str(port),
        "BRIAREUS_NODE_ID": "tambov",
        "CONTROL_PANEL_URL": panel_url,
        "CONTROL_PANEL_UI_URL": "http://127.0.0.1:1",
        "OIDC_ISSUER_URL": issuer,
        "OIDC_AUDIENCE": "fixture-project",
        "MCP_PUBLIC_BASE_URL": "https://briareus.example",
        "OIDC_ROLES_ORGANIZATION_ID": organization,
        "OIDC_JWT_ALGORITHMS": algorithms,
        "OIDC_TOKEN_VERIFICATION": verification_mode,
        "GATEWAY_TEST_TARGETS_JSON": json.dumps(targets or {}),
    }
    if machine_credential is not None:
        env["MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL"] = machine_credential
    if identity_contract:
        env["BRIAREUS_SERVICE_TOKEN"] = "synthetic-private-service"
        env["OIDC_CLIENT_ID"] = "fixture-panel-client"
    else:
        env.pop("BRIAREUS_SERVICE_TOKEN", None)
    proc = await asyncio.create_subprocess_exec(
        str(BINARY),
        env=env,
        stdout=asyncio.subprocess.DEVNULL,
        stderr=asyncio.subprocess.DEVNULL,
    )
    try:
        async with httpx.AsyncClient(
            trust_env=False, timeout=8, headers={"Host": "briareus.example"}
        ) as client:
            for _ in range(150):
                try:
                    r = await client.get(f"http://127.0.0.1:{port}/health")
                    if r.status_code == 200:
                        break
                except httpx.HTTPError:
                    pass
                if proc.returncode is not None:
                    raise RuntimeError("Rust OIDC shadow exited before startup")
                await asyncio.sleep(0.025)
            else:
                raise RuntimeError("Rust OIDC shadow startup timed out")
            yield client, f"http://127.0.0.1:{port}/observability/signoz/mcp"
    finally:
        proc.terminate()
        await asyncio.wait_for(proc.wait(), 6)


class OidcContract(unittest.IsolatedAsyncioTestCase):
    async def test_native_gateway_serves_same_private_identity_contract(self) -> None:
        sys.path.insert(0, str(ROOT / "services/control-panel/api/src"))
        from briareus_identity_contracts.gateway import GatewayIdentityUnavailable
        from control_panel_api.infrastructure.gateway_identity import GatewayIdentityClient

        async with issuer_fixture() as (issuer, pem):
            settings = OidcTokenSettings(
                issuer_url=issuer,
                audience="fixture-project",
                required_role="tambov",
            )
            now = int(time.time())
            claims = {
                "iss": issuer,
                "aud": "fixture-project",
                "sub": "fixture-user",
                "client_id": "external-client",
                "iat": now - 1,
                "exp": now + 120,
                "roles": ["tambov", "viewer"],
                "preferred_username": "operator",
                "name": "Verified operator",
                "scope": "openid profile",
                "private_claim": "must-not-cross-boundary",
            }
            token = jwt.encode(claims, pem, algorithm="RS256", headers={"kid": "fixture-key-1"})
            python = await asyncio.to_thread(OidcTokenVerifier(settings).verify, token)
            async with rust_gateway(issuer, "list", '["roles"]', "", identity_contract=True) as (
                client,
                endpoint,
            ):
                base = endpoint.removesuffix("/observability/signoz/mcp")
                remote = GatewayIdentityClient("synthetic-private-service", origin=base)
                try:
                    metadata = await asyncio.to_thread(remote.bootstrap)
                    self.assertEqual(metadata.node_id, "tambov")
                    self.assertEqual(metadata.public_origin, "https://briareus.example")
                    native = await remote.verify_async(token)
                    for field in (
                        "subject",
                        "username",
                        "display_name",
                        "roles",
                        "scopes",
                        "client_id",
                        "expires_at",
                    ):
                        self.assertEqual(getattr(native, field), getattr(python, field), field)
                    self.assertEqual(native.claims, {})
                    self.assertEqual(
                        (await client.get(base + "/api/identity/config")).status_code, 404
                    )
                    self.assertEqual(
                        (await client.get(base + "/api/identity/session")).status_code, 401
                    )
                    login = await client.get(base + "/api/identity/login", follow_redirects=False)
                    self.assertEqual(login.status_code, 303)
                    from urllib.parse import parse_qs, urlsplit

                    query = parse_qs(urlsplit(login.headers["location"]).query)
                    self.assertEqual(query["client_id"], ["fixture-panel-client"])
                    self.assertEqual(
                        query["redirect_uri"],
                        ["https://briareus.example/admin/"],
                    )
                    self.assertEqual(query["code_challenge_method"], ["S256"])
                    self.assertNotIn("s3cret", login.headers["location"])
                    self.assertIn("HttpOnly", login.headers["set-cookie"])
                    self.assertIn("Secure", login.headers["set-cookie"])
                    route = base + "/internal/identity/v1/verify"
                    self.assertEqual(
                        (await client.post(route, json={"token": token})).status_code, 404
                    )
                    self.assertEqual(
                        (
                            await client.post(
                                route, headers={"Host": "gateway:8000"}, json={"token": token}
                            )
                        ).status_code,
                        401,
                    )
                    private = {
                        "Host": "gateway:8000",
                        "Authorization": "Bearer synthetic-private-service",
                    }
                    self.assertEqual(
                        (
                            await client.post(
                                route, headers=private, json={"token": token, "forged": True}
                            )
                        ).status_code,
                        400,
                    )
                    for changes, expected in (
                        ({"aud": "other"}, 401),
                        ({"roles": ["other"]}, 403),
                        ({"exp": 1}, 401),
                    ):
                        invalid = jwt.encode(
                            {**claims, **changes},
                            pem,
                            algorithm="RS256",
                            headers={"kid": "fixture-key-1"},
                        )
                        self.assertEqual(
                            (
                                await client.post(route, headers=private, json={"token": invalid})
                            ).status_code,
                            expected,
                        )
                    wrong = GatewayIdentityClient("wrong-service", origin=base)
                    try:
                        with self.assertRaises(GatewayIdentityUnavailable):
                            await asyncio.to_thread(wrong.bootstrap)
                    finally:
                        await wrong.close()
                finally:
                    await remote.close()

    async def test_signed_jwt_matches_python_authority_and_rejects_bad_claims(self) -> None:
        async with issuer_fixture() as (issuer, pem):
            now = int(time.time())
            roles_key = "urn:zitadel:iam:org:project:fixture-project:roles"
            for mode, path, organization in [
                ("list", '["roles"]', ""),
                ("organization_grants", f'["{roles_key}"]', "fixture-org"),
            ]:
                role_claims = (
                    {"roles": ["tambov"]}
                    if mode == "list"
                    else {roles_key: {"tambov": {"fixture-org": "fixture-project"}}}
                )
                settings = OidcTokenSettings(
                    issuer_url=issuer,
                    audience="fixture-project",
                    required_role="tambov",
                    roles_claim_path=("roles",) if mode == "list" else (roles_key,),
                    roles_format=mode,
                    roles_organization_id=organization,
                    authorization_scopes=(
                        "openid",
                        "profile",
                        "email",
                        "offline_access",
                        *(
                            (
                                "urn:zitadel:iam:org:projects:roles",
                                "urn:zitadel:iam:org:project:id:fixture-project:aud",
                            )
                            if mode == "organization_grants"
                            else ()
                        ),
                    ),
                )
                python = OidcTokenVerifier(settings)
                async with rust_gateway(issuer, mode, path, organization) as (client, endpoint):
                    metadata = await client.get(
                        endpoint.replace(
                            "/observability/signoz/mcp",
                            "/.well-known/oauth-protected-resource/observability/signoz/mcp",
                        )
                    )
                    self.assertEqual(metadata.status_code, 200)
                    self.assertEqual(
                        metadata.json(),
                        {
                            "resource": "https://briareus.example/observability/signoz/mcp",
                            "authorization_servers": [issuer],
                            "scopes_supported": list(settings.authorization_scopes),
                            "bearer_methods_supported": ["header"],
                            "resource_name": "Briareus SigNoz",
                        },
                    )
                    challenge = await client.get(endpoint)
                    self.assertEqual(challenge.status_code, 401)
                    self.assertEqual(
                        challenge.headers.get("www-authenticate"),
                        f'Bearer scope="{" ".join(settings.authorization_scopes)}", '
                        'resource_metadata="https://briareus.example/.well-known/'
                        'oauth-protected-resource/observability/signoz/mcp"',
                    )
                    base = {
                        "iss": issuer,
                        "aud": "fixture-project",
                        "sub": "fixture-user",
                        "client_id": "fixture-client",
                        "exp": now + 240,
                        "iat": now - 10,
                        "scope": "openid offline_access",
                        **role_claims,
                    }
                    variants = [
                        ("valid", {}, True),
                        ("expired", {"exp": now - 10}, False),
                        ("future_nbf", {"nbf": now + 300}, False),
                        ("future_iat", {"iat": now + 300}, False),
                        ("wrong_issuer", {"iss": "https://untrusted.invalid"}, False),
                        ("wrong_audience", {"aud": "different-project"}, False),
                        (
                            "wrong_role",
                            {"roles": ["access"]}
                            if mode == "list"
                            else {roles_key: {"tambov": {"other-org": "fixture-project"}}},
                            False,
                        ),
                        ("wrong_azp", {"azp": "different-client"}, False),
                        ("no_client", {"client_id": None}, False),
                    ]
                    for label, updates, should_pass in variants:
                        claims = {**base, **updates}
                        if claims.get("client_id") is None:
                            claims.pop("client_id", None)
                        token = jwt.encode(
                            claims, pem, algorithm="RS256", headers={"kid": "fixture-key-1"}
                        )
                        try:
                            await asyncio.to_thread(python.verify, token)
                            python_pass = True
                        except TokenVerificationError:
                            python_pass = False
                        response = await client.post(
                            endpoint, headers={"Authorization": "Bearer " + token}
                        )
                        rust_pass = response.status_code not in (401, 403)
                        with self.subTest(mode=mode, token=label):
                            self.assertEqual(python_pass, should_pass)
                            self.assertEqual(
                                rust_pass, python_pass, f"Rust status={response.status_code}"
                            )
                            if not should_pass:
                                self.assertEqual(response.status_code, 401)

    async def test_all_python_algorithms_with_independent_signatures(self) -> None:
        algorithms = ("RS256", "RS384", "RS512", "ES256", "ES384", "ES512", "EdDSA")
        # Each issuer has one independently generated asymmetric signing key.
        for algorithm in algorithms:
            with self.subTest(algorithm=algorithm):
                await self._assert_algorithm(algorithm)

    async def _assert_algorithm(self, algorithm: str) -> None:
        async with issuer_fixture(algorithm=algorithm) as (issuer, pem):
            settings = OidcTokenSettings(
                issuer_url=issuer,
                audience="fixture-project",
                required_role="tambov",
                algorithms=(algorithm,),
            )
            verifier = OidcTokenVerifier(settings)
            now = int(time.time())
            claims = {
                "iss": issuer,
                "aud": ["fixture-project", "another-resource"],
                "sub": "fixture-user",
                "client_id": "fixture-client",
                "iat": now - 1,
                "exp": now + 240,
                "roles": ["tambov"],
            }
            async with rust_gateway(
                issuer,
                "list",
                '["roles"]',
                "",
                identity_contract=True,
                algorithms=algorithm,
            ) as (client, endpoint):
                route = endpoint.replace(
                    "/observability/signoz/mcp", "/internal/identity/v1/verify"
                )
                headers = {
                    "Host": "gateway:8000",
                    "Authorization": "Bearer synthetic-private-service",
                }
                for overrides, expected in (
                    ({}, 200),
                    ({"iss": "https://other.invalid"}, 401),
                    ({"aud": "other-project"}, 401),
                    ({"exp": now - 1}, 401),
                    ({"nbf": now + 300}, 401),
                    ({"iat": now + 300}, 401),
                    ({"roles": ["other"]}, 403),
                    ({"azp": "other-client"}, 401),
                ):
                    token = jwt.encode(
                        {**claims, **overrides},
                        pem,
                        algorithm=algorithm,
                        headers={"kid": "fixture-key-1"},
                    )
                    if expected == 200:
                        await asyncio.to_thread(verifier.verify, token)
                    else:
                        with self.assertRaises(TokenVerificationError):
                            await asyncio.to_thread(verifier.verify, token)
                    response = await client.post(route, headers=headers, json={"token": token})
                    self.assertEqual(response.status_code, expected, (algorithm, overrides))
                valid = jwt.encode(
                    claims, pem, algorithm=algorithm, headers={"kid": "fixture-key-1"}
                )
                content, sig = valid.rsplit(".", 1)
                raw = bytearray(base64.urlsafe_b64decode(sig + "=" * (-len(sig) % 4)))
                raw[-1] ^= 1
                corrupted = content + "." + base64.urlsafe_b64encode(raw).rstrip(b"=").decode()
                response = await client.post(route, headers=headers, json={"token": corrupted})
                self.assertEqual(response.status_code, 401)

    async def test_es512_key_policy_and_rotation(self) -> None:
        published: list[dict[str, object]] = []
        async with issuer_fixture(algorithm="ES512", published_keys=published) as (issuer, pem):
            now = int(time.time())
            claims = {
                "iss": issuer,
                "aud": "fixture-project",
                "sub": "fixture-user",
                "client_id": "fixture-client",
                "iat": now - 1,
                "exp": now + 240,
                "roles": ["tambov"],
            }
            original = published[0].copy()
            # Each malformed policy gets a fresh verifier, not stale cached keys.
            for patch in (
                {"alg": "ES256"},
                {"crv": "P-256"},
                {"use": "enc"},
                {"key_ops": ["sign"]},
                {"x": "AA"},
                {"y": "AA"},
            ):
                published[:] = [{**original, **patch}]
                async with rust_gateway(
                    issuer,
                    "list",
                    '["roles"]',
                    "",
                    algorithms="ES512",
                ) as (client, endpoint):
                    token = jwt.encode(
                        claims, pem, algorithm="ES512", headers={"kid": "fixture-key-1"}
                    )
                    response = await client.post(
                        endpoint, headers={"Authorization": "Bearer " + token}
                    )
                    self.assertEqual(response.status_code, 401, patch)
            published[:] = [original, original.copy()]
            async with rust_gateway(
                issuer,
                "list",
                '["roles"]',
                "",
                algorithms="ES512",
            ) as (client, endpoint):
                token = jwt.encode(claims, pem, algorithm="ES512", headers={"kid": "fixture-key-1"})
                self.assertEqual(
                    (
                        await client.post(endpoint, headers={"Authorization": "Bearer " + token})
                    ).status_code,
                    401,
                )
            published[:] = [original]
            async with rust_gateway(
                issuer,
                "list",
                '["roles"]',
                "",
                algorithms="ES512",
                identity_contract=True,
            ) as (client, endpoint):
                route = endpoint.replace(
                    "/observability/signoz/mcp", "/internal/identity/v1/verify"
                )
                headers = {
                    "Host": "gateway:8000",
                    "Authorization": "Bearer synthetic-private-service",
                }
                valid = jwt.encode(claims, pem, algorithm="ES512", headers={"kid": "fixture-key-1"})
                self.assertEqual(
                    (await client.post(route, headers=headers, json={"token": valid})).status_code,
                    200,
                )
                new_pem, new_public = signing_fixture("ES512")
                published[:] = [{**new_public, "kid": "fixture-key-2"}]
                rotated = jwt.encode(
                    claims, new_pem, algorithm="ES512", headers={"kid": "fixture-key-2"}
                )
                self.assertEqual(
                    (
                        await client.post(route, headers=headers, json={"token": rotated})
                    ).status_code,
                    200,
                )
                self.assertEqual(
                    (await client.post(route, headers=headers, json={"token": valid})).status_code,
                    401,
                )


if __name__ == "__main__":
    unittest.main()
