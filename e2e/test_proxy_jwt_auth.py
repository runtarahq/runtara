#!/usr/bin/env python3
"""E2E test: Mode 1 — proxy-signed ES256 JWT in custom header (GCP IAP posture).

Runs a real `runtara-server` binary (against non-superuser NOBYPASSRLS Postgres
and isolated Valkey) behind a local mock IAP/OAuth reverse proxy + ES256 JWKS
server (with NO OIDC discovery or userinfo endpoint):

  Suite A — Single-process (`OAUTH2_TOKEN_HEADER` + `OAUTH2_TRUST_JWT_EMAIL=true`):
    1. READINESS       `/ready` reports 200 once the EC P-256 JWKS is loaded.
    2. DIRECT ATTACKS  Unauthenticated, rogue-signed, wrong-aud, missing-aud,
                       JWT-in-Authorization, duplicate header, and expired JWT
                       are all rejected with 401.
    3. PROXY + INVITE  Browser sends only a session cookie to the mock proxy
                       (which strips spoofed headers and injects an ES256 JWT in
                       `X-Goog-IAP-JWT-Assertion`); `runtara-server invite` seats
                       the first owner with no `userinfo` endpoint.
    4. RBAC + VERIFY   Invitations refuse wrong email and explicit
                       `email_verified: false`; roles (member -> viewer -> member)
                       are enforced on the next request.
    5. API KEYS        `Authorization: Bearer rt_*` works without the custom
                       proxy header, and revokes when the member is removed.
    6. KEY ROTATION    Rotating the EC P-256 JWKS to a new `kid` heals via
                       cache-miss refresh without restart.
    7. LOG REDACTION   No raw ES256 JWT ever appears in `server.log` even under
                       `tower_http=trace,runtara_server=debug`.

  Suite B — Invitations disabled (`OAUTH2_TOKEN_HEADER` without `OAUTH2_TRUST_JWT_EMAIL`):
    8. DISABLED MODE   `/me` and `/people` report `invitations_supported: false`,
                       `POST /people/invitations` returns 409 `invitations_unavailable`,
                       `POST /invitations/accept` returns 403 `email_not_verified`,
                       and `runtara-server members add` seats members directly.

  Suite C — Split roles (`RUNTARA_ROLE=api` + `RUNTARA_ROLE=engine` over mTLS):
    9. SPLIT ROLES     `api` captures `X-Goog-IAP-JWT-Assertion` via `also_reads()`
                       into `Presented`, forwards it over mTLS to `engine`, and
                       `engine` independently verifies ES256 + `iss` + `aud` +
                       membership for engine-backed calls (`invite`, `accept`,
                       `/me/tenants`, `/connections`). Neither process logs JWTs.

Requires Docker (`pgvector/pgvector:pg16`, `valkey/valkey:8-alpine`), Python
`cryptography`, built `runtara-server` (and `runtara-executor` for Suite C),
and built agent components (`target/wasm32-wasip2/release`).
"""

import argparse
import base64
import http.client
import http.server
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, utils

TENANT = "acme"
IAP_HEADER = "X-Goog-IAP-JWT-Assertion"
IAP_ISSUER = "https://cloud.google.com/iap"
IAP_AUDIENCE = "/projects/123456789/global/backendServices/987654321"


def b64(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class FatalError(RuntimeError):
    """Non-retryable failure (e.g. server exited during startup)."""


def eventually(check, seconds=90):
    deadline = time.time() + seconds
    last_err = None
    while True:
        try:
            if check():
                return
        except FatalError:
            raise
        except Exception as exc:
            last_err = exc
        if time.time() > deadline:
            raise AssertionError(f"timed out waiting (last error: {last_err})")
        time.sleep(0.4)


def ec_jwk(key: ec.EllipticCurvePrivateKey, kid: str) -> dict:
    pub = key.public_key().public_numbers()
    return {
        "kty": "EC",
        "crv": "P-256",
        "alg": "ES256",
        "use": "sig",
        "kid": kid,
        "x": b64(pub.x.to_bytes(32, "big")),
        "y": b64(pub.y.to_bytes(32, "big")),
    }


def sign_es256(key: ec.EllipticCurvePrivateKey, kid: str, claims: dict) -> str:
    header = b64(json.dumps({"alg": "ES256", "kid": kid, "typ": "JWT"}).encode())
    payload = b64(json.dumps(claims).encode())
    signing_input = f"{header}.{payload}".encode()
    der_sig = key.sign(signing_input, ec.ECDSA(hashes.SHA256()))
    r, s = utils.decode_dss_signature(der_sig)
    raw_sig = r.to_bytes(32, "big") + s.to_bytes(32, "big")
    return f"{header}.{payload}.{b64(raw_sig)}"


class MockIapJwks(http.server.ThreadingHTTPServer):
    """Minimal GCP-IAP-style ES256 JWKS server (no OIDC discovery, no userinfo)."""

    def __init__(self):
        super().__init__(("127.0.0.1", free_port()), MockIapJwksHandler)
        self.key = ec.generate_private_key(ec.SECP256R1())
        self.kid = "iap-ec-v1"
        self.rogue_key = ec.generate_private_key(ec.SECP256R1())
        self.url = f"http://127.0.0.1:{self.server_address[1]}"
        self.minted_tokens: list[str] = []

    def rotate_key(self, new_kid: str):
        self.key = ec.generate_private_key(ec.SECP256R1())
        self.kid = new_kid

    def mint(
        self,
        sub: str | None,
        email: str,
        *,
        aud=IAP_AUDIENCE,
        iss=IAP_ISSUER,
        exp_offset=3600,
        email_verified=None,
        key=None,
        kid=None,
    ) -> str:
        now = int(time.time())
        claims = {"iss": iss, "email": email, "iat": now, "exp": now + exp_offset}
        if sub is not None:
            claims["sub"] = sub
        if aud is not None:
            claims["aud"] = aud
        if email_verified is not None:
            claims["email_verified"] = email_verified
        tok = sign_es256(key or self.key, kid or self.kid, claims)
        self.minted_tokens.append(tok)
        return tok


class MockIapJwksHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == "/jwks":
            body = json.dumps({"keys": [ec_jwk(self.server.key, self.server.kid)]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        # Explicitly 404 /.well-known/openid-configuration and /userinfo just like GCP IAP.
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()


class MockAuthProxy(http.server.ThreadingHTTPServer):
    """Local reverse proxy simulating GCP IAP / Cloudflare Access.

    - Strips any client-supplied `X-Goog-IAP-JWT-Assertion` header.
    - Translates `Cookie: mock_iap_session=<session_key>` into a freshly signed
      ES256 JWT injected in `X-Goog-IAP-JWT-Assertion`.
    - Forwards `Authorization: Bearer rt_*` untouched for API-key callers.
    """

    def __init__(self, jwks: MockIapJwks, upstream_port: int):
        super().__init__(("127.0.0.1", free_port()), MockAuthProxyHandler)
        self.jwks = jwks
        self.upstream_port = upstream_port
        self.url = f"http://127.0.0.1:{self.server_address[1]}"
        self.sessions: dict[str, dict] = {}


class MockAuthProxyHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _proxy(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length) if length > 0 else None

        out_headers = {}
        for k, v in self.headers.items():
            kl = k.lower()
            # Always strip client-supplied proxy JWT header and hop-by-hop headers.
            if kl in (IAP_HEADER.lower(), "host", "connection", "transfer-encoding"):
                continue
            out_headers[k] = v

        # Resolve mock IAP session cookie.
        session_id = None
        cookie_hdr = self.headers.get("Cookie", "")
        for part in cookie_hdr.split(";"):
            k, _, v = part.strip().partition("=")
            if k == "mock_iap_session":
                session_id = v
                break

        if session_id is not None:
            user = self.server.sessions.get(session_id)
            if user is None:
                self.send_response(401)
                self.send_header("Content-Type", "application/json")
                msg = b'{"error":"proxy_unauthenticated"}'
                self.send_header("Content-Length", str(len(msg)))
                self.end_headers()
                self.wfile.write(msg)
                return
            tok = self.server.jwks.mint(
                user["sub"],
                user["email"],
                email_verified=user.get("email_verified"),
            )
            out_headers[IAP_HEADER] = tok

        conn = http.client.HTTPConnection("127.0.0.1", self.server.upstream_port, timeout=30)
        try:
            conn.request(self.command, self.path, body=body, headers=out_headers)
            resp = conn.getresponse()
            resp_body = resp.read()
            self.send_response(resp.status)
            for k, v in resp.getheaders():
                if k.lower() in ("transfer-encoding", "connection"):
                    continue
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(resp_body)
        finally:
            conn.close()

    do_GET = _proxy
    do_POST = _proxy
    do_PUT = _proxy
    do_PATCH = _proxy
    do_DELETE = _proxy


def raw_http(port: int, method: str, path: str, headers: list[tuple[str, str]], body=None):
    """Low-level HTTP call supporting duplicate headers (for smuggling tests)."""
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    try:
        conn.putrequest(method, path)
        payload = json.dumps(body).encode() if body is not None else None
        if payload is not None:
            conn.putheader("Content-Type", "application/json")
            conn.putheader("Content-Length", str(len(payload)))
        for k, v in headers:
            conn.putheader(k, v)
        conn.endheaders(payload)
        resp = conn.getresponse()
        raw = resp.read()
        try:
            return resp.status, json.loads(raw) if raw else None
        except ValueError:
            return resp.status, raw.decode(errors="replace")
    finally:
        conn.close()


def token_of(link: str) -> str:
    return link.rsplit("token=", 1)[1]


class Harness:
    def __init__(self, args):
        self.args = args
        self.directory = Path(tempfile.mkdtemp(prefix="runtara-proxy-jwt-"))
        self.containers: list[str] = []
        self.procs: list[tuple[str, subprocess.Popen, Path]] = []
        self.jwks = MockIapJwks()
        threading.Thread(target=self.jwks.serve_forever, daemon=True).start()
        self.proxy: MockAuthProxy | None = None
        self.seal_dir: Path | None = None
        self.failed = False

    def command(self, *argv, input=None, env=None) -> str:
        return subprocess.run(
            argv, input=input, env=env, check=True, capture_output=True, text=True
        ).stdout

    def psql(self, database: str, query: str, user="postgres") -> str:
        return self.command(
            "docker", "exec", "-i", self.postgres,
            "psql", "-U", user, "-d", database,
            "-X", "-A", "-t", "-v", "ON_ERROR_STOP=1",
            input=query,
        ).strip()

    def start_infra(self):
        name = f"runtara-proxy-pg-{uuid.uuid4().hex[:8]}"
        self.command(
            "docker", "run", "-d", "--rm", "--name", name, "-p", "127.0.0.1::5432",
            "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "pgvector/pgvector:pg16",
        )
        self.containers.append(name)
        self.postgres = name
        pg_port = self.command("docker", "port", name, "5432").split(":")[-1].strip()
        eventually(
            lambda: subprocess.run(
                ["docker", "exec", name, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                capture_output=True,
            ).returncode == 0
        )
        time.sleep(1)
        for ext in ["uuid-ossp", "vector", "fuzzystrmatch", "pg_trgm"]:
            self.psql("template1", f'CREATE EXTENSION IF NOT EXISTS "{ext}";')
        self.psql("postgres", "CREATE ROLE runtara LOGIN NOSUPERUSER NOBYPASSRLS CREATEDB;")
        for db in ["server", "runtime"]:
            self.psql("postgres", f"CREATE DATABASE {db} OWNER runtara;")
        self.db_url = lambda db: f"postgresql://runtara@127.0.0.1:{pg_port}/{db}"

        valkey = f"runtara-proxy-valkey-{uuid.uuid4().hex[:8]}"
        self.command(
            "docker", "run", "-d", "--rm", "--name", valkey, "-p", "127.0.0.1::6379",
            "valkey/valkey:8-alpine",
        )
        self.containers.append(valkey)
        self.valkey_port = self.command("docker", "port", valkey, "6379").split(":")[-1].strip()

        self.ui = "https://console.example.test"
        self.wrapping_key = base64.b64encode(os.urandom(32)).decode()
        (self.directory / ".env").touch()

        # Generate ephemeral PKI once for the run channel and split-role mTLS.
        self.pki_engine = self.directory / "pki-engine"
        self.pki_executor = self.directory / "pki-executor"
        self.pki_api = self.directory / "pki-api"
        self.command(
            str(Path(self.args.executor).resolve()),
            "init-pki",
            "--server-dir", str(self.pki_engine),
            "--executor-dir", str(self.pki_executor),
            "--api-dir", str(self.pki_api),
        )

    def base_env(self, *, trust_jwt_email: bool) -> dict[str, str]:
        env = {k: os.environ[k] for k in ["PATH", "HOME", "TMPDIR"] if k in os.environ}
        channel_port = free_port()
        env.update({
            "RUNTARA_SEAL_WRAPPING_KEY": self.wrapping_key,
            "RUNTARA_SERVER_DATABASE_URL": self.db_url("server"),
            "RUNTARA_DATABASE_URL": self.db_url("runtime"),
            "RUNTARA_EXECUTOR_TLS_DIR": str(self.pki_engine),
            "RUNTARA_RUN_CHANNEL_LISTEN": f"127.0.0.1:{channel_port}",
            "RUNTARA_RUN_CHANNEL_ENDPOINT": f"https://127.0.0.1:{channel_port}",
            "AUTH_PROVIDER": "oidc",
            "TENANT_ID": TENANT,
            "OAUTH2_ISSUER": IAP_ISSUER,
            "OAUTH2_JWKS_URI": self.jwks.url + "/jwks",
            "OAUTH2_AUDIENCE": IAP_AUDIENCE,
            "OAUTH2_TOKEN_HEADER": IAP_HEADER,
            "RUNTARA_UI_PUBLIC_URL": self.ui,
            "SERVER_HOST": "127.0.0.1",
            "RUNTARA_EMBEDDED": "true",
            "DATA_DIR": str(self.directory / "data"),
            "OTEL_SDK_DISABLED": "true",
            # Deliberately verbose to verify sensitive header redaction!
            "RUST_LOG": "info,runtara_server=debug,tower_http=trace",
            "VALKEY_HOST": "127.0.0.1",
            "VALKEY_PORT": self.valkey_port,
        })
        if trust_jwt_email:
            env["OAUTH2_TRUST_JWT_EMAIL"] = "true"
        if self.args.components:
            env["RUNTARA_AGENT_COMPONENTS_DIR"] = str(Path(self.args.components).resolve())
        return env

    def stop_servers(self):
        if self.proxy is not None:
            self.proxy.shutdown()
            self.proxy.server_close()
            self.proxy = None
        for _, proc, _ in self.procs:
            if proc.poll() is None:
                proc.terminate()
        for _, proc, _ in self.procs:
            try:
                proc.wait(20)
            except subprocess.TimeoutExpired:
                proc.kill()
        self.procs.clear()
        if self.seal_dir is not None:
            shutil.rmtree(self.seal_dir, ignore_errors=True)
            self.seal_dir = None

    def start_single_server(self, tag: str, *, trust_jwt_email: bool) -> tuple[int, Path]:
        self.stop_servers()
        port = free_port()
        env = self.base_env(trust_jwt_email=trust_jwt_email)
        env["SERVER_PORT"] = str(port)
        env["RUNTARA_CORE_HTTP_PORT"] = str(free_port())
        log_path = self.directory / f"server-{tag}.log"
        log_file = open(log_path, "wb")
        proc = subprocess.Popen(
            [str(Path(self.args.server).resolve())],
            cwd=self.directory,
            env=env,
            stdout=log_file,
            stderr=subprocess.STDOUT,
        )
        self.procs.append((tag, proc, log_path))
        self.cli_env = env

        def ready():
            if proc.poll() is not None:
                raise FatalError(f"server-{tag} exited early ({proc.returncode})")
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/ready", timeout=2) as r:
                return r.status == 200

        eventually(ready, 120)
        self.proxy = MockAuthProxy(self.jwks, port)
        self.seed_sessions()
        threading.Thread(target=self.proxy.serve_forever, daemon=True).start()
        return port, log_path

    def start_split_roles(self, seal_bin: Path) -> tuple[int, int, Path, Path]:
        self.stop_servers()
        # Copy only agent metadata descriptions for the API role (no wasm, no secrets).
        meta_dir = self.directory / "agent-descriptions"
        meta_dir.mkdir(exist_ok=True)
        for meta in Path(self.args.components).resolve().glob("runtara_agent_*.meta.json"):
            shutil.copy2(meta, meta_dir / meta.name)

        # Start seal on a short Unix socket path (required when RUNTARA_ROLE=engine).
        self.seal_dir = Path(tempfile.mkdtemp(prefix="rseal.", dir="/tmp"))
        (self.seal_dir / "keys").mkdir()
        kek = self.seal_dir / "kek"
        kek.write_bytes(os.urandom(32))
        os.chmod(kek, 0o600)
        seal_sock = self.seal_dir / "seal.sock"
        seal_toml = self.seal_dir / "seal.toml"
        seal_toml.write_text(
            f"""[listen]
unix = "{seal_sock}"

[[callers]]
name = "runtara-server"
unix_uid = {os.getuid()}
keysets = ["*"]
admin = true
destroy_keysets = true

[keys]
source = {{ dir = "{self.seal_dir / 'keys'}" }}
wrap = {{ file = "{kek}" }}
lock_memory = "off"

[network]
allow_private_cidrs = ["127.0.0.0/8", "::1/128"]
private_rule_cidrs = ["127.0.0.0/8", "::1/128"]

[audit]
sink = {{ file = "{self.seal_dir / 'audit.jsonl'}" }}
"""
        )
        os.chmod(seal_toml, 0o600)
        seal_log = self.directory / "seal.log"
        seal_proc = subprocess.Popen(
            [str(seal_bin.resolve()), "serve", "--config", str(seal_toml)],
            cwd=self.directory,
            stdout=open(seal_log, "wb"),
            stderr=subprocess.STDOUT,
        )
        self.procs.append(("seal", seal_proc, seal_log))

        def seal_ready():
            if seal_proc.poll() is not None:
                raise FatalError(f"seal exited early ({seal_proc.returncode})")
            return seal_sock.exists()

        eventually(seal_ready, 20)

        engine_port = free_port()
        api_port = free_port()

        engine_env = self.base_env(trust_jwt_email=True)
        engine_env.pop("RUNTARA_SEAL_WRAPPING_KEY", None)
        engine_env.update({
            "RUNTARA_ROLE": "engine",
            "RUNTARA_ENGINE_LISTEN": f"127.0.0.1:{engine_port}",
            "RUNTARA_ENGINE_TLS_DIR": str(self.pki_engine),
            "RUNTARA_CORE_HTTP_PORT": str(free_port()),
            "RUNTARA_SEAL_MODE": "unix",
            "RUNTARA_SEAL_SOCKET": str(seal_sock),
        })
        engine_log = self.directory / "engine.log"
        engine_proc = subprocess.Popen(
            [str(Path(self.args.server).resolve())],
            cwd=self.directory,
            env=engine_env,
            stdout=open(engine_log, "wb"),
            stderr=subprocess.STDOUT,
        )
        self.procs.append(("engine", engine_proc, engine_log))

        def engine_ready():
            if engine_proc.poll() is not None:
                raise FatalError(f"engine exited early ({engine_proc.returncode})")
            return "engine is ready" in engine_log.read_text(errors="replace")

        eventually(engine_ready, 120)

        # Strict minimal API env (nothing from the engine!).
        api_env = {k: os.environ[k] for k in ["PATH", "HOME", "TMPDIR"] if k in os.environ}
        api_env.update({
            "RUNTARA_ROLE": "api",
            "RUNTARA_ENGINE_URL": f"https://127.0.0.1:{engine_port}",
            "RUNTARA_ENGINE_TLS_DIR": str(self.pki_api),
            "RUNTARA_SERVER_DATABASE_URL": self.db_url("server"),
            "RUNTARA_AGENT_COMPONENTS_DIR": str(meta_dir),
            "AUTH_PROVIDER": "oidc",
            "TENANT_ID": TENANT,
            "OAUTH2_ISSUER": IAP_ISSUER,
            "OAUTH2_JWKS_URI": self.jwks.url + "/jwks",
            "OAUTH2_AUDIENCE": IAP_AUDIENCE,
            "OAUTH2_TOKEN_HEADER": IAP_HEADER,
            "OAUTH2_TRUST_JWT_EMAIL": "true",
            "RUNTARA_UI_PUBLIC_URL": self.ui,
            "SERVER_HOST": "127.0.0.1",
            "SERVER_PORT": str(api_port),
            "VALKEY_HOST": "127.0.0.1",
            "VALKEY_PORT": self.valkey_port,
            "OTEL_SDK_DISABLED": "true",
            "RUST_LOG": "info,runtara_server=debug,tower_http=trace",
        })
        api_log = self.directory / "api.log"
        api_proc = subprocess.Popen(
            [str(Path(self.args.server).resolve())],
            cwd=self.directory,
            env=api_env,
            stdout=open(api_log, "wb"),
            stderr=subprocess.STDOUT,
        )
        self.procs.append(("api", api_proc, api_log))

        def api_ready():
            if api_proc.poll() is not None:
                raise FatalError(f"api exited early ({api_proc.returncode})")
            return urllib.request.urlopen(f"http://127.0.0.1:{api_port}/ready", timeout=2).status == 200

        eventually(api_ready, 120)

        self.proxy = MockAuthProxy(self.jwks, api_port)
        self.seed_sessions()
        threading.Thread(target=self.proxy.serve_forever, daemon=True).start()
        return api_port, engine_port, api_log, engine_log

    def seed_sessions(self):
        assert self.proxy is not None
        self.proxy.sessions = {
            "alice": {"sub": "accounts.google.com:1001", "email": "alice@acme.test"},
            "bob": {"sub": "accounts.google.com:1002", "email": "bob@acme.test"},
            "bob_unverified": {
                "sub": "accounts.google.com:1002",
                "email": "bob@acme.test",
                "email_verified": False,
            },
            "carol": {"sub": "accounts.google.com:1003", "email": "carol@acme.test"},
            "dave": {"sub": "accounts.google.com:1004", "email": "dave@acme.test"},
            "eve": {"sub": "accounts.google.com:1999", "email": "eve@acme.test"},
        }

    def cli(self, *argv: str) -> str:
        return self.command(
            str(Path(self.args.server).resolve()), *argv, env=self.cli_env
        )

    def via_proxy(
        self,
        method: str,
        path: str,
        *,
        session: str | None = None,
        api_key: str | None = None,
        extra_headers: list[tuple[str, str]] | None = None,
        body=None,
        tenant: str | None = TENANT,
    ):
        assert self.proxy is not None
        prefix = f"/api/runtime/{tenant}" if tenant else "/api/runtime"
        hdrs: list[tuple[str, str]] = []
        if session is not None:
            hdrs.append(("Cookie", f"mock_iap_session={session}"))
        if api_key is not None:
            hdrs.append(("Authorization", f"Bearer {api_key}"))
        if extra_headers:
            hdrs.extend(extra_headers)
        return raw_http(self.proxy.server_address[1], method, prefix + path, hdrs, body=body)

    def expect_proxy(self, status: int, method: str, path: str, what: str, **kwargs):
        got, answer = self.via_proxy(method, path, **kwargs)
        assert got == status, f"{what}: expected {status}, got {got}: {answer}"
        return answer

    def assert_no_jwt_leaked(self, log_path: Path):
        text = log_path.read_text(errors="replace")
        for tok in self.jwks.minted_tokens:
            # Check signature segment (unique per JWT) and header.payload prefix.
            sig = tok.split(".")[2]
            assert tok not in text, f"FULL JWT LEAKED in {log_path.name}!"
            assert sig not in text, f"JWT SIGNATURE LEAKED in {log_path.name}!"

    def close(self):
        if self.failed:
            for name, _, log_path in self.procs:
                if log_path.exists():
                    print(f"--- {name} ({log_path.name}, tail) ---", file=sys.stderr)
                    print(log_path.read_text(errors="replace")[-4000:], file=sys.stderr)
        self.stop_servers()
        for c in self.containers:
            subprocess.run(["docker", "rm", "-f", c], capture_output=True)
        self.jwks.shutdown()
        self.jwks.server_close()
        if not self.failed:
            shutil.rmtree(self.directory, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--server", default="target/debug/runtara-server")
    parser.add_argument("--executor", default="target/debug/runtara-executor")
    parser.add_argument("--seal", default=os.environ.get("SEAL_BIN", ""))
    parser.add_argument(
        "--components",
        default=os.environ.get("RUNTARA_AGENT_COMPONENTS_DIR", "target/wasm32-wasip2/release"),
    )
    args = parser.parse_args()

    seal_bin: Path | None = Path(args.seal) if args.seal else None
    if seal_bin is None or not seal_bin.is_file():
        candidates = sorted(Path("target/seal").glob("*/bin/seal"))
        seal_bin = candidates[-1] if candidates else None

    h = Harness(args)
    try:
        print("Starting isolated Postgres (NOBYPASSRLS) + Valkey + Mock ES256 JWKS...")
        h.start_infra()

        # =====================================================================
        # SUITE A: Single-process with OAUTH2_TOKEN_HEADER + OAUTH2_TRUST_JWT_EMAIL=true
        # =====================================================================
        print("\n=== Suite A: Single-process behind Mock IAP Proxy (OAUTH2_TRUST_JWT_EMAIL=true) ===")
        server_port, log_a = h.start_single_server("suite-a", trust_jwt_email=True)

        print("1. Readiness check (/ready) with EC P-256 JWKS...")
        st, ready = raw_http(server_port, "GET", "/ready", [])
        assert st == 200 and ready == {"status": "ready"}, (st, ready)
        print("   /ready = 200 ready ✓")

        print("2. Direct spoofing & header-smuggling attacks (bypassing proxy)...")
        valid_alice = h.jwks.mint("accounts.google.com:1001", "alice@acme.test")
        rogue_alice = h.jwks.mint(
            "accounts.google.com:1001", "alice@acme.test", key=h.jwks.rogue_key
        )
        wrong_aud = h.jwks.mint(
            "accounts.google.com:1001", "alice@acme.test", aud="/projects/999/global/backendServices/1"
        )
        missing_aud = h.jwks.mint("accounts.google.com:1001", "alice@acme.test", aud=None)
        missing_sub = h.jwks.mint(None, "alice@acme.test")
        empty_sub = h.jwks.mint("   ", "alice@acme.test")
        expired_jwt = h.jwks.mint("accounts.google.com:1001", "alice@acme.test", exp_offset=-3600)

        for desc, path, hdrs in [
            ("no headers", f"/api/runtime/{TENANT}/workflows", []),
            ("rogue EC key", f"/api/runtime/{TENANT}/workflows", [(IAP_HEADER, rogue_alice)]),
            ("wrong aud (API)", f"/api/runtime/{TENANT}/workflows", [(IAP_HEADER, wrong_aud)]),
            ("missing aud (API)", f"/api/runtime/{TENANT}/workflows", [(IAP_HEADER, missing_aud)]),
            ("wrong aud (MCP)", f"/mcp/{TENANT}", [(IAP_HEADER, wrong_aud)]),
            ("missing aud (MCP)", f"/mcp/{TENANT}", [(IAP_HEADER, missing_aud)]),
            ("missing sub", f"/api/runtime/{TENANT}/workflows", [(IAP_HEADER, missing_sub)]),
            ("empty sub", f"/api/runtime/{TENANT}/workflows", [(IAP_HEADER, empty_sub)]),
            ("expired JWT", f"/api/runtime/{TENANT}/workflows", [(IAP_HEADER, expired_jwt)]),
            (
                "valid JWT in Authorization header",
                f"/api/runtime/{TENANT}/workflows",
                [("Authorization", f"Bearer {valid_alice}")],
            ),
            (
                "duplicate IAP header (smuggling)",
                f"/api/runtime/{TENANT}/workflows",
                [(IAP_HEADER, rogue_alice), (IAP_HEADER, valid_alice)],
            ),
        ]:
            st, body = raw_http(server_port, "GET", path, hdrs)
            assert st == 401, f"{desc}: expected 401, got {st}: {body}"
        print("   all 11 spoofing/smuggling/MCP-aud/sub vectors rejected with 401 ✓")

        print("3. Same-origin browser cookie flow via Mock Proxy + first owner bootstrap...")
        # Even if client sends a spoofed header to the proxy, proxy strips it.
        h.expect_proxy(
            403, "GET", "/workflows", "alice before membership",
            session="alice",
            extra_headers=[(IAP_HEADER, rogue_alice)],
        )
        printed = h.cli("invite", "--tenant", TENANT, "--email", "Alice@Acme.test")
        link = next(line.split(": ", 1)[1] for line in printed.splitlines() if "Accept link" in line)
        accepted = h.expect_proxy(
            200, "POST", "/invitations/accept", "alice accepts owner invite via JWT email claim",
            session="alice", body={"token": token_of(link)},
        )
        assert accepted == {"tenant": TENANT, "role": "owner"}, accepted
        me = h.expect_proxy(200, "GET", "/me", "alice /me", session="alice")
        assert me["role"] == "owner", me
        assert me["user_id"] == "accounts.google.com:1001", me
        assert me["email"] == "alice@acme.test", me
        assert me["auth_provider"] == "oidc", me
        assert me["invitations_supported"] is True, me
        assert "user_management:access" in me["permissions"], me
        h.expect_proxy(200, "GET", "/workflows", "alice lists workflows", session="alice")
        print("   cookie -> ES256 proxy header -> invite accepted (no userinfo) -> owner ✓")

        print("4. Invitations, email_verified=false guard, and RBAC via proxy...")
        made = h.expect_proxy(
            201, "POST", "/people/invitations", "owner invites bob",
            session="alice", body={"emails": ["bob@acme.test"], "role": "member"},
        )
        bob_link = made["invitations"][0]["link"]
        h.expect_proxy(
            403, "POST", "/invitations/accept", "eve tries bob's link",
            session="eve", body={"token": token_of(bob_link)},
        )
        h.expect_proxy(
            403, "POST", "/invitations/accept", "bob with email_verified=false",
            session="bob_unverified", body={"token": token_of(bob_link)},
        )
        bob_acc = h.expect_proxy(
            200, "POST", "/invitations/accept", "bob accepts with IAP JWT (no email_verified)",
            session="bob", body={"token": token_of(bob_link)},
        )
        assert bob_acc["role"] == "member", bob_acc
        h.expect_proxy(
            200, "POST", "/workflows/create", "bob creates workflow as member",
            session="bob", body={"name": "IAP Workflow", "description": "created via proxy"},
        )
        h.expect_proxy(
            204, "PATCH", "/people/accounts.google.com:1002", "owner demotes bob to viewer",
            session="alice", body={"role": "viewer"},
        )
        h.expect_proxy(
            403, "POST", "/workflows/create", "viewer bob refused write",
            session="bob", body={"name": "Blocked", "description": "nope"},
        )
        h.expect_proxy(
            204, "PATCH", "/people/accounts.google.com:1002", "owner restores bob to member",
            session="alice", body={"role": "member"},
        )
        print("   wrong email 403; email_verified=false 403; RBAC enforced on next request ✓")

        print("5. API key (`Authorization: Bearer rt_*`) alongside custom header + removal...")
        key_resp = h.expect_proxy(
            201, "POST", "/api-keys", "bob mints API key",
            session="bob", body={"name": "ci-key"},
        )
        api_key = key_resp.get("key") or key_resp.get("data", {}).get("key")
        assert api_key and api_key.startswith("rt_"), key_resp
        # Call using ONLY `Authorization: Bearer rt_*` (no proxy JWT header!).
        h.expect_proxy(200, "GET", "/workflows", "API key via proxy without cookie", api_key=api_key)
        st, _ = raw_http(
            server_port, "GET", f"/api/runtime/{TENANT}/workflows",
            [("Authorization", f"Bearer {api_key}")],
        )
        assert st == 200, f"direct API key failed: {st}"
        # Remove bob -> both proxied IAP session and API key stop working immediately.
        h.expect_proxy(
            204, "DELETE", "/people/accounts.google.com:1002", "owner removes bob",
            session="alice",
        )
        h.expect_proxy(403, "GET", "/workflows", "removed bob via proxy", session="bob")
        st, _ = h.via_proxy("GET", "/workflows", api_key=api_key)
        assert st in (401, 403), f"removed bob's API key should be refused, got {st}"
        print("   rt_* key authenticates without IAP header; revoked with member ✓")

        print("6. Live ES256 key rotation on JWKS cache miss...")
        # Wait past the 10s default miss cooldown? Startup was >10s ago only if tests took >10s;
        # wait briefly so miss_cooldown (10s) is guaranteed elapsed since startup fetch.
        time.sleep(10.5)
        h.jwks.rotate_key("iap-ec-v2")
        h.expect_proxy(200, "GET", "/workflows", "alice after EC key rotation", session="alice")
        print("   rotated kid -> on-demand JWKS refresh -> 200 ✓")

        print("7. Log redaction audit (sensitive_headers)...")
        h.assert_no_jwt_leaked(log_a)
        print("   zero JWT values leaked in verbose debug/trace server logs ✓")

        # =====================================================================
        # SUITE B: OAUTH2_TOKEN_HEADER without OAUTH2_TRUST_JWT_EMAIL
        # =====================================================================
        print("\n=== Suite B: Invitations-disabled posture (OAUTH2_TRUST_JWT_EMAIL unset) ===")
        _, log_b = h.start_single_server("suite-b", trust_jwt_email=False)

        me_b = h.expect_proxy(200, "GET", "/me", "alice /me without JWT email trust", session="alice")
        assert me_b["invitations_supported"] is False, me_b
        people_b = h.expect_proxy(200, "GET", "/people", "alice /people", session="alice")
        assert people_b["invitationsSupported"] is False, people_b

        inv_err = h.expect_proxy(
            409, "POST", "/people/invitations", "create_invitations blocked with 409",
            session="alice", body={"emails": ["carol@acme.test"], "role": "member"},
        )
        assert inv_err["code"] == "invitations_unavailable", inv_err

        # Even a CLI-minted invite cannot be accepted when OAUTH2_TRUST_JWT_EMAIL is off.
        cli_inv = h.cli("invite", "--tenant", TENANT, "--email", "carol@acme.test")
        cli_link = next(line.split(": ", 1)[1] for line in cli_inv.splitlines() if "Accept link" in line)
        acc_err = h.expect_proxy(
            403, "POST", "/invitations/accept", "accept refused without JWT email trust",
            session="carol", body={"token": token_of(cli_link)},
        )
        assert acc_err["code"] == "email_not_verified", acc_err

        # Operator seats carol directly via `runtara-server members add`.
        h.cli(
            "members", "add",
            "--tenant", TENANT,
            "--subject", "accounts.google.com:1003",
            "--email", "carol@acme.test",
            "--role", "member",
        )
        h.expect_proxy(200, "GET", "/workflows", "carol seated via CLI", session="carol")
        h.assert_no_jwt_leaked(log_b)
        print("   invitations_supported=false; 409 on create; 403 on accept; CLI `members add` works ✓")

        # =====================================================================
        # SUITE C: Split-role (`api` + `engine` over mTLS) behind Mock IAP Proxy
        # =====================================================================
        if Path(args.executor).is_file() and seal_bin is not None and seal_bin.is_file():
            print("\n=== Suite C: Split-role (`api` + `engine` over mTLS) behind Mock IAP Proxy ===")
            _, engine_port, api_log, engine_log = h.start_split_roles(seal_bin)

            # Engine-served connections route (`Served::Connections`) via proxy -> api -> mTLS -> engine!
            h.expect_proxy(200, "GET", "/connections", "alice GET /connections via split roles", session="alice")

            # Engine operation: `InvitePeople` + `AcceptInvitation` across mTLS!
            made_c = h.expect_proxy(
                201, "POST", "/people/invitations", "alice invites dave across api->engine",
                session="alice", body={"emails": ["dave@acme.test"], "role": "member"},
            )
            dave_link = made_c["invitations"][0]["link"]
            dave_acc = h.expect_proxy(
                200, "POST", "/invitations/accept", "dave accepts across api->engine mTLS",
                session="dave", body={"token": token_of(dave_link)},
            )
            assert dave_acc == {"tenant": TENANT, "role": "member"}, dave_acc

            # Engine operation: `MyTenants` across mTLS!
            h.expect_proxy(
                200, "PATCH", "/workspace", "name workspace",
                session="alice", body={"name": "Acme IAP"},
            )
            mine = h.expect_proxy(
                200, "GET", "/me/tenants", "dave /me/tenants across api->engine",
                session="dave", tenant=None,
            )
            assert mine == {"tenants": [{"id": TENANT, "name": "Acme IAP", "role": "member"}]}, mine
            eve_mine = h.expect_proxy(
                200, "GET", "/me/tenants", "stranger /me/tenants across api->engine",
                session="eve", tenant=None,
            )
            assert eve_mine == {"tenants": []}, eve_mine

            # Zero-trust engine check: even with the API's mTLS certificate, the engine
            # refuses forged/missing custom-header ES256 JWTs in `x-runtara-presented`.
            import ssl
            ctx = ssl.create_default_context(cafile=str(h.pki_api / "ca.pem"))
            ctx.check_hostname = False
            # Python 3.13+/OpenSSL 3.4 enables VERIFY_X509_STRICT by default, which
            # rejects rcgen test CAs lacking an Authority Key Identifier extension.
            if hasattr(ssl, "VERIFY_X509_STRICT"):
                ctx.verify_flags &= ~ssl.VERIFY_X509_STRICT
            ctx.load_cert_chain(
                certfile=str(h.pki_api / "tls.pem"),
                keyfile=str(h.pki_api / "tls.key"),
            )
            rogue_presented = base64.b64encode(
                json.dumps({
                    "door": "api",
                    "headers": [[IAP_HEADER.lower(), rogue_alice]],
                    "requested_tenant": TENANT,
                    "as_a_member": True,
                }).encode()
            ).decode()
            empty_presented = base64.b64encode(
                json.dumps({
                    "door": "api",
                    "headers": [],
                    "requested_tenant": TENANT,
                    "as_a_member": True,
                }).encode()
            ).decode()
            for desc, pres in [("rogue ES256 JWT", rogue_presented), ("empty headers", empty_presented)]:
                mconn = http.client.HTTPSConnection("127.0.0.1", engine_port, context=ctx, timeout=15)
                try:
                    mconn.request(
                        "POST",
                        "/engine/v1/operations/TenantConnections",
                        body=json.dumps({"tenant_id": TENANT}).encode(),
                        headers={
                            "Content-Type": "application/json",
                            "x-runtara-presented": pres,
                        },
                    )
                    mresp = mconn.getresponse()
                    mbody = mresp.read().decode(errors="replace")
                    assert mresp.status == 401, f"engine direct ({desc}): expected 401, got {mresp.status}: {mbody}"
                finally:
                    mconn.close()

            h.assert_no_jwt_leaked(api_log)
            h.assert_no_jwt_leaked(engine_log)
            print("   api -> mTLS(Presented) -> engine verified ES256 + membership + invite + zero-trust + zero leaks ✓")
        else:
            print(f"\n[SKIPPED] Suite C (split-role): {args.executor} not found")

        print("\nSUCCESS: all Mode 1 local mock OAuth/IAP proxy E2E checks passed!")
    except BaseException:
        h.failed = True
        raise
    finally:
        h.close()


if __name__ == "__main__":
    main()
