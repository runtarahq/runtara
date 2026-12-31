// Prints the CSP hash source of each inline <script> in an index.html, one
// per line: what the console image's script-src allows besides 'self'.
//
//   node docker/inline-script-hashes.mjs dist/index.html
//
// The build moves SvelteKit's bootstrap into a file (vite.config.ts,
// externalizeBootScript), so index.html has none and this prints nothing;
// config.js is a file, so 'self' covers it. Any inline script that appears
// gets its hash into the policy here.

import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';

const file = process.argv[2];
if (!file) {
	console.error('usage: inline-script-hashes.mjs INDEX_HTML');
	process.exit(2);
}
const html = readFileSync(file, 'utf8');
const hashes = [...html.matchAll(/<script(?![^>]*\ssrc=)[^>]*>([\s\S]*?)<\/script>/g)].map(
	(match) => `'sha256-${createHash('sha256').update(match[1]).digest('base64')}'`
);
if (hashes.length) console.log(hashes.join('\n'));
