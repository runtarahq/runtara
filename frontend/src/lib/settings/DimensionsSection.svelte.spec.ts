import '../../routes/layout.css';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { Dimension, Space } from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import DimensionsSection from './DimensionsSection.svelte';

const TOP_SPACE: Space = {
	id: 'sp_top',
	name: 'Acme',
	slug: 'acme',
	parentId: null,
	dimensionId: null,
	path: [],
	icon: null,
	createdAt: '2026-01-01T00:00:00Z'
};

describe('DimensionsSection (P1-18)', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'owner',
			scope: 'all',
			permissions: {}
		};
	});

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('recognizes tags dimension at position 0 on a clean workspace and transitions to tag management', async () => {
		const dimensions: Dimension[] = [];
		const spaces: Space[] = [TOP_SPACE];

		vi.spyOn(core, 'spaces').mockImplementation(() =>
			Promise.resolve({ data: { spaces: [...spaces], dimensions: [...dimensions] }, cursor: '1' })
		);
		const createDimSpy = vi.spyOn(core, 'createDimension').mockImplementation((req) => {
			const dim: Dimension = {
				id: 'dim_tags',
				key: req.key,
				name: req.name,
				noun: req.noun,
				noneLabel: req.noneLabel,
				position: 0
			};
			dimensions.push(dim);
			return Promise.resolve({ data: dim, cursor: '2' });
		});

		await reloadSpaces();
		const screen = await render(DimensionsSection, { admin: true });

		await expect
			.element(screen.getByTestId('dimensions-summary'))
			.toMatchTextContent(/No tag dimension yet/);
		await screen.getByTestId('manage-tags-btn').click();
		await expect.element(screen.getByTestId('create-tags-dimension-btn')).toBeVisible();
		await expect.element(screen.getByTestId('custom-dimension-toggle')).toBeVisible();

		await screen.getByTestId('create-tags-dimension-btn').click();
		expect(createDimSpy).toHaveBeenCalledWith({
			key: 'tags',
			name: 'Tags',
			noun: 'tag',
			noneLabel: 'No tag'
		});

		// Position 0 tags dimension must be recognized immediately (no stale "No tag dimension yet").
		await expect.element(screen.getByTestId('new-tag-name')).toBeVisible();
		await expect.element(screen.getByTestId('add-tag-btn')).toBeVisible();
		await expect.element(screen.getByTestId('add-another-dimension-btn')).toBeVisible();
		await expect
			.element(screen.getByTestId('dimensions-summary'))
			.toMatchTextContent(/Tags dimension ready/);
		await screen.unmount();
	});

	it('hides "+ Add another dimension" and "Custom dimension…" at the 2-dimension limit', async () => {
		const dimensions: Dimension[] = [
			{
				id: 'dim_fn',
				key: 'function',
				name: 'Function',
				noun: 'function',
				noneLabel: 'No function',
				position: 0
			},
			{
				id: 'dim_tags',
				key: 'tags',
				name: 'Tags',
				noun: 'tag',
				noneLabel: 'No tag',
				position: 1
			}
		];
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: [TOP_SPACE], dimensions },
			cursor: '1'
		});
		await reloadSpaces();

		const screen = await render(DimensionsSection, { admin: true });
		await screen.getByTestId('manage-tags-btn').click();
		await expect.element(screen.getByTestId('new-tag-name')).toBeVisible();
		expect(screen.container.querySelector('[data-testid="add-another-dimension-btn"]')).toBeNull();
		expect(screen.container.querySelector('[data-testid="custom-dimension-toggle"]')).toBeNull();
		await screen.unmount();
	});
});
