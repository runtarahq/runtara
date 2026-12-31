// Checks for creating a space (06). The first check blocks; the others warn or block as stated.
import type { Id } from '#lib/api/types.js';
import type { SpaceTree } from './tree';

export type SpaceNameCheck =
	{ ok: true; warning: null } | { ok: true; warning: string } | { ok: false; error: string };

export interface NewSpaceInput {
	name: string;
	parentId: Id;
	/** The dimension of the new space: inherited from the parent, or chosen ("It is a"). */
	dimensionId: Id | null;
}

const RESERVED_SPACE_NAMES = new Set(['activity', 'library']);

/** Lowercase, non-alphanumeric runs -> `-`, trim `-`, falling back to `'space'` (matching backend `slugify()`). */
export function slugifySpaceName(name: string): string {
	return (
		name
			.toLowerCase()
			.normalize('NFKD')
			.replace(/[\u0300-\u036f]/g, '')
			.replace(/[^a-z0-9]+/g, '-')
			.replace(/^-+|-+$/g, '') || 'space'
	);
}

export function checkSpaceName(tree: SpaceTree, input: NewSpaceInput): SpaceNameCheck {
	const name = input.name.trim();
	if (!name) return { ok: false, error: '' };
	if (RESERVED_SPACE_NAMES.has(slugifySpaceName(name))) {
		return {
			ok: false,
			error: `“${name}” is a reserved page name in Runtara. Pick another name for the space.`
		};
	}
	const same = (a: string) => a.trim().toLowerCase() === name.toLowerCase();

	// Spaces of another dimension share the top level; those clashes are named below.
	const siblings = tree
		.childrenOf(input.parentId)
		.filter((s) => s.dimensionId === input.dimensionId);
	if (siblings.some((s) => same(s.name))) {
		return { ok: false, error: `There is already a space called ${name} here.` };
	}
	const first = tree.firstDimension();
	const isRegionLike = input.dimensionId !== null && first && input.dimensionId !== first.id;
	if (isRegionLike) {
		const clash = tree.spaces.find((s) => s.dimensionId === first.id && same(s.name));
		if (clash) {
			const noun = first.noun;
			const dim = tree.dimension(input.dimensionId)?.noun ?? 'region';
			return {
				ok: false,
				error: `${clash.name} is already a ${noun} space. Pick another name for the ${dim}.`
			};
		}
	} else {
		const other = tree.dimensions.find((d) => d.id !== first?.id);
		if (other) {
			const clash = tree.spaces.find((s) => s.dimensionId === other.id && same(s.name));
			if (clash) {
				return {
					ok: true,
					warning: `${clash.name} is already a ${other.noun}. Tag work with it instead of making a space for it.`
				};
			}
		}
	}
	return { ok: true, warning: null };
}
