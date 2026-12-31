import '../../routes/layout.css';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { Dimension, Space, SpaceRemoval } from '#lib/api/types.js';
import { app, reloadSpaces, spaceTree } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import SpaceActions from './SpaceActions.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

const DIMS: Dimension[] = [
	{ id: 'd_team', key: 'team', name: 'Team', noun: 'team', noneLabel: 'No team', position: 0 }
];

function sp(id: string, name: string, parentId: string | null, slug = name.toLowerCase()): Space {
	return {
		id,
		name,
		slug,
		parentId,
		dimensionId: parentId ? 'd_team' : null,
		path: [],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	};
}

const SPACES = [
	sp('top', 'Halden Works', null, ''),
	sp('prod', 'Production', 'top'),
	sp('mach', 'Machining', 'prod'),
	sp('asm', 'Assembly', 'prod'),
	sp('fin', 'Finance', 'top')
];

async function load(spaces: Space[]) {
	vi.spyOn(core, 'spaces').mockResolvedValue({
		data: { spaces, dimensions: DIMS },
		cursor: '1'
	});
	await reloadSpaces();
}

const removal: SpaceRemoval = {
	spaceId: 'asm',
	dryRun: true,
	movedTo: 'prod',
	tagMovedTo: null,
	workflows: 3,
	connections: 1,
	triggers: 0,
	members: 0
};

describe('SpaceActions (06, changing a space)', () => {
	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		session.me = {
			org_id: 'org',
			user_id: 'u1',
			email: 'u1@example.test',
			name: 'Ada',
			role: 'owner',
			scope: 'all',
			permissions: {}
		};
		app.workspace = {
			tenantId: 'org',
			name: 'Halden Works',
			description: '',
			topSpaceId: 'top',
			timeZone: 'UTC',
			host: '',
			me: { id: 'u1', name: 'Ada', initials: 'AD', teamIds: [] }
		};
		await load(SPACES);
	});

	it('renames a space, refusing a sibling’s name, and goes to its new address', async () => {
		const update = vi.spyOn(core, 'updateSpace').mockImplementation(async (id, req) => {
			const renamed = { ...sp('asm', req.name!, 'prod', 'final-assembly') };
			await load(SPACES.map((s) => (s.id === id ? renamed : s)));
			return { data: renamed, cursor: '2' };
		});
		const screen = await render(SpaceActions, { space: spaceTree().get('asm')! });

		await screen.getByTestId('space-more').click();
		await page.getByRole('menuitem', { name: 'Rename…' }).click();
		const input = page.getByTestId('rename-space-name');
		await expect.element(input).toHaveValue('Assembly');

		await input.fill('Machining');
		await expect
			.poll(() => page.getByRole('alert').element().textContent)
			.toContain('There is already a space called Machining');
		await expect.element(page.getByTestId('rename-space-save')).toBeDisabled();

		await input.fill('Final assembly');
		await page.getByTestId('rename-space-save').click();
		await expect.poll(() => update.mock.calls.length).toBe(1);
		expect(update).toHaveBeenCalledWith('asm', { name: 'Final assembly' });
		await expect.poll(() => mockGoto.mock.calls[0]?.[0]).toBe('/s/production/final-assembly');
	});

	it('moves a space among spaces of its kind, never into itself', async () => {
		const update = vi.spyOn(core, 'updateSpace').mockResolvedValue({
			data: { ...sp('mach', 'Machining', 'fin') },
			cursor: '2'
		});
		const screen = await render(SpaceActions, { space: spaceTree().get('prod')! });

		await screen.getByTestId('space-more').click();
		await page.getByRole('menuitem', { name: 'Move…' }).click();
		const dialog = page.getByTestId('move-space');
		const labels = [...dialog.element().querySelectorAll('label')].map((l) =>
			l.textContent?.replace(/\s+/g, ' ').trim()
		);
		// Production cannot go inside itself or Machining/Assembly; the top is where it is now.
		expect(labels).toEqual(['Halden Works Here now', 'Finance']);
		// Nothing is chosen for the person.
		await expect.element(dialog.getByRole('radio', { name: 'Finance' })).not.toBeChecked();
		await expect.element(page.getByTestId('move-space-save')).toBeDisabled();
		await dialog.getByRole('radio', { name: 'Finance' }).click();
		await page.getByTestId('move-space-save').click();
		await expect.poll(() => update.mock.calls.length).toBe(1);
		expect(update).toHaveBeenCalledWith('prod', { parentId: 'fin' });
	});

	it('says what removing moves, and removes after confirming', async () => {
		const remove = vi
			.spyOn(core, 'removeSpace')
			.mockImplementation((_id, opts) =>
				Promise.resolve({ data: { ...removal, dryRun: Boolean(opts?.dryRun) }, cursor: '2' })
			);
		const screen = await render(SpaceActions, { space: spaceTree().get('asm')! });

		await screen.getByTestId('space-more').click();
		await page.getByRole('menuitem', { name: 'Remove…' }).click();
		await expect
			.poll(() => page.getByTestId('remove-space-what').element().textContent)
			.toContain('Its 3 workflows and 1 connection move to Production.');
		expect(remove).toHaveBeenCalledWith('asm', { dryRun: true });

		await page.getByTestId('remove-space-confirm').click();
		await expect.poll(() => remove.mock.calls.length).toBe(2);
		expect(remove.mock.calls[1]).toEqual(['asm']);
		await expect.poll(() => mockGoto.mock.calls[0]?.[0]).toBe('/s/production');
	});

	it('does not offer removing a space with spaces inside, and words a refusal', async () => {
		const remove = vi.spyOn(core, 'removeSpace');
		const screen = await render(SpaceActions, { space: spaceTree().get('prod')! });
		await screen.getByTestId('space-more').click();
		await page.getByRole('menuitem', { name: 'Remove…' }).click();
		await expect
			.poll(() => page.getByTestId('remove-space').element().textContent)
			.toContain('Production has spaces inside it. Move or remove them first.');
		await expect.element(page.getByTestId('remove-space-confirm')).not.toBeInTheDocument();
		expect(remove).not.toHaveBeenCalled();
		await page.getByTestId('remove-space').getByRole('button', { name: 'Close' }).click();
		await screen.unmount();

		vi.spyOn(core, 'removeSpace').mockRejectedValue(
			new ApiRequestError(409, 'has_children', 'Move or remove the spaces inside it first.')
		);
		const fin = await render(SpaceActions, { space: spaceTree().get('fin')! });
		await fin.getByTestId('space-more').click();
		await page.getByRole('menuitem', { name: 'Remove…' }).click();
		await expect
			.poll(() => page.getByRole('alert').element().textContent)
			.toContain('Finance has spaces inside it. Move or remove them first.');
	});
});
