// What the top bar shows for the current page: its scope and any deeper crumbs.
import type { Id, Scope } from '#lib/api/types.js';

export interface Crumb {
	label: string;
	href?: string;
	mono?: boolean;
}

export const shell = $state<{
	/** The space (or cut) the page is in; null for pages outside spaces. */
	scope: Scope | null;
	/** Active space tab, used by TopBar when stepping out of a cut. */
	tab: 'overview' | 'activity' | 'library';
	/** Active library kind when tab === 'library'. */
	kind: string | undefined;
	/** Crumbs after the space: "Re-order stock › run_8f2c41". */
	extra: Crumb[];
	/** Crumbs for pages outside spaces ("Waiting on me"). */
	plain: Crumb[];
	/** Where the "Group by <dimension>" chip leads; null hides the chip. */
	groupHref: string | null;
	newSpace: { open: boolean; parentId: Id | null };
	commandOpen: boolean;
}>({
	scope: null,
	tab: 'overview',
	kind: undefined,
	extra: [],
	plain: [],
	groupHref: null,
	newSpace: { open: false, parentId: null },
	commandOpen: false
});

export function setPage(p: {
	scope?: Scope | null;
	tab?: 'overview' | 'activity' | 'library';
	kind?: string;
	extra?: Crumb[];
	plain?: Crumb[];
	groupHref?: string | null;
}) {
	shell.scope = p.scope ?? null;
	shell.tab = p.tab ?? 'overview';
	shell.kind = p.kind;
	shell.extra = p.extra ?? [];
	shell.plain = p.plain ?? [];
	shell.groupHref = p.groupHref ?? null;
}

export function openNewSpace(parentId: Id | null) {
	shell.newSpace = { open: true, parentId };
}
