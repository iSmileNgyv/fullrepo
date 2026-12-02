#!/usr/bin/env python3
"""Fake Keycloak for the end-to-end run: JWKS, device authorization and token endpoints.

usage: fake_idp.py PORT EMAIL

Signs RS256 access tokens with contract-tests/fixtures/test-rsa.pem (via the openssl binary, no
Python crypto packages needed). The device grant is approved immediately (the first token poll
answers `authorization_pending`, the second succeeds).
"""
import base64
import json
import pathlib
import subprocess
import sys
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs

FIXTURES = pathlib.Path(__file__).resolve().parents[2] / "contract-tests" / "fixtures"
PORT, EMAIL = int(sys.argv[1]), sys.argv[2]
ISSUER = f"http://127.0.0.1:{PORT}/realms/iso"
polls = {"n": 0}


def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def access_token():
    header = b64(json.dumps({"alg": "RS256", "kid": "test-key-1", "typ": "JWT"}).encode())
    now = int(time.time())
    claims = {"iss": ISSUER, "sub": "sub-e2e", "aud": ["fullrepo-api"], "typ": "Bearer", "iat": now,
              "exp": now + 300, "email": EMAIL, "email_verified": True, "name": "E2E"}
    signing_input = f"{header}.{b64(json.dumps(claims).encode())}"
    signature = subprocess.check_output(
        ["openssl", "dgst", "-sha256", "-sign", str(FIXTURES / "test-rsa.pem")],
        input=signing_input.encode())
    return f"{signing_input}.{b64(signature)}"


class Handler(BaseHTTPRequestHandler):
    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/realms/iso/protocol/openid-connect/certs":
            self.reply(200, json.loads((FIXTURES / "idp/realms/iso/protocol/openid-connect/certs").read_text()))
        elif self.path == "/mint":
            self.reply(200, {"access_token": access_token()})
        else:
            self.reply(404, {})

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        form = parse_qs(self.rfile.read(length).decode())
        if self.path == "/realms/iso/protocol/openid-connect/auth/device":
            assert form["client_id"] == ["fullrepo-cli"]
            base = f"http://127.0.0.1:{PORT}/activate"
            self.reply(200, {"device_code": "dc-e2e", "user_code": "E2E-CODE", "verification_uri": base,
                             "verification_uri_complete": f"{base}?user_code=E2E-CODE",
                             "expires_in": 600, "interval": 1})
        elif self.path == "/realms/iso/protocol/openid-connect/token":
            polls["n"] += 1
            if form.get("device_code") != ["dc-e2e"]:
                self.reply(400, {"error": "invalid_grant"})
            elif polls["n"] < 2:
                self.reply(400, {"error": "authorization_pending"})
            else:
                self.reply(200, {"access_token": access_token(), "expires_in": 300, "token_type": "Bearer"})
        else:
            self.reply(404, {})

    def log_message(self, *args):
        pass


HTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
