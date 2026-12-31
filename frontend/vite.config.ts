import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import tailwindcss from '@tailwindcss/vite';
import { defineConfig } from 'vitest/config';
import type { Plugin } from 'vite';
import { playwright } from '@vitest/browser-playwright';
import adapter from '@sveltejs/adapter-static';
import type { Adapter } from '@sveltejs/kit';
import { sveltekit } from '@sveltejs/kit/vite';

/**
 * Externalizes SvelteKit's inline bootstrap <script> in dist/index.html into
 * dist/_app/immutable/boot.<hash>.js so strict `script-src 'self' 'wasm-unsafe-eval'`
 * CSP headers work without `'unsafe-inline'`.
 */
function externalizeBootScript(base: Adapter): Adapter {
	return {
		...base,
		async adapt(builder) {
			await base.adapt(builder);
			const outDir = 'dist';
			const indexPath = path.join(outDir, 'index.html');
			const html = readFileSync(indexPath, 'utf8');
			const match = html.match(/<script>([\s\S]*?)<\/script>/);
			if (!match) {
				throw new Error(
					'externalizeBootScript: expected inline SvelteKit bootstrap <script> in dist/index.html'
				);
			}
			const code = match[1].trim();
			const hash = createHash('sha256').update(code).digest('hex').slice(0, 8);
			const immutableDir = path.join(outDir, builder.config.appDir, 'immutable');
			mkdirSync(immutableDir, { recursive: true });
			const bootFile = `boot.${hash}.js`;
			writeFileSync(path.join(immutableDir, bootFile), code, 'utf8');
			const bootSrc = `/${builder.config.appDir}/immutable/${bootFile}`;
			const nextHtml = html.replace(match[0], `<script src="${bootSrc}"></script>`);
			if (/<script(?![^>]*\bsrc=)[^>]*>/i.test(nextHtml)) {
				throw new Error('externalizeBootScript: inline <script> still remains in dist/index.html');
			}
			writeFileSync(indexPath, nextHtml, 'utf8');
		}
	};
}

// `npm run dev`: the dev server forwards the API to a real runtara-server (disabled in Vitest).
const liveTarget = process.env.VITEST
	? null
	: (process.env.RUNTARA_API_PROXY ?? 'http://127.0.0.1:7001');

/**
 * In `vite dev`, serve the real server's config.js (auth mode, headless, ...) in place of
 * static/config.js, so the console behaves as it does when the server hosts it.
 */
export function liveServerConfig(target: string): Plugin {
	return {
		name: 'runtara-live-config',
		configureServer(server) {
			server.middlewares.use('/config.js', (_req, res) => {
				// RUNTARA_DEV_CONFIG (JSON) overrides keys, e.g. {"headless":"false"} to see a
				// headless server's real spaces.
				const override = process.env.RUNTARA_DEV_CONFIG;
				const patch = override
					? `\nObject.assign(window.__RUNTARA_CONFIG__ ??= {}, ${JSON.stringify(JSON.parse(override))});`
					: '';
				const staticConfigPath = path.resolve(
					server.config?.root ?? process.cwd(),
					'static/config.js'
				);
				fetch(`${target}/config.js`)
					.then(async (upstream) => {
						res.setHeader('Content-Type', 'text/javascript');
						if (upstream.ok) {
							res.statusCode = upstream.status;
							res.end((await upstream.text()) + patch);
							return;
						}
						res.statusCode = 200;
						res.end(readFileSync(staticConfigPath, 'utf8') + patch);
					})
					.catch(() => {
						res.statusCode = 502;
						res.end(`// ${target} cannot be reached`);
					});
			});
		}
	};
}

export default defineConfig({
	server: liveTarget
		? {
				proxy: {
					'/api': { target: liveTarget, changeOrigin: true, ws: true },
					'/health': { target: liveTarget, changeOrigin: true }
				}
			}
		: undefined,
	plugins: [
		...(liveTarget ? [liveServerConfig(liveTarget)] : []),
		tailwindcss(),
		sveltekit({
			compilerOptions: {
				// Force runes mode for the project, except for libraries. Can be removed in svelte 6.
				runes: ({ filename }) =>
					filename.split(/[/\\]/).includes('node_modules') ? undefined : true
			},

			// A static SPA: dist/ holds the assets plus index.html as the fallback page,
			// served for every route that is not a file (nginx try_files in Docker,
			// not_found_handling in wrangler.jsonc on Cloudflare). Routes render in the browser
			// (ssr = false in src/routes/+layout.ts).
			adapter: externalizeBootScript(
				adapter({ pages: 'dist', assets: 'dist', fallback: 'index.html' })
			)
		})
	],
	test: {
		expect: { requireAssertions: true },
		projects: [
			{
				extends: './vite.config.ts',
				test: {
					name: 'client',
					browser: {
						enabled: true,
						provider: playwright(),
						instances: [{ browser: 'chromium', headless: true }]
					},
					include: ['src/**/*.svelte.{test,spec}.{js,ts}'],
					exclude: ['src/lib/server/**']
				}
			},

			{
				extends: './vite.config.ts',
				test: {
					name: 'server',
					environment: 'node',
					include: ['src/**/*.{test,spec}.{js,ts}'],
					exclude: ['src/**/*.svelte.{test,spec}.{js,ts}']
				}
			}
		]
	}
});
