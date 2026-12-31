import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiRequestError, core, management, onboarding } from '#lib/api/client.js';
import type { SpacesResponse, Workspace } from '#lib/api/types.js';
import {
	app,
	applyDocumentPreferences,
	effectiveStudioMode,
	effectiveTimeZone,
	loadApp,
	setPreferences
} from './app.svelte';

const WORKSPACE: Workspace = {
	tenantId: 't_1',
	name: 'Acme',
	description: '',
	topSpaceId: 'sp_top',
	timeZone: 'Europe/Berlin',
	host: '',
	me: { id: 'u_1', name: 'Ada', initials: 'A', teamIds: [] }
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
		}
	],
	dimensions: []
};

describe('UserPreferences helpers & loadApp wiring', () => {
	const origDocument = globalThis.document;
	const origWindow = globalThis.window;

	afterEach(() => {
		vi.restoreAllMocks();
		Object.defineProperty(globalThis, 'document', {
			value: origDocument,
			configurable: true,
			writable: true
		});
		Object.defineProperty(globalThis, 'window', {
			value: origWindow,
			configurable: true,
			writable: true
		});
		setPreferences(null);
		app.workspace = null;
		app.setup = null;
		app.error = null;
		app.headless = false;
		app.noSpaces = false;
	});

	it('loadApp loads myPreferences and populates app.preferences', async () => {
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
			theme: 'dark',
			timezone: 'America/New_York',
			defaultSpaceId: 'sp_sales',
			studioDefaultMode: 'code',
			compactDensity: true
		});

		await loadApp();

		expect(app.error).toBeNull();
		expect(app.preferences).toEqual({
			theme: 'dark',
			timezone: 'America/New_York',
			defaultSpaceId: 'sp_sales',
			studioDefaultMode: 'code',
			compactDensity: true
		});
	});

	it('loadApp handles myPreferences 404/failure gracefully as null', async () => {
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
		vi.spyOn(management, 'myPreferences').mockRejectedValue(
			new ApiRequestError(404, 'not_found', 'No preferences')
		);

		await loadApp();

		expect(app.error).toBeNull();
		expect(app.preferences).toBeNull();
	});

	it('effectiveTimeZone prefers user timezone and falls back to workspace timezone', () => {
		app.workspace = { ...WORKSPACE, timeZone: 'Europe/Berlin' };
		setPreferences({ timezone: 'Asia/Tokyo' });
		expect(effectiveTimeZone()).toBe('Asia/Tokyo');

		setPreferences({ timezone: '   ' });
		expect(effectiveTimeZone()).toBe('Europe/Berlin');

		setPreferences({ timezone: null });
		expect(effectiveTimeZone()).toBe('Europe/Berlin');

		app.workspace = null;
		expect(effectiveTimeZone()).toBeUndefined();
	});

	it('effectiveStudioMode maps visual/split/code to flow/split/code', () => {
		setPreferences(null);
		expect(effectiveStudioMode()).toBe('flow');

		setPreferences({ studioDefaultMode: 'visual' });
		expect(effectiveStudioMode()).toBe('flow');

		setPreferences({ studioDefaultMode: 'split' });
		expect(effectiveStudioMode()).toBe('split');

		setPreferences({ studioDefaultMode: 'code' });
		expect(effectiveStudioMode()).toBe('code');
	});

	it('applyDocumentPreferences guards against missing document and applies theme & density when present', () => {
		expect(() => applyDocumentPreferences({ theme: 'dark', compactDensity: true })).not.toThrow();

		const classes = new Set<string>();
		const dataset: Record<string, string> = {};
		let systemPrefersDark = false;

		Object.defineProperty(globalThis, 'document', {
			value: {
				documentElement: {
					dataset,
					classList: {
						toggle(cls: string, force?: boolean) {
							const active = force ?? !classes.has(cls);
							if (active) classes.add(cls);
							else classes.delete(cls);
							return active;
						}
					}
				}
			},
			configurable: true,
			writable: true
		});
		Object.defineProperty(globalThis, 'window', {
			value: {
				matchMedia: () => ({ matches: systemPrefersDark })
			},
			configurable: true,
			writable: true
		});

		applyDocumentPreferences({ theme: 'dark', compactDensity: true });
		expect(dataset.theme).toBe('dark');
		expect(classes.has('dark')).toBe(true);
		expect(dataset.density).toBe('compact');

		applyDocumentPreferences({ theme: 'light', compactDensity: false });
		expect(dataset.theme).toBe('light');
		expect(classes.has('dark')).toBe(false);
		expect(dataset.density).toBe('comfortable');

		systemPrefersDark = true;
		applyDocumentPreferences({ theme: 'system', compactDensity: null });
		expect(dataset.theme).toBe('dark');
		expect(classes.has('dark')).toBe(true);
		expect(dataset.density).toBe('comfortable');

		systemPrefersDark = false;
		applyDocumentPreferences(null);
		expect(dataset.theme).toBe('light');
		expect(classes.has('dark')).toBe(false);
		expect(dataset.density).toBe('comfortable');
	});
});
