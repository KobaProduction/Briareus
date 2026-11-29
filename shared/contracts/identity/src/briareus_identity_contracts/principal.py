"""Provider-neutral verified identity and bounded authorization errors."""

from __future__ import annotations

import time
from dataclasses import dataclass, field
from typing import Literal

from briareus_json_values import JsonObject

type TokenRejectionReason = Literal[
    "invalid_token",
    "expired",
    "not_yet_valid",
    "invalid_audience",
    "invalid_issuer",
    "invalid_signature",
    "invalid_algorithm",
    "invalid_claims",
    "missing_grant",
    "provider_unavailable",
    "introspection_failed",
    "inactive",
]


class TokenVerificationError(ValueError):
    """Safe diagnostic category; never expose the bearer or provider error text."""

    def __init__(
        self,
        message: str = "Invalid or unauthorized OIDC access token",
        *,
        reason: TokenRejectionReason = "invalid_token",
    ) -> None:
        super().__init__(message)
        self.reason = reason


class TokenAccessDenied(TokenVerificationError):
    """A verified access token lacks the application grant."""

    def __init__(self, message: str = "OIDC application access denied") -> None:
        super().__init__(message, reason="missing_grant")


@dataclass(frozen=True, slots=True)
class VerifiedPrincipal:
    subject: str
    username: str
    display_name: str
    roles: tuple[str, ...]
    expires_at: int
    client_id: str
    scopes: tuple[str, ...]
    claims: JsonObject = field(repr=False)

    def is_active(self) -> bool:
        return time.time() < self.expires_at
