import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

// The console image renders config.js and its security headers at start
// (docker/render-config.sh); these run the script as the image does.
const SCRIPT = path.join(process.cwd(), 'docker/render-config.sh');

function render(env: Record<string, string>) {
	const dir = mkdtempSync(path.join(tmpdir(), 'runtara-ui-'));
	const hashes = path.join(dir, 'inline-script-hashes');
	writeFileSync(hashes, '');
	const run = spawnSync('sh', [SCRIPT], {
		env: {
			PATH: process.env.PATH ?? '',
			RUNTARA_UI_RUNTIME_DIR: dir,
			RUNTARA_UI_SCRIPT_HASHES: hashes,
			...env
		},
		encoding: 'utf8'
	});
	const read = (f: string) => readFileSync(path.join(dir, f), 'utf8');
	return { status: run.status, stderr: run.stderr, read };
}

function directives(conf: string): Map<string, string[]> {
	const csp = conf.match(/add_header Content-Security-Policy "([^"]+)" always;/)?.[1] ?? '';
	return new Map(
		csp
			.split(';')
			.map((p) => p.trim().split(/\s+/))
			.filter((p) => p[0])
			.map(([name, ...values]) => [name, values])
	);
}

describe('docker/render-config.sh', () => {
	it('writes config.js and a policy naming the API and the IdP', () => {
		const r = render({
			RUNTARA_UI_AUTH_MODE: 'oidc',
			RUNTARA_UI_OIDC_AUTHORITY: 'https://auth.example.com/tenant',
			RUNTARA_UI_OIDC_CLIENT_ID: 'console',
			RUNTARA_UI_API_BASE_URL: 'https://api.example.com/',
			RUNTARA_UI_HEADLESS: 'true'
		});
		expect(r.status).toBe(0);
		expect(r.read('config.js')).toContain(
			'"authMode":"oidc","apiBaseUrl":"https://api.example.com/"'
		);
		expect(r.read('config.js')).toContain('"headless":"true"');

		const csp = directives(r.read('security-headers.conf'));
		expect(csp.get('default-src')).toEqual(["'self'"]);
		expect(csp.get('script-src')).toEqual(["'self'", "'wasm-unsafe-eval'"]);
		expect(csp.get('connect-src')).toEqual([
			"'self'",
			'https://api.example.com',
			'https://auth.example.com'
		]);
		// Silent sign-in renews the session in a hidden frame on the IdP.
		expect(csp.get('frame-src')).toEqual(["'self'", 'https://auth.example.com']);
		expect(csp.get('frame-ancestors')).toEqual(["'none'"]);
		expect(csp.get('object-src')).toEqual(["'none'"]);
	});

	it('lets the console frame silent-callback.html, and nothing frame anything else', () => {
		const r = render({
			RUNTARA_UI_AUTH_MODE: 'oidc',
			RUNTARA_UI_OIDC_AUTHORITY: 'https://auth.example.com/tenant',
			RUNTARA_UI_OIDC_CLIENT_ID: 'console',
			RUNTARA_UI_API_BASE_URL: 'https://api.example.com/'
		});
		expect(r.status).toBe(0);
		const page = directives(r.read('security-headers.conf'));
		const callback = directives(r.read('silent-callback-headers.conf'));
		// Silent sign-in's answer lands there in the console's own hidden frame.
		expect(callback.get('frame-ancestors')).toEqual(["'self'"]);
		expect(page.get('frame-ancestors')).toEqual(["'none'"]);
		// Otherwise the same policy.
		callback.delete('frame-ancestors');
		page.delete('frame-ancestors');
		expect(callback).toEqual(page);
	});

	it('refuses oidc without an authority', () => {
		const r = render({ RUNTARA_UI_AUTH_MODE: 'oidc' });
		expect(r.status).not.toBe(0);
		expect(r.stderr).toContain('needs RUNTARA_UI_OIDC_AUTHORITY');
	});

	it('includes RUNTARA_UI_BLOB_PREVIEW_ORIGIN in config.js and frame-src CSP', () => {
		const r = render({
			RUNTARA_UI_AUTH_MODE: 'local',
			RUNTARA_UI_API_BASE_URL: 'https://api.example.com/',
			RUNTARA_UI_BLOB_PREVIEW_ORIGIN: 'https://blobs.example.com/'
		});
		expect(r.status).toBe(0);
		expect(r.read('config.js')).toContain('"blobPreviewOrigin":"https://blobs.example.com/"');
		const csp = directives(r.read('security-headers.conf'));
		expect(csp.get('frame-src')).toEqual(["'self'", 'https://blobs.example.com']);
	});

	it('includes RUNTARA_UI_LOGOUT_URL in config.js for trust_proxy deployments', () => {
		const r = render({
			RUNTARA_UI_AUTH_MODE: 'trust_proxy',
			RUNTARA_UI_LOGOUT_URL: '/?gcp-iap-mode=CLEAR_LOGIN_COOKIE'
		});
		expect(r.status).toBe(0);
		expect(r.read('config.js')).toContain(
			'"authMode":"trust_proxy","logoutUrl":"/?gcp-iap-mode=CLEAR_LOGIN_COOKIE"'
		);
	});
});

describe('static/_headers', () => {
	// Cloudflare merges every rule a path matches: silent-callback.html's rule
	// removes the framing headers of the rule for every path before its own.
	const rules = new Map<string, string[]>();
	let current = '';
	const headers = readFileSync(path.join(process.cwd(), 'static/_headers'), 'utf8');
	for (const line of headers.split('\n')) {
		if (!line.trim() || line.startsWith('#')) continue;
		if (!line.startsWith(' ')) rules.set((current = line.trim()), []);
		else rules.get(current)?.push(line.trim());
	}

	it('lets the console frame silent-callback.html, and nothing frame anything else', () => {
		const all = rules.get('/*') ?? [];
		expect(all).toContain('X-Frame-Options: DENY');
		expect(all.find((h) => h.startsWith('Content-Security-Policy:'))).toContain(
			"frame-ancestors 'none'"
		);
		expect(all.find((h) => h.startsWith('Content-Security-Policy:'))).toContain(
			"worker-src 'self' blob:"
		);

		const callback = rules.get('/silent-callback.html') ?? [];
		expect(callback.slice(0, 2)).toEqual(['! Content-Security-Policy', '! X-Frame-Options']);
		expect(callback).toContain('X-Frame-Options: SAMEORIGIN');
		const csp = callback.find((h) => h.startsWith('Content-Security-Policy:')) ?? '';
		expect(csp).toContain("frame-ancestors 'self'");
		// Otherwise the same policy as every other path.
		expect(csp.replace("frame-ancestors 'self'", "frame-ancestors 'none'")).toBe(
			all.find((h) => h.startsWith('Content-Security-Policy:'))
		);
	});
});
