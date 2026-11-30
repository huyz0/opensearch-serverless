#!/usr/bin/env python3
"""Mints `oidc.json`: key sets (JWKS) and the tokens an identity provider
would sign with them, with PyJWT and `cryptography`, tools that share no code
with the verifier under test (ADR 0093). Keys are made fresh each run; every
valid token expires in 2100.

    python3 fixtures/security-oidc/mint.py > fixtures/security-oidc/oidc.json
"""
import base64
import json

import jwt
from cryptography.hazmat.primitives.asymmetric import ec, rsa
from jwt.algorithms import ECAlgorithm, RSAAlgorithm

FUTURE = 4102444800
ISSUER = "https://idp.example"
CLAIMS = {"sub": "oidc-user", "exp": FUTURE, "roles": ["analyst"], "iss": ISSUER, "aud": "client-a"}


def b64u(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


rsa1 = rsa.generate_private_key(public_exponent=65537, key_size=2048)
rsa2 = rsa.generate_private_key(public_exponent=65537, key_size=2048)
rsa_small = rsa.generate_private_key(public_exponent=65537, key_size=1024)
p256 = ec.generate_private_key(ec.SECP256R1())
oct_secret = b"0123456789abcdef0123456789abcdef"


def jwk(key, kid, alg, algo):
    d = json.loads(algo.to_jwk(key.public_key()))
    return {**d, "kid": kid, "use": "sig", "alg": alg}


JWK_RSA1 = jwk(rsa1, "rsa-1", "RS256", RSAAlgorithm)
JWK_RSA2 = jwk(rsa2, "rsa-2", "RS256", RSAAlgorithm)
JWK_EC = jwk(p256, "ec-1", "ES256", ECAlgorithm)
JWK_OCT = {"kty": "oct", "kid": "oct-1", "use": "sig", "alg": "HS256", "k": b64u(oct_secret)}
JWK_SMALL = jwk(rsa_small, "rsa-small", "RS256", RSAAlgorithm)
JWK_ENC = {**jwk(rsa2, "rsa-enc", "RSA-OAEP", RSAAlgorithm), "use": "enc"}


def by_hand(header, payload):
    # A header that names an algorithm the key does not do; the signature is junk.
    return b64u(json.dumps(header).encode()) + "." + b64u(json.dumps(payload).encode()) + "." + b64u(b"x" * 64)


def mint(payload, key, alg, kid=None):
    headers = {"kid": kid} if kid else None
    return jwt.encode(payload, key, algorithm=alg, headers=headers)


out = {
    "issuer": ISSUER,
    "audience": "client-a",
    "jwks_initial": {"keys": [JWK_RSA1, JWK_EC, JWK_OCT, JWK_SMALL, JWK_ENC]},
    "jwks_rotated": {"keys": [JWK_RSA1, JWK_RSA2, JWK_EC]},
    "valid": {
        "rsa_1": mint(CLAIMS, rsa1, "RS256", "rsa-1"),
        "ec_1": mint(CLAIMS, p256, "ES256", "ec-1"),
        "rsa_2": mint(CLAIMS, rsa2, "RS256", "rsa-2"),
        "no_kid": mint(CLAIMS, rsa1, "RS256"),
    },
    "invalid": {
        "unknown_kid": mint(CLAIMS, rsa1, "RS256", "nope"),
        "kid_of_another_key": mint(CLAIMS, rsa2, "RS256", "rsa-1"),
        "hs256_with_the_oct_key": mint(CLAIMS, oct_secret, "HS256", "oct-1"),
        "small_rsa_key": mint(CLAIMS, rsa_small, "RS256", "rsa-small"),
        "enc_key": mint(CLAIMS, rsa2, "RS256", "rsa-enc"),
        "rs256_header_on_the_ec_key": by_hand({"alg": "RS256", "kid": "ec-1"}, CLAIMS),
        "es256_header_on_the_rsa_key": by_hand({"alg": "ES256", "kid": "rsa-1"}, CLAIMS),
        "alg_none": by_hand({"alg": "none", "kid": "rsa-1"}, CLAIMS).rsplit(".", 1)[0] + ".",
        "wrong_issuer": mint({**CLAIMS, "iss": "https://other.example"}, rsa1, "RS256", "rsa-1"),
        "wrong_audience": mint({**CLAIMS, "aud": "client-b"}, rsa1, "RS256", "rsa-1"),
        "no_issuer": mint({k: v for k, v in CLAIMS.items() if k != "iss"}, rsa1, "RS256", "rsa-1"),
    },
}
print(json.dumps(out, indent=1))
