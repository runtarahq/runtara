import { startAuth } from '#lib/app/auth.js';
import { resolveConfig } from '#lib/app/config.js';
import { session, startSession } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';

/**
 * Runs before the app starts: signing in (13, Part 0), then the session:
 * server health and which workspace. The live client is installed here and
 * starts once the workspace is known.
 */
export async function init() {
	const config = resolveConfig(window.__RUNTARA_CONFIG__ ?? {}, import.meta.env);
	let auth;
	try {
		auth = await startAuth(config);
	} catch (err) {
		console.error('[runtara]', err);
		const configured =
			config.authMode !== 'oidc' || Boolean(config.oidc.authority && config.oidc.clientId);
		if (configured) {
			session.authError = err instanceof Error ? err.message : 'Sign-in could not be completed.';
			session.phase = 'auth-failed';
		} else {
			session.phase = 'misconfigured';
		}
		return;
	}
	if (!auth) return new Promise<void>(() => {}); // on the way to the sign-in page
	installLiveClient(createLiveClient());
	await startSession(auth, config);
}
