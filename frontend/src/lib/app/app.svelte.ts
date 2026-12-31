// App-wide state: the workspace, the space tree and setup state.
import {
	ApiRequestError,
	core,
	management,
	onboarding,
	setPlaceholderSpace
} from '#lib/api/client.js';
import type {
	Dimension,
	Id,
	Scope,
	SetupState,
	Space,
	SpacesResponse,
	UserPreferences,
	Workspace
} from '#lib/api/types.js';
import { SpaceTree } from '#lib/domain/tree.js';
import type { StudioViewMode } from '#lib/studio/studio.svelte.js';
import { replayPendingBulkAnswers } from './pending-bulk.js';
import { sessionConfig } from './session.svelte.js';

export const app = $state<{
	workspace: Workspace | null;
	setup: SetupState | null;
	preferences: UserPreferences | null;
	error: string | null;
	/** No setup or starts on this server (spec: headless). It may still have spaces. */
	headless: boolean;
	/** The server has no spaces API: the tree is made up, so nothing space-scoped is loaded. */
	noSpaces: boolean;
}>({
	workspace: null,
	setup: null,
	preferences: null,
	error: null,
	headless: false,
	noSpaces: false
});

export function applyDocumentPreferences(prefs: UserPreferences | null): void {
	if (typeof document === 'undefined') return;
	const root = document.documentElement;
	const themePref = prefs?.theme ?? 'system';
	const prefersDark =
		typeof window !== 'undefined' &&
		typeof window.matchMedia === 'function' &&
		window.matchMedia('(prefers-color-scheme: dark)').matches;
	const resolvedTheme: 'light' | 'dark' =
		themePref === 'dark' || (themePref === 'system' && prefersDark) ? 'dark' : 'light';
	root.dataset.theme = resolvedTheme;
	root.classList.toggle('dark', resolvedTheme === 'dark');
	root.dataset.density = prefs?.compactDensity ? 'compact' : 'comfortable';
}

export function setPreferences(prefs: UserPreferences | null): void {
	app.preferences = prefs;
	applyDocumentPreferences(prefs);
}

export function effectiveTimeZone(): string | undefined {
	return app.preferences?.timezone?.trim() || app.workspace?.timeZone || undefined;
}

export function effectiveStudioMode(): StudioViewMode {
	const mode = app.preferences?.studioDefaultMode;
	if (mode === 'code') return 'code';
	if (mode === 'split') return 'split';
	return 'flow';
}

const DEFAULT_HEADLESS_WORKSPACE: Workspace = {
	tenantId: 'local',
	name: 'Runtara',
	description: '',
	topSpaceId: 'sp_top',
	timeZone: 'UTC',
	host: '',
	me: { id: 'local', name: 'Local User', initials: 'LU', teamIds: [] }
};

const DEFAULT_HEADLESS_SETUP: SetupState = {
	page: 7,
	areas: [],
	somethingElse: '',
	company: { name: 'Runtara', description: '' },
	structure: 'clean',
	finished: true
};

const DEFAULT_HEADLESS_SPACES: SpacesResponse = {
	spaces: [
		{
			id: 'sp_top',
			name: 'Runtara',
			slug: '',
			parentId: null,
			dimensionId: null,
			path: [],
			icon: null,
			createdAt: new Date(0).toISOString()
		}
	],
	dimensions: []
};

function is404(err: unknown): boolean {
	return err instanceof ApiRequestError && err.status === 404;
}

let tree = $state.raw<SpaceTree | null>(null);

export function spaceTree(): SpaceTree {
	if (!tree) throw new Error('Spaces are not loaded');
	return tree;
}

export function hasTree(): boolean {
	return tree !== null;
}

export async function loadApp(opts?: { allowHeadlessFallback?: boolean }) {
	const allowHeadlessFallback = opts?.allowHeadlessFallback ?? true;

	if (sessionConfig()?.headless) {
		// Headless: no setup. Use the server's workspace and spaces when it has them, so
		// lists are scoped by ids it knows; else a made-up top space that is never sent.
		const [ws, spaces, prefs] = await Promise.all([
			core.workspace().catch(() => null),
			core.spaces().catch(() => null),
			management.myPreferences().catch(() => null)
		]);
		if (ws && spaces && spaces.data.spaces.some((sp) => sp.id === ws.data.topSpaceId)) {
			app.workspace = ws.data;
			tree = new SpaceTree(spaces.data.spaces, spaces.data.dimensions);
			setPlaceholderSpace(null);
			app.noSpaces = false;
			setPreferences(prefs);
		} else {
			useHeadlessPlaceholders();
		}
		app.setup = DEFAULT_HEADLESS_SETUP;
		app.headless = true;
		app.error = null;
		return;
	}

	try {
		let headlessDetected = false;
		const [wsRes, setupRes, prefs] = await Promise.all([
			core.workspace().catch((err) => {
				if (allowHeadlessFallback && is404(err)) {
					headlessDetected = true;
					return { data: DEFAULT_HEADLESS_WORKSPACE, cursor: '' };
				}
				throw err;
			}),
			onboarding.setup().catch((err) => {
				if (allowHeadlessFallback && is404(err)) {
					headlessDetected = true;
					return { data: DEFAULT_HEADLESS_SETUP, cursor: '' };
				}
				throw err;
			}),
			management.myPreferences().catch(() => null)
		]);
		app.workspace = wsRes.data;
		app.setup = setupRes.data;
		try {
			await reloadSpaces();
		} catch (err) {
			if (allowHeadlessFallback && is404(err)) {
				headlessDetected = true;
				useHeadlessPlaceholders();
			} else {
				throw err;
			}
		}
		app.headless = headlessDetected;
		if (!app.noSpaces) {
			setPreferences(prefs);
		}
		await replayPendingBulkAnswers();
		app.error = null;
	} catch {
		app.error = 'Runtara cannot be reached right now.';
	}
}

function useHeadlessPlaceholders() {
	app.workspace ??= DEFAULT_HEADLESS_WORKSPACE;
	tree = new SpaceTree(DEFAULT_HEADLESS_SPACES.spaces, DEFAULT_HEADLESS_SPACES.dimensions);
	setPlaceholderSpace(DEFAULT_HEADLESS_WORKSPACE.topSpaceId);
	setPreferences(null);
	app.noSpaces = true;
}

export async function reloadSpaces() {
	const { data } = await core.spaces();
	tree = new SpaceTree(data.spaces, data.dimensions);
	setPlaceholderSpace(null);
	app.noSpaces = false;
}

/** Adds a space the live stream told us about. */
export function addSpace(space: Space) {
	if (!tree || tree.get(space.id)) return;
	tree = new SpaceTree([...tree.spaces, space], tree.dimensions);
}

/** Puts a changed space (its icon) into the tree. */
export function replaceSpace(space: Space) {
	if (!tree) return;
	tree = new SpaceTree(
		tree.spaces.map((s) => (s.id === space.id ? space : s)),
		tree.dimensions
	);
}

export function setDimensions(dimensions: Dimension[]) {
	if (tree) tree = new SpaceTree(tree.spaces, dimensions);
}

/** /s/marketing/paid for a space; / for the top space. */
export function spaceHref(
	id: Id,
	tab: 'overview' | 'activity' | 'library' = 'overview',
	cut?: Id,
	kind?: string
): string {
	const t = spaceTree();
	const slugs = t.slugPath(id);
	let path = slugs.length ? `/s/${slugs.join('/')}` : '';
	if (tab === 'activity') path += '/activity';
	if (tab === 'library') path += `/library/${kind ?? 'workflows'}`;
	if (!path) path = '/';
	return cut ? `${path}?${cutParam(cut)}` : path;
}

export function scopeHref(
	scope: Scope,
	tab: 'overview' | 'activity' | 'library' = 'overview',
	kind?: string
) {
	return spaceHref(scope.spaceId, tab, scope.cut, kind);
}

/** ?region=dach: the dimension's key and the value's slug (07, 03). */
export function cutParam(cutId: Id): string {
	const t = spaceTree();
	const value = t.get(cutId);
	const dim = t.dimension(value?.dimensionId ?? null);
	return `${dim?.key ?? 'cut'}=${value?.slug ?? cutId}`;
}

/** Reads ?region=dach back into a space id. */
export function cutFromSearch(search: { get(name: string): string | null }): Id | undefined {
	const t = spaceTree();
	for (const d of t.dimensions) {
		const slug = search.get(d.key);
		if (!slug) continue;
		const value = t.spaces.find((s) => s.dimensionId === d.id && s.slug === slug);
		if (value) return value.id;
	}
	return undefined;
}
