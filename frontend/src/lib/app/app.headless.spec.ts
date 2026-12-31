import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiRequestError, core, setApiBase, url } from '#lib/api/client.js';
import type { SpacesResponse, Workspace } from '#lib/api/types.js';
import { app, loadApp, spaceTree } from './app.svelte';

// A server configured headless (no setup); whether it has spaces decides the scope ids.
vi.mock('./session.svelte.js', async (importOriginal) => {
	const original = await importOriginal<typeof import('./session.svelte.js')>();
	return { ...original, sessionConfig: () => ({ headless: true }) };
});

const WORKSPACE: Workspace = {
	tenantId: 'local',
	name: 'Local dev',
	description: '',
	topSpaceId: 'sp_real',
	timeZone: 'UTC',
	host: '',
	me: { id: 'local', name: 'Local', initials: 'L', teamIds: [] }
};
const SPACES: SpacesResponse = {
	spaces: [
		{
			id: 'sp_real',
			name: 'Local dev',
			slug: '',
			parentId: null,
			dimensionId: null,
			path: [],
			icon: null,
			createdAt: '2026-01-01T00:00:00Z'
		}
	],
	dimensions: []
};

describe('loadApp on a headless server', () => {
	afterEach(() => {
		vi.restoreAllMocks();
		app.workspace = null;
		app.setup = null;
		app.headless = false;
	});

	it("uses the server's own spaces when it has them, so lists are scoped by ids it knows", async () => {
		setApiBase('http://x');
		vi.spyOn(core, 'workspace').mockResolvedValue({ data: WORKSPACE, cursor: '' });
		vi.spyOn(core, 'spaces').mockResolvedValue({ data: SPACES, cursor: '' });

		await loadApp();

		expect(app.headless).toBe(true);
		expect(app.setup?.finished).toBe(true);
		expect(spaceTree().top.id).toBe('sp_real');
		expect(app.noSpaces).toBe(false);
		expect(url('/api/runtime/executions', { spaceId: 'sp_real', size: 50 })).toBe(
			'http://x/api/runtime/executions?spaceId=sp_real&size=50'
		);
	});

	it('never sends the made-up top space when the server has no spaces', async () => {
		setApiBase('http://x');
		vi.spyOn(core, 'workspace').mockRejectedValue(new ApiRequestError(404, 'not_found', 'x'));
		vi.spyOn(core, 'spaces').mockRejectedValue(new ApiRequestError(404, 'not_found', 'x'));

		await loadApp();

		const top = spaceTree().top.id;
		expect(top).toBe('sp_top');
		expect(app.noSpaces).toBe(true);
		expect(
			url('/api/runtime/executions', { spaceId: top, cut: 'sp_x', range: 'today', size: 50 })
		).toBe('http://x/api/runtime/executions?range=today&size=50');
		// Other spaces are still sent.
		expect(url('/api/runtime/workflows', { spaceId: 'sp_other' })).toBe(
			'http://x/api/runtime/workflows?spaceId=sp_other'
		);
	});
});
