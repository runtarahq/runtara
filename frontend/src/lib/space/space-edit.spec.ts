import { describe, expect, it } from 'vitest';
import type { Dimension, Space, SpaceRemoval } from '#lib/api/types.js';
import { SpaceTree } from '#lib/domain/tree.js';
import {
	changeErrorWords,
	checkRename,
	contentsWords,
	moveTargets,
	removalWords
} from './space-edit';

const DIMS: Dimension[] = [
	{ id: 'd_team', key: 'team', name: 'Team', noun: 'team', noneLabel: 'No team', position: 0 },
	{ id: 'd_plant', key: 'plant', name: 'Plant', noun: 'plant', noneLabel: 'No plant', position: 1 }
];

function sp(id: string, name: string, parentId: string | null, dimensionId: string | null): Space {
	return {
		id,
		name,
		slug: name.toLowerCase().replace(/\W+/g, '-'),
		parentId,
		dimensionId,
		path: [],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	};
}

const TREE = new SpaceTree(
	[
		sp('top', 'Halden Works', null, null),
		sp('prod', 'Production', 'top', 'd_team'),
		sp('mach', 'Machining', 'prod', 'd_team'),
		sp('cnc', 'CNC cell', 'mach', 'd_team'),
		sp('asm', 'Assembly', 'prod', 'd_team'),
		sp('fin', 'Finance', 'top', 'd_team'),
		sp('river', 'Riverside', 'top', 'd_plant')
	],
	DIMS
);

const removal = (over: Partial<SpaceRemoval> = {}): SpaceRemoval => ({
	spaceId: 'asm',
	dryRun: true,
	movedTo: 'prod',
	tagMovedTo: null,
	workflows: 0,
	connections: 0,
	triggers: 0,
	members: 0,
	...over
});

describe('space-edit: renaming', () => {
	const asm = TREE.get('asm')!;

	it('refuses an empty or unchanged name without a message', () => {
		expect(checkRename(TREE, asm, '  ')).toEqual({ ok: false, error: '' });
		expect(checkRename(TREE, asm, 'Assembly')).toEqual({ ok: false, error: '' });
	});

	it("refuses a sibling's name, but not a name used elsewhere", () => {
		expect(checkRename(TREE, asm, 'machining')).toEqual({
			ok: false,
			error: 'There is already a space called machining here.'
		});
		expect(checkRename(TREE, asm, 'Finance')).toEqual({ ok: true, warning: null });
	});

	it('lets a space change only the case of its own name', () => {
		expect(checkRename(TREE, asm, 'ASSEMBLY')).toEqual({ ok: true, warning: null });
	});
});

describe('space-edit: moving', () => {
	it('offers the top space and spaces of its own kind, never itself or what is inside it', () => {
		const targets = moveTargets(TREE, TREE.get('mach')!);
		expect(targets.map((t) => t.label)).toEqual([
			'Halden Works',
			'Finance',
			'Production',
			'Production › Assembly'
		]);
		expect(targets.find((t) => t.current)?.label).toBe('Production');
	});

	it('keeps a plant among plants', () => {
		const targets = moveTargets(TREE, TREE.get('river')!);
		expect(targets.map((t) => t.label)).toEqual(['Halden Works']);
		expect(targets[0].current).toBe(true);
	});
});

describe('space-edit: removing', () => {
	it('lists what moves, joined in words', () => {
		expect(contentsWords(removal())).toBeNull();
		expect(contentsWords(removal({ workflows: 1 }))).toBe('1 workflow');
		expect(contentsWords(removal({ workflows: 3, connections: 1, triggers: 2 }))).toBe(
			'3 workflows, 1 connection and 2 triggers'
		);
	});

	it('says where things go, and what happens to people', () => {
		expect(removalWords(TREE, TREE.get('asm')!, removal({ workflows: 2 }))).toEqual([
			'Its 2 workflows move to Production.'
		]);
		expect(removalWords(TREE, TREE.get('asm')!, removal({ members: 2 }))).toEqual([
			'Nothing is placed in it.',
			'2 people have it as a team and lose it.'
		]);
	});

	it('says what happens to a tag of a space of the second kind', () => {
		const river = TREE.get('river')!;
		expect(removalWords(TREE, river, removal({ spaceId: 'river', movedTo: 'top' }))).toEqual([
			'Nothing is placed in it.',
			'Work tagged Riverside loses that tag.'
		]);
	});

	it("words the server's refusals without codes", () => {
		const asm = TREE.get('asm')!;
		expect(changeErrorWords('has_children', asm, '')).toBe(
			'Assembly has spaces inside it. Move or remove them first.'
		);
		expect(changeErrorWords('duplicate_name', asm, 'There is already a space called X.')).toBe(
			'There is already a space called X.'
		);
		expect(changeErrorWords('reserved_name', asm, '“Activity” is reserved.')).toBe(
			'“Activity” is reserved.'
		);
		expect(changeErrorWords('reserved_name', asm, '')).toBe(
			'“Assembly” cannot use a reserved page name.'
		);
		expect(changeErrorWords('invalid_icon', asm, 'An icon is one emoji.')).toBe(
			'An icon is one emoji.'
		);
		expect(changeErrorWords('invalid_icon', asm, '')).toBe(
			'Choose a single emoji for the space icon.'
		);
		expect(changeErrorWords('boom', asm, '')).toBe('That did not work. Try again in a moment.');
	});
});
