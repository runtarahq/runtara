// Renaming, moving and removing a space (06, "Changing a space"): what the dialogs offer and
// say, from the space tree and the server's answers. No ids or codes in the words.
import type { Id, Space, SpaceRemoval } from '#lib/api/types.js';
import { checkSpaceName } from '#lib/domain/validation.js';
import { SpaceTree } from '#lib/domain/tree.js';

/** Whether a new name can be used: empty, unchanged, or taking a sibling's name are refused. */
export function checkRename(
	tree: SpaceTree,
	space: Space,
	name: string
): { ok: true; warning: string | null } | { ok: false; error: string } {
	const next = name.trim();
	if (!next) return { ok: false, error: '' };
	if (next === space.name) return { ok: false, error: '' };
	// The space's own name is not a clash: check against a tree without it.
	const others = treeWithout(tree, space.id);
	return checkSpaceName(others, {
		name: next,
		parentId: space.parentId ?? tree.top.id,
		dimensionId: space.dimensionId
	});
}

function treeWithout(tree: SpaceTree, id: Id): SpaceTree {
	return new SpaceTree(
		tree.spaces.filter((s) => s.id !== id),
		tree.dimensions
	);
}

export interface MoveTarget {
	id: Id;
	/** "Acme" for the top space, else its path below it: "Finance › Payables". */
	label: string;
	/** The space's parent now: shown, not offered. */
	current: boolean;
}

/**
 * Where a space can move: the top space or a space of its own dimension, never itself or a
 * space inside it. Its current parent is listed and marked.
 */
export function moveTargets(tree: SpaceTree, space: Space): MoveTarget[] {
	const inside = new Set(tree.descendantsAndSelf(space.id).map((s) => s.id));
	const out: MoveTarget[] = [
		{ id: tree.top.id, label: tree.top.name, current: space.parentId === tree.top.id }
	];
	const same = tree.spaces
		.filter((s) => s.parentId !== null && s.dimensionId === space.dimensionId && !inside.has(s.id))
		.map((s) => ({ id: s.id, label: tree.fullPath(s.id), current: s.id === space.parentId }))
		.sort((a, b) => a.label.localeCompare(b.label));
	return [...out, ...same];
}

function count(n: number, one: string, many = `${one}s`): string {
	return `${n} ${n === 1 ? one : many}`;
}

/** "3 workflows, 1 connection and 2 triggers"; null when nothing is placed in it. */
export function contentsWords(r: SpaceRemoval): string | null {
	const parts = [
		r.workflows && count(r.workflows, 'workflow'),
		r.connections && count(r.connections, 'connection'),
		r.triggers && count(r.triggers, 'trigger')
	].filter((p): p is string => Boolean(p));
	if (!parts.length) return null;
	if (parts.length === 1) return parts[0];
	return `${parts.slice(0, -1).join(', ')} and ${parts[parts.length - 1]}`;
}

/** What removing a space does, in sentences, from the server's dry run. */
export function removalWords(tree: SpaceTree, space: Space, r: SpaceRemoval): string[] {
	const to = tree.get(r.movedTo)?.name ?? 'its parent';
	const lines: string[] = [];
	const things = contentsWords(r);
	lines.push(things ? `Its ${things} move to ${to}.` : `Nothing is placed in it.`);
	if (space.dimensionId !== tree.firstDimension()?.id) {
		// A space of the second dimension is a tag on work elsewhere.
		const tagTo = r.tagMovedTo ? tree.get(r.tagMovedTo)?.name : null;
		lines.push(
			tagTo
				? `Work tagged ${space.name} is tagged ${tagTo} instead.`
				: `Work tagged ${space.name} loses that tag.`
		);
	}
	if (r.members) {
		lines.push(
			`${count(r.members, 'person', 'people')} ${r.members === 1 ? 'has' : 'have'} it as a team and ${r.members === 1 ? 'loses' : 'lose'} it.`
		);
	}
	return lines;
}

/** The server's refusal of a rename, move or removal, in words. */
export function changeErrorWords(code: string, space: Space, fallback: string): string {
	switch (code) {
		case 'has_children':
			return `${space.name} has spaces inside it. Move or remove them first.`;
		case 'top_space':
			return 'The workspace itself cannot be moved, renamed or removed here.';
		case 'move_into_itself':
			return `${space.name} cannot move inside itself.`;
		case 'other_dimension':
			return 'A space moves only among spaces of its own kind.';
		case 'duplicate_name':
		case 'name_is_other_space':
		case 'invalid_name':
			return fallback;
		case 'reserved_name':
			return fallback || `“${space.name}” cannot use a reserved page name.`;
		case 'invalid_icon':
			return fallback || 'Choose a single emoji for the space icon.';
		default:
			return 'That did not work. Try again in a moment.';
	}
}
