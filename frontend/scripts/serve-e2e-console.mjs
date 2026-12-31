#!/usr/bin/env node
// Static console server for Playwright E2E tests.
//
// Serves the production static SPA (`dist/`) with SPA fallback and dynamically
// generates `/config.js` pointing at the containerized `runtara-server` API.
import { createServer } from 'node:http';
import { existsSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const distDir = path.join(root, 'dist');
const host = process.env.E2E_FRONTEND_HOST ?? '127.0.0.1';
const port = Number(process.env.E2E_FRONTEND_PORT ?? 14173);
const apiPort = process.env.RUNTARA_API_PORT ?? '17001';
const apiBaseUrl = (process.env.RUNTARA_UI_API_BASE_URL ?? `http://127.0.0.1:${apiPort}`).replace(
	/\/$/,
	''
);
const tenantId = process.env.RUNTARA_E2E_TENANT_ID ?? 'e2e';
const version = process.env.RUNTARA_UI_VERSION ?? 'dev';

if (!existsSync(path.join(distDir, 'index.html'))) {
	console.error(`dist/index.html not found in ${distDir}. Run \`npm run build\` first.`);
	process.exit(1);
}

const MIME = {
	'.html': 'text/html; charset=utf-8',
	'.js': 'application/javascript; charset=utf-8',
	'.mjs': 'application/javascript; charset=utf-8',
	'.css': 'text/css; charset=utf-8',
	'.json': 'application/json; charset=utf-8',
	'.wasm': 'application/wasm',
	'.svg': 'image/svg+xml',
	'.png': 'image/png',
	'.jpg': 'image/jpeg',
	'.ico': 'image/x-icon',
	'.woff': 'font/woff',
	'.woff2': 'font/woff2',
	'.txt': 'text/plain; charset=utf-8'
};

const configJs = `window.__RUNTARA_CONFIG__ = Object.assign(${JSON.stringify({
	hosting: 'static',
	authMode: 'local',
	apiBaseUrl,
	tenantId,
	stripOrgId: 'true',
	version
})}, window.__RUNTARA_CONFIG__ || {});\n`;

// Serve index.html dynamically so rebuilding `dist/` while reusing the server works cleanly.

const server = createServer((req, res) => {
	const pathname = decodeURIComponent((req.url ?? '/').split('?')[0]);

	if (pathname === '/healthz') {
		res.writeHead(200, { 'Content-Type': 'text/plain; charset=utf-8' });
		res.end('ok\n');
		return;
	}

	if (pathname === '/config.js') {
		res.writeHead(200, {
			'Content-Type': 'application/javascript; charset=utf-8',
			'Cache-Control': 'no-store'
		});
		res.end(configJs);
		return;
	}

	const candidate = path.resolve(distDir, pathname.replace(/^\/+/, ''));
	if (candidate.startsWith(distDir) && existsSync(candidate) && statSync(candidate).isFile()) {
		const ext = path.extname(candidate).toLowerCase();
		res.writeHead(200, { 'Content-Type': MIME[ext] ?? 'application/octet-stream' });
		res.end(readFileSync(candidate));
		return;
	}

	// Missing static assets or API paths should return 404 (matching nginx config).
	if (pathname.startsWith('/_app/') || pathname.startsWith('/api/')) {
		res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
		res.end('Not found\n');
		return;
	}

	res.writeHead(200, {
		'Content-Type': 'text/html; charset=utf-8',
		'Cache-Control': 'no-store'
	});
	res.end(readFileSync(path.join(distDir, 'index.html')));
});

server.listen(port, host, () => {
	console.log(`e2e console listening on http://${host}:${port} -> API ${apiBaseUrl}`);
});

for (const sig of ['SIGINT', 'SIGTERM']) {
	process.on(sig, () => {
		server.close(() => process.exit(0));
	});
}
