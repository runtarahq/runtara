import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiRequestError, core, onboarding } from '#lib/api/client.js';
import { app, hasTree, loadApp, spaceTree } from './app.svelte';

describe('app.svelte loadApp headless 404 fallback', () => {
	afterEach(() => {
		vi.restoreAllMocks();
		app.workspace = null;
		app.setup = null;
		app.error = null;
		app.headless = false;
	});

	it('falls back to minimal defaults on 404 when allowHeadlessFallback is true', async () => {
		vi.spyOn(core, 'workspace').mockRejectedValue(
			new ApiRequestError(404, 'not_found', 'Not found')
		);
		vi.spyOn(onboarding, 'setup').mockRejectedValue(
			new ApiRequestError(404, 'not_found', 'Not found')
		);
		vi.spyOn(core, 'spaces').mockRejectedValue(new ApiRequestError(404, 'not_found', 'Not found'));

		await loadApp({ allowHeadlessFallback: true });

		expect(app.error).toBeNull();
		expect(app.headless).toBe(true);
		expect(app.workspace?.topSpaceId).toBe('sp_top');
		expect(app.setup?.finished).toBe(true);
		expect(hasTree()).toBe(true);
		expect(spaceTree().top.id).toBe('sp_top');
	});

	it('sets app.error on 500 even when allowHeadlessFallback is true', async () => {
		vi.spyOn(core, 'workspace').mockRejectedValue(
			new ApiRequestError(500, 'internal', 'Server error')
		);
		vi.spyOn(onboarding, 'setup').mockRejectedValue(
			new ApiRequestError(404, 'not_found', 'Not found')
		);

		await loadApp({ allowHeadlessFallback: true });

		expect(app.error).toBe('Runtara cannot be reached right now.');
	});

	it('sets app.error on 404 when allowHeadlessFallback is false (mock mode)', async () => {
		vi.spyOn(core, 'workspace').mockRejectedValue(
			new ApiRequestError(404, 'not_found', 'Not found')
		);
		vi.spyOn(onboarding, 'setup').mockRejectedValue(
			new ApiRequestError(404, 'not_found', 'Not found')
		);

		await loadApp({ allowHeadlessFallback: false });

		expect(app.error).toBe('Runtara cannot be reached right now.');
	});
});
