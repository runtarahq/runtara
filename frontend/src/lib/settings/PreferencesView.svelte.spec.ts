import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core, management, onboarding } from '#lib/api/client.js';
import type { SpacesResponse, UserPreferences, Workspace } from '#lib/api/types.js';
import { app, loadApp, setPreferences } from '#lib/app/app.svelte.js';
import PreferencesView from './PreferencesView.svelte';

const WORKSPACE: Workspace = {
	tenantId: 't_prefs',
	name: 'Acme',
	description: '',
	topSpaceId: 'sp_top',
	timeZone: 'Europe/Berlin',
	host: '',
	me: { id: 'u_prefs', name: 'Ada', initials: 'A', teamIds: [] }
};

const SPACES: SpacesResponse = {
	spaces: [
		{
			id: 'sp_top',
			name: 'Acme',
			slug: '',
			parentId: null,
			dimensionId: null,
			path: [],
			icon: null,
			createdAt: '2026-01-01T00:00:00Z'
		},
		{
			id: 'sp_ops',
			name: 'Operations',
			slug: 'ops',
			parentId: 'sp_top',
			dimensionId: null,
			path: [{ id: 'sp_top', name: 'Acme', slug: '' }],
			icon: null,
			createdAt: '2026-01-01T00:00:00Z'
		}
	],
	dimensions: []
};

describe('PreferencesView.svelte (Chromium browser)', () => {
	beforeEach(async () => {
		vi.restoreAllMocks();
		vi.spyOn(core, 'workspace').mockResolvedValue({ data: WORKSPACE, cursor: '' });
		vi.spyOn(onboarding, 'setup').mockResolvedValue({
			data: {
				page: 7,
				areas: [],
				somethingElse: '',
				company: { name: 'Acme', description: '' },
				structure: 'clean',
				finished: true
			},
			cursor: ''
		});
		vi.spyOn(core, 'spaces').mockResolvedValue({ data: SPACES, cursor: '' });
		vi.spyOn(management, 'myPreferences').mockResolvedValue({
			theme: 'light',
			timezone: 'Europe/Warsaw',
			defaultSpaceId: 'sp_ops',
			studioDefaultMode: 'split',
			compactDensity: false
		});
		await loadApp();
	});

	afterEach(() => {
		vi.restoreAllMocks();
		setPreferences(null);
		delete document.documentElement.dataset.theme;
		delete document.documentElement.dataset.density;
		document.documentElement.classList.remove('dark');
		app.workspace = null;
		app.setup = null;
	});

	it('loads preferences into form and applies them globally', async () => {
		const screen = await render(PreferencesView);

		await expect.element(screen.getByTestId('pref-theme')).toHaveValue('light');
		await expect.element(screen.getByTestId('pref-studio-mode')).toHaveValue('split');
		await expect.element(screen.getByTestId('pref-timezone')).toHaveValue('Europe/Warsaw');
		await expect.element(screen.getByTestId('pref-default-space')).toHaveValue('sp_ops');
		await expect.element(screen.getByTestId('pref-compact-density')).not.toBeChecked();

		expect(app.preferences?.timezone).toBe('Europe/Warsaw');
		expect(document.documentElement.dataset.theme).toBe('light');
		expect(document.documentElement.dataset.density).toBe('comfortable');

		await screen.unmount();
	});

	it('saves updated preferences and immediately updates app.preferences and document attributes', async () => {
		const savedPrefs: UserPreferences = {
			theme: 'dark',
			timezone: 'America/New_York',
			defaultSpaceId: 'sp_ops',
			studioDefaultMode: 'code',
			compactDensity: true
		};
		const updateSpy = vi.spyOn(management, 'updateMyPreferences').mockResolvedValue(savedPrefs);

		const screen = await render(PreferencesView);
		await expect.element(screen.getByTestId('pref-theme')).toBeVisible();

		await screen.getByTestId('pref-theme').selectOptions('dark');
		await screen.getByTestId('pref-studio-mode').selectOptions('code');
		await screen.getByTestId('pref-timezone').fill('America/New_York');
		await screen.getByTestId('pref-compact-density').click();
		await screen.getByTestId('save-preferences').click();

		await expect.element(screen.getByTestId('prefs-saved')).toBeVisible();
		expect(updateSpy).toHaveBeenCalledWith({
			theme: 'dark',
			timezone: 'America/New_York',
			defaultSpaceId: 'sp_ops',
			studioDefaultMode: 'code',
			compactDensity: true
		});
		expect(app.preferences).toEqual(savedPrefs);
		expect(document.documentElement.dataset.theme).toBe('dark');
		expect(document.documentElement.classList.contains('dark')).toBe(true);
		expect(document.documentElement.dataset.density).toBe('compact');

		await screen.unmount();
	});

	it('sends explicit null when clearing timezone and defaultSpaceId and updates store', async () => {
		const clearedPrefs: UserPreferences = {
			theme: 'light',
			timezone: null,
			defaultSpaceId: null,
			studioDefaultMode: 'split',
			compactDensity: false
		};
		const updateSpy = vi.spyOn(management, 'updateMyPreferences').mockResolvedValue(clearedPrefs);

		const screen = await render(PreferencesView);
		await expect.element(screen.getByTestId('pref-timezone')).toBeVisible();

		await screen.getByTestId('pref-timezone').fill('   ');
		await screen.getByTestId('pref-default-space').selectOptions('');
		await screen.getByTestId('save-preferences').click();

		await expect.element(screen.getByTestId('prefs-saved')).toBeVisible();
		expect(updateSpy).toHaveBeenCalledWith({
			theme: 'light',
			timezone: null,
			defaultSpaceId: null,
			studioDefaultMode: 'split',
			compactDensity: false
		});
		expect(app.preferences?.timezone).toBeNull();
		expect(app.preferences?.defaultSpaceId).toBeNull();

		await screen.unmount();
	});
});
