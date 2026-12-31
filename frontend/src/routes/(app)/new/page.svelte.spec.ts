import '../../layout.css';
import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core, live as liveApi, onboarding } from '#lib/api/client.js';
import type { Dimension, Space, WorkflowDetail } from '#lib/api/types.js';
import { app, reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import PageComponent from './+page.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
const mockPageUrl = { current: new URL('http://localhost/new') };

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args),
	beforeNavigate: () => {}
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return mockPageUrl.current;
		},
		params: {}
	}
}));

const DIMENSIONS: Dimension[] = [
	{
		id: 'dim_fn',
		key: 'function',
		name: 'Function',
		noun: 'function',
		noneLabel: 'No function',
		position: 0
	}
];

const SPACES: Space[] = [
	{
		id: 'sp_top',
		name: 'Acme',
		slug: 'acme',
		parentId: null,
		dimensionId: null,
		path: [],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

describe('/new on a headless server', () => {
	const prevHeadless = app.headless;
	const prevMe = session.me;

	beforeEach(() => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		mockPageUrl.current = new URL('http://localhost/new');
		app.headless = true;
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'member',
			scope: 'all',
			permissions: { 'workflow:create': 'allow' }
		};
	});

	afterEach(() => {
		app.headless = prevHeadless;
		session.me = prevMe;
	});

	it('creates nothing on load, and creates v1 with lispSource directly without calling updateWorkflow (R3-3)', async () => {
		const createSpy = vi.spyOn(core, 'createWorkflow').mockResolvedValue({
			id: 'wf_new'
		} as WorkflowDetail);
		const updateSpy = vi.spyOn(core, 'updateWorkflow');

		const screen = await render(PageComponent);
		try {
			await expect.element(screen.getByTestId('new-workflow-headless')).toBeVisible();
			expect(createSpy).not.toHaveBeenCalled();

			await page.getByLabelText('Name').fill('Restock alerts');
			await page.getByRole('button', { name: 'Create and edit' }).click();

			await expect.poll(() => mockGoto.mock.calls.length).toBe(1);
			expect(createSpy).toHaveBeenCalledTimes(1);
			expect(createSpy.mock.calls[0][0]).toMatchObject({
				name: 'Restock alerts',
				description: ''
			});
			expect(createSpy.mock.calls[0][0].lispSource).toContain(':name "Restock alerts"');
			expect(updateSpy).not.toHaveBeenCalled();
			expect(mockGoto).toHaveBeenCalledWith('/workflows/wf_new/edit', { replace: true });
		} finally {
			await screen.unmount();
		}
	});
});

describe('/new permission gating (R3-3)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;
	const prevHeadless = app.headless;
	const prevMe = session.me;

	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		mockPageUrl.current = new URL('http://localhost/new');
		app.headless = false;
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'member',
			scope: 'all',
			permissions: { 'workflow:create': 'allow' }
		};
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: SPACES, dimensions: DIMENSIONS },
			cursor: '1'
		});
		await reloadSpaces();
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
		vi.spyOn(onboarding, 'suggestions').mockResolvedValue({
			data: { suggestions: [], aiTool: null },
			cursor: '1'
		});
		vi.spyOn(core, 'templates').mockResolvedValue({ templates: [] });
	});

	afterEach(() => {
		liveClient.stop();
		app.headless = prevHeadless;
		session.me = prevMe;
	});

	it('allows /new when user has workflow:create without trigger:create and blocks when lacking workflow:create', async () => {
		const screen = await render(PageComponent);
		try {
			await expect.element(screen.getByTestId('new-workflow-page')).toBeVisible();
			await expect.element(screen.getByTestId('trigger-create-restricted')).toBeVisible();
		} finally {
			await screen.unmount();
		}

		session.me = {
			...session.me!,
			role: 'viewer',
			permissions: { 'workflow:read': 'allow' }
		};
		const blockedScreen = await render(PageComponent);
		try {
			await expect
				.element(blockedScreen.getByText('You can see the workflows but not make them.'))
				.toBeVisible();
		} finally {
			await blockedScreen.unmount();
		}
	});
});
