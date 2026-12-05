"""API authorization consumes Gateway-verified identity, not OIDC configuration."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from briareus_identity_contracts import VerifiedPrincipal


class IdentityAuthority(Protocol):
    def verify(self, token: str) -> VerifiedPrincipal: ...
    async def verify_async(self, token: str) -> VerifiedPrincipal: ...
    async def public_origin_async(self) -> str: ...


@dataclass(frozen=True)
class PanelTokenIdentity:
    verifier: IdentityAuthority
    node_id: str

    def verify(self, token: str) -> VerifiedPrincipal:
        return self.verifier.verify(token)

    async def verify_async(self, token: str) -> VerifiedPrincipal:
        return await self.verifier.verify_async(token)

    async def public_origin_async(self) -> str:
        return await self.verifier.public_origin_async()
