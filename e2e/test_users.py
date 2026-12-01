#!/usr/bin/env python3
"""E2E test: users, tenants and roles are runtara's own (docs/users.md).

A server signs users in with OIDC against a mock issuer (discovery, JWKS and
userinfo) and connects to its databases as a plain role, so row-level security
binds every query. Through the API only:

  1. FIRST OWNER   `runtara-server invite` prints a link; the owner, refused
                   until then, accepts it and acts as owner.
  2. INVITATIONS   the owner invites by email; the link is accepted only by
                   the verified email it was sent to, and only once.
  3. ROLES         a member writes; made a viewer, they are refused writes on
                   the next request; an admin cannot touch an owner; the last
                   owner stays.
  4. REMOVAL       a removed member is refused on the next request, and the
                   API key they issued with them.
  5. TENANTS       /me/tenants lists the caller's tenants by name.

Requires Docker (pgvector/pgvector:pg16, valkey/valkey:8-alpine), Python `cryptography`, a built
server (`cargo build -p runtara-server`; `--server` names another binary) and the agent components
(scripts/build-agent-components.sh; `--components` names another directory).
"""

import argparse
import base64
import http.server
import json
import os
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
from cryptography.hazmat.primitives.asymmetric import padding, rsa

TENANT = "acme"


def b64(raw):
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def eventually(check, seconds=60):
    deadline = time.time() + seconds
    while True:
        try:
            if check():
                return
        except Exception:
            pass
        if time.time() > deadline:
            raise AssertionError("timed out waiting")
        time.sleep(0.5)


class Issuer(http.server.ThreadingHTTPServer):
    """An OIDC issuer: discovery, a JWKS, tokens it signs, and userinfo that vouches for
    the email a token was made for (verified unless asked otherwise)."""

    def __init__(self):
        super().__init__(("127.0.0.1", free_port()), IssuerHandler)
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        self.url = f"http://127.0.0.1:{self.server_address[1]}"
        self.people = {}

    def token(self, sub, email, verified=True):
        self.people[sub] = {"email": email, "email_verified": verified, "name": sub.title()}
        now = int(time.time())
        header = b64(json.dumps({"alg": "RS256", "kid": "users", "typ": "JWT"}).encode())
        claims = b64(json.dumps({"iss": self.url, "sub": sub, "aud": "users-api",
                                 "iat": now, "exp": now + 3600}).encode())
        signature = self.key.sign(f"{header}.{claims}".encode(), padding.PKCS1v15(), hashes.SHA256())
        return f"{header}.{claims}.{b64(signature)}"

    def jwks(self):
        numbers = self.key.public_key().public_numbers()
        n = numbers.n.to_bytes((numbers.n.bit_length() + 7) // 8, "big")
        return {"keys": [{"kty": "RSA", "kid": "users", "use": "sig", "alg": "RS256",
                          "n": b64(n), "e": b64(numbers.e.to_bytes(3, "big"))}]}


class IssuerHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def answer(self, status, body):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        issuer = self.server
        if self.path == "/.well-known/openid-configuration":
            return self.answer(200, {"issuer": issuer.url, "jwks_uri": issuer.url + "/jwks",
                                     "userinfo_endpoint": issuer.url + "/userinfo"})
        if self.path == "/jwks":
            return self.answer(200, issuer.jwks())
        if self.path == "/userinfo":
            token = self.headers.get("Authorization", "").removeprefix("Bearer ")
            try:
                payload = token.split(".")[1]
                sub = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))["sub"]
                return self.answer(200, {"sub": sub, **issuer.people[sub]})
            except Exception:
                return self.answer(401, {"error": "invalid_token"})
        return self.answer(404, {})


class Run:
    def __init__(self, args):
        self.args = args
        self.directory = Path(tempfile.mkdtemp(prefix="runtara-users-"))
        self.containers = []
        self.server = None
        self.issuer = Issuer()
        threading.Thread(target=self.issuer.serve_forever, daemon=True).start()

    def command(self, *argv, input=None, env=None):
        return subprocess.run(argv, input=input, env=env, check=True, capture_output=True, text=True).stdout

    def psql(self, database, query, user="postgres"):
        return self.command("docker", "exec", "-i", self.postgres, "psql", "-U", user, "-d", database,
                            "-X", "-A", "-t", "-v", "ON_ERROR_STOP=1", input=query).strip()

    def start(self):
        name = f"runtara-users-{uuid.uuid4().hex[:8]}"
        self.command("docker", "run", "-d", "--rm", "--name", name, "-p", "127.0.0.1::5432",
                     "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "pgvector/pgvector:pg16")
        self.containers.append(name)
        self.postgres = name
        port = self.command("docker", "port", name, "5432").split(":")[-1].strip()
        eventually(lambda: subprocess.run(["docker", "exec", name, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                                          capture_output=True).returncode == 0)
        time.sleep(1)
        # The server connects as a plain role: row-level security binds it.
        for extension in ["uuid-ossp", "vector", "fuzzystrmatch", "pg_trgm"]:
            self.psql("template1", f'CREATE EXTENSION IF NOT EXISTS "{extension}";')
        self.psql("postgres", "CREATE ROLE runtara LOGIN NOSUPERUSER NOBYPASSRLS CREATEDB;")
        for database in ["server", "runtime"]:
            self.psql("postgres", f"CREATE DATABASE {database} OWNER runtara;")
        url = lambda database: f"postgresql://runtara@127.0.0.1:{port}/{database}"
        valkey = f"runtara-users-valkey-{uuid.uuid4().hex[:8]}"
        self.command("docker", "run", "-d", "--rm", "--name", valkey, "-p", "127.0.0.1::6379", "valkey/valkey:8-alpine")
        self.containers.append(valkey)
        valkey_port = self.command("docker", "port", valkey, "6379").split(":")[-1].strip()
        self.ui = "https://console.example.test"
        self.env = {key: os.environ[key] for key in ["PATH", "HOME", "TMPDIR"] if key in os.environ}
        self.env.update({
            "RUNTARA_CONNECTIONS_ENCRYPTION_KEY": base64.b64encode(os.urandom(32)).decode(),
            "RUNTARA_SERVER_DATABASE_URL": url("server"), "RUNTARA_DATABASE_URL": url("runtime"),
            "AUTH_PROVIDER": "oidc", "TENANT_ID": TENANT, "OAUTH2_ISSUER": self.issuer.url,
            "OAUTH2_JWKS_URI": self.issuer.url + "/jwks", "OAUTH2_AUDIENCE": "users-api",
            "RUNTARA_UI_PUBLIC_URL": self.ui, "SERVER_HOST": "127.0.0.1",
            "SERVER_PORT": str(free_port()), "RUNTARA_CORE_HTTP_PORT": str(free_port()),
            "RUNTARA_EMBEDDED": "true", "DATA_DIR": str(self.directory / "data"),
            "OTEL_SDK_DISABLED": "true", "RUST_LOG": "warn",
            "VALKEY_HOST": "127.0.0.1", "VALKEY_PORT": valkey_port,
        })
        if self.args.components:
            self.env["RUNTARA_AGENT_COMPONENTS_DIR"] = str(Path(self.args.components).resolve())
        (self.directory / ".env").touch()
        self.base = f"http://127.0.0.1:{self.env['SERVER_PORT']}"
        log = open(self.directory / "server.log", "wb")
        self.server = subprocess.Popen([str(Path(self.args.server).resolve())], cwd=self.directory,
                                       env=self.env, stdout=log, stderr=subprocess.STDOUT)

        def up():
            assert self.server.poll() is None, "the server exited"
            with urllib.request.urlopen(self.base + "/health", timeout=2) as response:
                return response.status == 200
        eventually(up, 180)

    def cli(self, *argv):
        return subprocess.run([str(Path(self.args.server).resolve()), *argv], cwd=self.directory, env=self.env,
                              check=True, capture_output=True, text=True).stdout

    def call(self, method, path, token, body=None, tenant=TENANT):
        prefix = f"/api/runtime/{tenant}" if tenant else "/api/runtime"
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(self.base + prefix + path, data=data, method=method,
                                         headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                raw = response.read()
                return response.status, json.loads(raw) if raw else None
        except urllib.error.HTTPError as error:
            raw = error.read()
            try:
                return error.code, json.loads(raw)
            except ValueError:
                return error.code, raw.decode(errors="replace")

    def expect(self, status, method, path, token, body=None, tenant=TENANT, what=""):
        got, answer = self.call(method, path, token, body, tenant)
        assert got == status, f"{what}: expected {status}, got {got}: {answer}"
        return answer

    def close(self):
        if self.server:
            self.server.terminate()
            try:
                self.server.wait(20)
            except subprocess.TimeoutExpired:
                self.server.kill()
            if self.failed:
                print((self.directory / "server.log").read_text()[-4000:], file=sys.stderr)
        for container in self.containers:
            subprocess.run(["docker", "rm", "-f", container], capture_output=True)
        self.issuer.shutdown()

    failed = False


def token_of(link):
    return link.rsplit("token=", 1)[1]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--server", default="target/debug/runtara-server")
    parser.add_argument("--components", default=os.environ.get("RUNTARA_AGENT_COMPONENTS_DIR",
                                                               "target/wasm32-wasip2/release"))
    run = Run(parser.parse_args())
    try:
        run.start()
        issuer = run.issuer

        print("1. The first owner arrives through `runtara-server invite`...")
        owner = issuer.token("owner-1", "owner@acme.test")
        run.expect(403, "GET", "/workflows", owner, what="a signed-in user who is not a member yet")
        printed = run.cli("invite", "--tenant", TENANT, "--email", "Owner@Acme.test")
        link = next(line.split(": ", 1)[1] for line in printed.splitlines() if "Accept link" in line)
        assert link.startswith(run.ui + "/invitations/accept?tenant=acme&token="), link
        accepted = run.expect(200, "POST", "/invitations/accept", owner, {"token": token_of(link)}, what="accept")
        assert accepted == {"tenant": TENANT, "role": "owner"}, accepted
        me = run.expect(200, "GET", "/me", owner, what="the owner's /me")
        assert me["role"] == "owner" and "user_management:access" in me["permissions"], me
        run.expect(200, "GET", "/workflows", owner, what="the owner, now a member")
        print("   refused until accepted; then owner ✓")

        print("2. Invitations are accepted by the email they were sent to, once...")
        made = run.expect(201, "POST", "/people/invitations", owner,
                          {"emails": ["bob@acme.test", "owner@acme.test", "nope"], "role": "member"}, what="invite")
        reasons = sorted((s["email"], s["reason"]) for s in made["skipped"])
        assert reasons == [("nope", "invalid"), ("owner@acme.test", "member")], reasons
        bob_link = made["invitations"][0]["link"]
        eve = issuer.token("eve-1", "eve@acme.test")
        run.expect(403, "POST", "/invitations/accept", eve, {"token": token_of(bob_link)}, what="another email")
        bob_unverified = issuer.token("bob-1", "bob@acme.test", verified=False)
        run.expect(403, "POST", "/invitations/accept", bob_unverified, {"token": token_of(bob_link)},
                   what="an unverified email")
        bob = issuer.token("bob-1", "bob@acme.test")
        run.expect(200, "POST", "/invitations/accept", bob, {"token": token_of(bob_link)}, what="bob accepts")
        again = run.expect(200, "POST", "/invitations/accept", bob, {"token": token_of(bob_link)},
                           what="bob reopens his link")
        assert again["role"] == "member", again
        run.expect(409, "POST", "/invitations/accept", eve, {"token": token_of(bob_link)}, what="accepted again")
        people = run.expect(200, "GET", "/people", owner, what="people")
        assert sorted(m["email"] for m in people["members"]) == ["bob@acme.test", "owner@acme.test"], people
        print("   another email: 403; unverified: 403; accepted once, reopened by its invitee ✓")

        print("3. Roles are enforced on the next request...")
        run.expect(200, "POST", "/workflows/create", bob, {"name": "Bob's", "description": "x"}, what="a member writes")
        run.expect(204, "PATCH", "/people/bob-1", owner, {"role": "viewer"}, what="make bob a viewer")
        run.expect(403, "POST", "/workflows/create", bob, {"name": "Again", "description": "x"}, what="a viewer writes")
        run.expect(403, "POST", "/people/invitations", bob, {"emails": ["x@acme.test"]}, what="a viewer invites")
        run.expect(204, "PATCH", "/people/bob-1", owner, {"role": "admin"}, what="make bob an admin")
        run.expect(403, "PATCH", "/people/owner-1", bob, {"role": "member"}, what="an admin demotes the owner")
        run.expect(409, "DELETE", "/people/owner-1", owner, what="the last owner leaves")
        print("   viewer refused writes; admin cannot touch the owner; the last owner stays ✓")

        print("4. A removed member is refused, and so is their key...")
        key = run.expect(201, "POST", "/api-keys", bob, {"name": "bob's key"}, what="bob's key")
        secret = key.get("key") or key.get("data", {}).get("key")
        assert secret, key
        run.expect(200, "GET", "/workflows", secret, what="bob's key")
        run.expect(204, "DELETE", "/people/bob-1", owner, what="remove bob")
        run.expect(403, "GET", "/workflows", bob, what="bob, removed")
        got, _ = run.call("GET", "/workflows", secret)
        assert got in (401, 403), f"bob's key after his removal: {got}"
        print("   removed: refused, token and key ✓")

        print("5. A caller's tenants are their memberships...")
        run.expect(200, "PATCH", "/workspace", owner, {"name": "Acme Corp"}, what="name the workspace")
        mine = run.expect(200, "GET", "/me/tenants", owner, tenant=None, what="my tenants")
        assert mine == {"tenants": [{"id": TENANT, "name": "Acme Corp", "role": "owner"}]}, mine
        assert run.expect(200, "GET", "/me/tenants", eve, tenant=None, what="a stranger's tenants") == {"tenants": []}
        print("   listed by name; a stranger has none ✓")

        print("SUCCESS: users, tenants and roles are runtara's own")
    except BaseException:
        run.failed = True
        raise
    finally:
        run.close()


if __name__ == "__main__":
    main()
