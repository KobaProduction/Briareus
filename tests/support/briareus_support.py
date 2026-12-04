"""Test double for the Gateway-owned identity port; no external token verification."""

from __future__ import annotations

import time
from types import SimpleNamespace
from unittest.mock import patch
from uuid import uuid4

from briareus_identity_contracts import TokenAccessDenied, TokenVerificationError, VerifiedPrincipal
from control_panel_api.application.identity import PanelTokenIdentity

ORIGIN = "https://briareus.example.test"
SUBJECT = "verified-user-123"


class TokenAuthorityHarness:
    def __init__(self) -> None:
        self.required_role = "access"
        self.origin = ORIGIN
        self.identity = PanelTokenIdentity(self, "access")
        self.tokens: dict[str, VerifiedPrincipal] = {}
        self.now = time.time()
        self.principal_clock = patch(
            "briareus_identity_contracts.principal.time",
            SimpleNamespace(time=lambda: self.now),
        )
        self.principal_clock.start()

    def authenticate(self, *, role: str = "access", lifetime: int = 300) -> str:
        token = uuid4().hex
        self.tokens[token] = VerifiedPrincipal(
            subject=SUBJECT,
            username="operator",
            display_name="Briareus operator",
            roles=(role,),
            expires_at=int(self.now) + lifetime,
            client_id="fixture-client",
            scopes=("openid",),
            claims={},
        )
        return token

    def verify(self, token: str) -> VerifiedPrincipal:
        principal = self.tokens.get(token)
        if principal is None or not principal.is_active():
            raise TokenVerificationError
        if self.required_role not in principal.roles:
            raise TokenAccessDenied
        return principal

    async def verify_async(self, token: str) -> VerifiedPrincipal:
        return self.verify(token)

    async def public_origin_async(self) -> str:
        return self.origin

    def expire(self) -> None:
        self.now += 600

    def close(self) -> None:
        self.principal_clock.stop()
