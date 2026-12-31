// Which pages carry the shell's Overview · Activity · Library bar (SYN-968), and which tab it marks.
// Space pages draw their own bar (SpaceTabs, scoped to the space); the editor fills the screen with
// its own header. Everything else gets the bar from the layout, so the way back is always one click.

export type NavTab = 'overview' | 'activity' | 'library';

/** For a route id (`page.route.id`): `false` when the layout draws no bar, else the tab to mark. */
export function navTabsFor(
	routeId: string | null | undefined
): { current: NavTab | null; kind?: string } | false {
	if (!routeId) return false;
	const path = routeId.replace(/^\/\(app\)/, '') || '/';
	// Space pages: their own bar.
	if (path === '/' || /^\/(activity|library|s)(\/|$)/.test(path)) return false;
	// The editor: a full-height workspace with its own header.
	if (/^\/workflows\/\[id\]\/edit$/.test(path)) return false;
	// Outside the console (setup, sign-in): no bar.
	if (!routeId.startsWith('/(app)')) return false;
	if (path.startsWith('/runs/')) return { current: 'activity' };
	// Library opens on the list the page belongs to.
	if (path.startsWith('/connections/')) return { current: 'library', kind: 'connections' };
	if (path.startsWith('/workflows/')) return { current: 'library' };
	return { current: null };
}
