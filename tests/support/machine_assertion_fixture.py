"""Independent RSA verifier for synthetic ZITADEL application-key assertions."""

from __future__ import annotations

import json
from collections.abc import Mapping

import jwt
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa


class MachineAssertionFixture:
    def __init__(self, client_id: str = "fixture-machine") -> None:
        self.client_id = client_id
        self.key_id = "fixture-machine-key"
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        self.credential = json.dumps(
            {
                "type": "application",
                "clientId": client_id,
                "keyId": self.key_id,
                "appId": "fixture-machine-app",
                "key": self.key.private_bytes(
                    serialization.Encoding.PEM,
                    serialization.PrivateFormat.TraditionalOpenSSL,
                    serialization.NoEncryption(),
                ).decode(),
            }
        )
        self.assertions: set[str] = set()

    def accept(self, form: Mapping[str, object], issuer: str, authorization: str | None) -> bool:
        assertion = form.get("client_assertion")
        if (
            authorization is not None
            or not isinstance(assertion, str)
            or form.get("client_assertion_type")
            != "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
            or form.get("token_type_hint") != "access_token"
        ):
            return False
        try:
            header = jwt.get_unverified_header(assertion)
            claims = jwt.decode(
                assertion,
                self.key.public_key(),
                algorithms=["RS256"],
                issuer=self.client_id,
                audience=issuer,
                options={"require": ["iss", "sub", "aud", "iat", "exp", "jti"]},
            )
        except jwt.PyJWTError:
            return False
        jti = claims.get("jti")
        if (
            header.get("kid") != self.key_id
            or claims.get("sub") != self.client_id
            or claims.get("aud") != issuer
            or claims["exp"] - claims["iat"] != 60
            or not isinstance(jti, str)
            or not jti
            or jti in self.assertions
        ):
            return False
        self.assertions.add(jti)
        return True
