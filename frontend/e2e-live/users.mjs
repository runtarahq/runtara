#!/usr/bin/env node
// The console against a real runtara server and an OIDC issuer: users, workspaces and
// roles are the server's (runtara docs/users.md). Not part of `npm test`: it needs Docker,
// a built server and its agent components.
//
//   RUNTARA_DIR=../runtara node e2e-live/users.mjs
//
// RUNTARA_DIR defaults to ../runtara; the server is $RUNTARA_DIR/target/debug/runtara-server
// (RUNTARA_SERVER overrides) and the components $RUNTARA_DIR/target/wasm32-wasip2/release
// (RUNTARA_AGENT_COMPONENTS_DIR overrides). The console is built here with `vite build`.
//
//   1. An owner seated by `runtara-server invite` opens the link: signs in at the issuer,
//      accepts, and lands in the workspace.
//   2. The owner invites Bob on Your team; Bob opens the link in his own browser and lands
//      in the workspace as a member.
//   3. Made a viewer by the owner, Bob can no longer make a workflow.
//   4. Removed by the owner, Bob has no workspace here.
//   5. A link opened by someone else says why it can't be used.

import { execFileSync, spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { createSign, generateKeyPairSync, randomBytes } from 'node:crypto';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from '@playwright/test';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const runtara = path.resolve(root, process.env.RUNTARA_DIR ?? '../runtara');
const serverBin = process.env.RUNTARA_SERVER ?? path.join(runtara, 'target/debug/runtara-server');
const components =
	process.env.RUNTARA_AGENT_COMPONENTS_DIR ?? path.join(runtara, 'target/wasm32-wasip2/release');
const TENANT = 'acme';
const work = mkdtempSync(path.join(tmpdir(), 'runtara-live-users-'));
const cleanups = [];
const logged = [];
const sh = (cmd, args) => execFileSync(cmd, args, { encoding: 'utf8' }).trim();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const b64 = (buf) => Buffer.from(buf).toString('base64url');

async function eventually(check, seconds = 60) {
	const until = Date.now() + seconds * 1000;
	for (;;) {
		try {
			if (await check()) return;
		} catch {
			// not yet
		}
		if (Date.now() > until) throw new Error('timed out waiting');
		await sleep(500);
	}
}

function freePort() {
	return new Promise((resolve) => {
		const s = createServer().listen(0, '127.0.0.1', () => {
			const { port } = s.address();
			s.close(() => resolve(port));
		});
	});
}

function container(image, port, ...args) {
	const name = `runtara-live-${randomBytes(4).toString('hex')}`;
	sh('docker', ['run', '-d', '--rm', '--name', name, '-p', `127.0.0.1::${port}`, ...args, image]);
	cleanups.push(() => sh('docker', ['rm', '-f', name]));
	return {
		name,
		port: sh('docker', ['port', name, String(port)])
			.split(':')
			.pop()
	};
}

// ---- The issuer: discovery, a JWKS, a login that signs in whoever `as` named, tokens,
// refresh, userinfo and logout. Every response allows any origin (the console calls it).
function startIssuer(port) {
	const { privateKey, publicKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
	const url = `http://127.0.0.1:${port}`;
	const people = new Map();
	const codes = new Map();
	let current = null;
	const sign = (claims) => {
		const head = b64(JSON.stringify({ alg: 'RS256', kid: 'live', typ: 'JWT' }));
		const body = b64(JSON.stringify(claims));
		const s = createSign('RSA-SHA256').update(`${head}.${body}`).sign(privateKey);
		return `${head}.${body}.${b64(s)}`;
	};
	const tokens = (sub, clientId, nonce) => {
		const now = Math.floor(Date.now() / 1000);
		const base = { iss: url, sub, iat: now, exp: now + 3600 };
		return {
			access_token: sign({ ...base, aud: 'live-api' }),
			id_token: sign({ ...base, aud: clientId, nonce, ...people.get(sub) }),
			refresh_token: `${sub}::${clientId}`,
			token_type: 'Bearer',
			expires_in: 3600,
			scope: 'openid email profile offline_access'
		};
	};
	const server = createServer(async (req, res) => {
		const u = new URL(req.url, url);
		const send = (status, body, headers = {}) => {
			res.writeHead(status, {
				'Access-Control-Allow-Origin': '*',
				'Access-Control-Allow-Headers': 'Authorization, Content-Type',
				'Access-Control-Allow-Methods': 'GET, POST, OPTIONS',
				...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
				...headers
			});
			res.end(body === undefined ? undefined : JSON.stringify(body));
		};
		const form = async () => {
			let raw = '';
			for await (const chunk of req) raw += chunk;
			return new URLSearchParams(raw);
		};
		if (req.method === 'OPTIONS') return send(204);
		if (u.pathname === '/.well-known/openid-configuration')
			return send(200, {
				issuer: url,
				authorization_endpoint: `${url}/authorize`,
				token_endpoint: `${url}/token`,
				userinfo_endpoint: `${url}/userinfo`,
				jwks_uri: `${url}/jwks`,
				end_session_endpoint: `${url}/logout`,
				response_types_supported: ['code'],
				subject_types_supported: ['public'],
				id_token_signing_alg_values_supported: ['RS256']
			});
		if (u.pathname === '/jwks') {
			const jwk = publicKey.export({ format: 'jwk' });
			return send(200, { keys: [{ ...jwk, kid: 'live', use: 'sig', alg: 'RS256' }] });
		}
		if (u.pathname === '/authorize' && u.searchParams.get('prompt') === 'none') {
			// As a provider with no session answers a silent sign-in.
			const back = new URL(u.searchParams.get('redirect_uri'));
			back.searchParams.set('error', 'login_required');
			back.searchParams.set('state', u.searchParams.get('state'));
			return send(302, undefined, { Location: back.toString() });
		}
		if (u.pathname === '/authorize') {
			const code = randomBytes(16).toString('hex');
			codes.set(code, {
				sub: current,
				clientId: u.searchParams.get('client_id'),
				nonce: u.searchParams.get('nonce')
			});
			const back = new URL(u.searchParams.get('redirect_uri'));
			back.searchParams.set('code', code);
			back.searchParams.set('state', u.searchParams.get('state'));
			return send(302, undefined, { Location: back.toString() });
		}
		if (u.pathname === '/token' && req.method === 'POST') {
			const f = await form();
			if (f.get('grant_type') === 'refresh_token') {
				const [sub, clientId] = f.get('refresh_token').split('::');
				return send(200, tokens(sub, clientId));
			}
			const c = codes.get(f.get('code'));
			codes.delete(f.get('code'));
			if (!c) return send(400, { error: 'invalid_grant' });
			return send(200, tokens(c.sub, c.clientId, c.nonce));
		}
		if (u.pathname === '/userinfo') {
			const token = (req.headers.authorization ?? '').replace(/^Bearer /, '');
			try {
				const sub = JSON.parse(Buffer.from(token.split('.')[1], 'base64url')).sub;
				return send(200, { sub, ...people.get(sub) });
			} catch {
				return send(401, { error: 'invalid_token' });
			}
		}
		if (u.pathname === '/logout')
			return send(302, undefined, {
				Location: u.searchParams.get('post_logout_redirect_uri') ?? '/'
			});
		return send(404, {});
	});
	server.listen(port, '127.0.0.1');
	cleanups.push(() => server.close());
	return {
		url,
		/** Who the next login signs in. */
		as(sub, email) {
			people.set(sub, { email, email_verified: true, name: sub[0].toUpperCase() + sub.slice(1) });
			current = sub;
		},
		token: (sub) => tokens(sub, 'live-console').access_token
	};
}

function startProcess(cmd, args, opts, log) {
	const child = spawn(cmd, args, { ...opts, stdio: ['ignore', 'pipe', 'pipe'] });
	const out = [];
	child.stdout.on('data', (d) => out.push(d));
	child.stderr.on('data', (d) => out.push(d));
	cleanups.push(() => child.kill('SIGTERM'));
	child.tail = () => Buffer.concat(out).toString().slice(-4000);
	child.label = log;
	logged.push(child);
	return child;
}

async function main() {
	// Databases: the server connects as a plain role, so row-level security binds it.
	const pg = container('pgvector/pgvector:pg16', 5432, '-e', 'POSTGRES_HOST_AUTH_METHOD=trust');
	const valkey = container('valkey/valkey:8-alpine', 6379);
	const psql = (db, sql) =>
		sh('docker', [
			'exec',
			pg.name,
			'psql',
			'-h',
			'127.0.0.1',
			'-U',
			'postgres',
			'-d',
			db,
			'-qAtc',
			sql
		]);
	await eventually(() => {
		psql('postgres', 'SELECT 1');
		return true;
	});
	for (const ext of ['uuid-ossp', 'vector', 'fuzzystrmatch', 'pg_trgm'])
		psql('template1', `CREATE EXTENSION IF NOT EXISTS "${ext}"`);
	psql('postgres', 'CREATE ROLE runtara LOGIN NOSUPERUSER NOBYPASSRLS CREATEDB');
	for (const db of ['server', 'runtime']) psql('postgres', `CREATE DATABASE ${db} OWNER runtara`);

	const issuer = startIssuer(await freePort());
	const consolePort = await freePort();
	const consoleUrl = `http://127.0.0.1:${consolePort}`;
	const serverPort = await freePort();
	const api = `http://127.0.0.1:${serverPort}`;
	const env = {
		PATH: process.env.PATH,
		HOME: process.env.HOME,
		RUNTARA_CONNECTIONS_ENCRYPTION_KEY: randomBytes(32).toString('base64'),
		RUNTARA_SERVER_DATABASE_URL: `postgresql://runtara@127.0.0.1:${pg.port}/server`,
		RUNTARA_DATABASE_URL: `postgresql://runtara@127.0.0.1:${pg.port}/runtime`,
		VALKEY_HOST: '127.0.0.1',
		VALKEY_PORT: valkey.port,
		AUTH_PROVIDER: 'oidc',
		TENANT_ID: TENANT,
		OAUTH2_ISSUER: issuer.url,
		OAUTH2_JWKS_URI: `${issuer.url}/jwks`,
		OAUTH2_AUDIENCE: 'live-api',
		RUNTARA_UI_PUBLIC_URL: consoleUrl,
		CORS_ALLOWED_ORIGINS: consoleUrl,
		SERVER_HOST: '127.0.0.1',
		SERVER_PORT: String(serverPort),
		RUNTARA_CORE_HTTP_PORT: String(await freePort()),
		RUNTARA_EMBEDDED: 'true',
		RUNTARA_AGENT_COMPONENTS_DIR: components,
		DATA_DIR: path.join(work, 'data'),
		OTEL_SDK_DISABLED: 'true',
		RUST_LOG: 'warn'
	};
	writeFileSync(path.join(work, '.env'), '');
	const server = startProcess(serverBin, [], { cwd: work, env }, 'server');
	await eventually(async () => (await fetch(`${api}/health`)).ok, 180);

	// The console, built for this server and issuer.
	console.log('Building the console...');
	execFileSync('npx', ['vite', 'build'], {
		cwd: root,
		stdio: 'ignore',
		env: process.env
	});
	writeFileSync(
		path.join(root, 'dist/config.js'),
		`window.__RUNTARA_CONFIG__ = ${JSON.stringify({
			authMode: 'oidc',
			oidcAuthority: issuer.url,
			oidcClientId: 'live-console',
			oidcAudience: 'live-api',
			apiBaseUrl: api
		})};`
	);
	startProcess(
		'npx',
		['vite', 'preview', '--host', '127.0.0.1', '--port', String(consolePort), '--strictPort'],
		{ cwd: root, env: process.env },
		'console'
	);
	await eventually(async () => (await fetch(consoleUrl)).ok, 60);

	const call = async (method, p, token, body) => {
		const r = await fetch(`${api}/api/runtime/${TENANT}${p}`, {
			method,
			headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
			body: body === undefined ? undefined : JSON.stringify(body)
		});
		return { status: r.status, body: await r.json().catch(() => null) };
	};
	const browser = await chromium.launch();
	// Each load of the console reads its settings once: a console that starts again and again
	// (a silent sign-in landing on the console in its frame) shows here.
	let consoleLoads = 0;
	const counted = async () => {
		const context = await browser.newContext();
		context.on('request', (r) => {
			if (r.url().endsWith('/config.js')) consoleLoads += 1;
		});
		return context;
	};
	cleanups.push(() => browser.close());

	console.log('1. The first owner opens the link printed by `runtara-server invite`...');
	const printed = execFileSync(
		serverBin,
		['invite', '--tenant', TENANT, '--email', 'owner@acme.test'],
		{
			cwd: work,
			env,
			encoding: 'utf8'
		}
	);
	const ownerLink = printed.match(/Accept link \(shown once\): (\S+)/)[1];
	issuer.as('owner', 'owner@acme.test');
	const owner = await (await counted()).newPage();
	const opened = await owner.goto(ownerLink);
	if (opened?.status() !== 200) throw new Error(`the invitation link answered ${opened?.status()}`);
	await owner.getByRole('heading').first().waitFor();
	await eventually(() => owner.url().startsWith(`${consoleUrl}/welcome`), 30);
	const ownerToken = issuer.token('owner');
	if ((await call('GET', '/me', ownerToken)).body?.role !== 'owner') throw new Error('not owner');
	// Setup is not what this checks: finish it, so the workspace opens.
	await fetch(`${api}/api/onboarding/${TENANT}/setup/finish`, {
		method: 'POST',
		headers: { Authorization: `Bearer ${ownerToken}` }
	});
	console.log('   signed in, accepted, and in the workspace as owner ✓');

	console.log('2. The owner invites Bob; Bob opens the link...');
	await owner.goto(`${consoleUrl}/settings/members`);
	await owner.getByTestId('invite-emails').fill('bob@acme.test');
	const [made] = await Promise.all([
		owner.waitForResponse(
			(r) => r.url().endsWith('/people/invitations') && r.request().method() === 'POST'
		),
		owner.getByTestId('send-invites').click()
	]);
	const bobLink = (await made.json()).invitations[0].link;
	await owner.getByTestId('copy-invite-link').waitFor();
	issuer.as('bob', 'bob@acme.test');
	const bob = await (await counted()).newPage();
	await bob.goto(bobLink);
	await bob.getByTestId('new-workflow').waitFor({ timeout: 30_000 });
	console.log('   Bob is in the workspace, and may make a workflow ✓');

	console.log('3. Made a viewer, Bob can no longer make a workflow...');
	await owner.reload();
	const bobRow = owner.getByTestId('member').filter({ hasText: 'bob@acme.test' });
	await Promise.all([
		owner.waitForResponse(
			(r) => /\/people\/bob$/.test(r.url()) && r.request().method() === 'PATCH'
		),
		bobRow.getByTestId('member-role').selectOption('viewer')
	]);
	await bob.reload();
	await bob.getByTestId('workspace-overview').or(bob.locator('main')).first().waitFor();
	await eventually(async () => (await bob.getByTestId('new-workflow').count()) === 0, 20);
	console.log('   viewer: no New workflow ✓');

	console.log('4. Removed, Bob has no workspace here...');
	await Promise.all([
		owner.waitForResponse(
			(r) => /\/people\/bob$/.test(r.url()) && r.request().method() === 'DELETE'
		),
		bobRow.getByTestId('remove-member').click()
	]);
	await bob.reload();
	await bob.getByText("You don't have a workspace here.").waitFor({ timeout: 30_000 });
	console.log('   the session gate says so ✓');

	console.log('5. A link opened by someone else says why it cannot be used...');
	await owner.goto(`${consoleUrl}/settings/members`);
	await owner.getByTestId('invite-emails').fill('cy@acme.test');
	const [cyMade] = await Promise.all([
		owner.waitForResponse(
			(r) => r.url().endsWith('/people/invitations') && r.request().method() === 'POST'
		),
		owner.getByTestId('send-invites').click()
	]);
	issuer.as('eve', 'eve@acme.test');
	const eve = await (await counted()).newPage();
	await eve.goto((await cyMade.json()).invitations[0].link);
	await eve.getByTestId('invitation-error').waitFor({ timeout: 30_000 });
	const why = await eve.getByTestId('invitation-error').textContent();
	if (!why.includes('another email')) throw new Error(`unexpected: ${why}`);
	console.log('   "sent to another email" ✓');

	if (consoleLoads > 40)
		throw new Error(`the console loaded ${consoleLoads} times: it restarts in a loop`);
	console.log(`   the console loaded ${consoleLoads} times over the whole run ✓`);
	console.log('SUCCESS: the console signs in with an OIDC issuer, and runtara keeps who belongs');
}

let failed = false;
try {
	await main();
} catch (error) {
	failed = true;
	console.error(error);
	for (const child of logged) console.error(`--- ${child.label} (tail)\n${child.tail()}`);
} finally {
	for (const clean of cleanups.reverse()) {
		try {
			await clean();
		} catch {
			// best effort
		}
	}
	process.exit(failed ? 1 : 0);
}
