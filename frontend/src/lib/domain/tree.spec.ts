import { describe, expect, it } from 'vitest';
import type { Dimension, Space } from '#lib/api/types.js';
import { SpaceTree, slugify } from './tree';

const dims: Dimension[] = [
	{
		id: 'dim_fn',
		key: 'function',
		name: 'Function',
		noun: 'Function',
		noneLabel: 'No function',
		position: 0
	},
	{
		id: 'dim_reg',
		key: 'region',
		name: 'Region',
		noun: 'Region',
		noneLabel: 'No region',
		position: 1
	}
];

const mkSpace = (
	id: string,
	name: string,
	slug: string,
	parentId: string | null,
	dimensionId: string | null
): Space => ({
	id,
	name,
	slug,
	parentId,
	dimensionId,
	path: [],
	icon: null,
	createdAt: '2026-01-01T00:00:00Z'
});

const spaces: Space[] = [
	mkSpace('sp_top', 'Acme', 'acme', null, null),
	mkSpace('sp_fin', 'Finance', 'finance', 'sp_top', 'dim_fn'),
	mkSpace('sp_pay', 'Payables', 'payables', 'sp_fin', 'dim_fn'),
	mkSpace('sp_mkt', 'Marketing', 'marketing', 'sp_top', 'dim_fn'),
	mkSpace('sp_emea', 'EMEA', 'emea', 'sp_top', 'dim_reg'),
	mkSpace('sp_dach', 'DACH', 'dach', 'sp_emea', 'dim_reg')
];

describe('SpaceTree and slugify', () => {
	it('throws when the workspace has no top space (parentId === null)', () => {
		expect(() => new SpaceTree([], dims)).toThrow('A workspace needs a top space');
		expect(() => new SpaceTree([mkSpace('sp_a', 'A', 'a', 'sp_top', 'dim_fn')], dims)).toThrow(
			'A workspace needs a top space'
		);
	});

	it('resolves spaces, children, ancestors, descendants, and dimensions', () => {
		const tree = new SpaceTree(spaces, dims);

		expect(tree.top.id).toBe('sp_top');
		expect(tree.get('sp_pay')?.name).toBe('Payables');
		expect(tree.get('missing')).toBeUndefined();

		expect(tree.childrenOf('sp_top').map((s) => s.id)).toEqual(['sp_fin', 'sp_mkt', 'sp_emea']);
		expect(tree.childrenIn('sp_top', 'dim_fn').map((s) => s.id)).toEqual(['sp_fin', 'sp_mkt']);
		expect(tree.childrenIn('sp_top', 'dim_reg').map((s) => s.id)).toEqual(['sp_emea']);
		expect(tree.childrenIn('sp_fin', null).map((s) => s.id)).toEqual(['sp_pay']);

		expect(tree.ancestorsAndSelf('sp_pay')).toEqual(['sp_pay', 'sp_fin', 'sp_top']);
		expect(tree.ancestorsAndSelf('missing')).toEqual([]);

		expect(tree.within('sp_pay', 'sp_fin')).toBe(true);
		expect(tree.within('sp_pay', 'sp_top')).toBe(true);
		expect(tree.within('sp_pay', 'sp_mkt')).toBe(false);

		expect(tree.descendantsAndSelf('sp_fin').map((s) => s.id)).toEqual(['sp_fin', 'sp_pay']);
		expect(tree.descendantsAndSelf('missing')).toEqual([]);

		expect(tree.firstDimension()?.id).toBe('dim_fn');
		expect(tree.dimension('dim_reg')?.name).toBe('Region');
		expect(tree.dimension(null)).toBeUndefined();
		expect(tree.otherDimension('sp_pay')?.id).toBe('dim_reg');
		expect(tree.otherDimension('sp_dach')?.id).toBe('dim_fn');
		expect(tree.otherDimension('sp_top')).toBeUndefined();
		expect(tree.otherDimension('missing')).toBeUndefined();
	});

	it('formats paths and resolves slug paths with bySlugPath', () => {
		const tree = new SpaceTree(spaces, dims);

		expect(tree.pathBelow('sp_pay', 'sp_top')).toBe('Finance › Payables');
		expect(tree.pathBelow('sp_pay', 'sp_fin')).toBe('Payables');
		expect(tree.pathBelow('sp_pay', 'sp_pay')).toBe('');
		expect(tree.pathBelow('sp_pay', 'sp_mkt')).toBe('Finance › Payables'); // non-ancestor fallback
		expect(tree.fullPath('sp_dach')).toBe('EMEA › DACH');

		expect(tree.slugPath('sp_top')).toEqual([]);
		expect(tree.slugPath('sp_pay')).toEqual(['finance', 'payables']);

		expect(tree.bySlugPath([])?.id).toBe('sp_top');
		expect(tree.bySlugPath(['finance', 'payables'])?.id).toBe('sp_pay');
		expect(tree.bySlugPath(['emea', 'dach'])?.id).toBe('sp_dach');
		expect(tree.bySlugPath(['finance', 'missing'])).toBeUndefined();
	});

	it('evaluates belongs, inScope, and hasNoValueOf membership rules', () => {
		const tree = new SpaceTree(spaces, dims);
		const taggedItem = { spaceId: 'sp_pay', tags: ['sp_dach'] };
		const untaggedItem = { spaceId: 'sp_fin', tags: [] };
		const topItem = { spaceId: 'sp_top', tags: [] };

		// belongs: home space, ancestor of home, tag space, ancestor of tag
		expect(tree.belongs(taggedItem, 'sp_pay')).toBe(true);
		expect(tree.belongs(taggedItem, 'sp_fin')).toBe(true);
		expect(tree.belongs(taggedItem, 'sp_dach')).toBe(true);
		expect(tree.belongs(taggedItem, 'sp_emea')).toBe(true);
		expect(tree.belongs(taggedItem, 'sp_mkt')).toBe(false);

		// inScope: workspace scope vs cut scope
		expect(tree.inScope(taggedItem, { spaceId: 'sp_fin' })).toBe(true);
		expect(tree.inScope(taggedItem, { spaceId: 'sp_fin', cut: 'sp_emea' })).toBe(true);
		expect(tree.inScope(untaggedItem, { spaceId: 'sp_fin', cut: 'sp_emea' })).toBe(false);

		// hasNoValueOf: checks dimensionId on home space and tags
		expect(tree.hasNoValueOf(taggedItem, 'dim_reg')).toBe(false);
		expect(tree.hasNoValueOf(taggedItem, 'dim_fn')).toBe(false);
		expect(tree.hasNoValueOf(untaggedItem, 'dim_reg')).toBe(true);
		expect(tree.hasNoValueOf(topItem, 'dim_fn')).toBe(true);
	});

	it('slugifies names with accents, punctuation, and empty fallbacks', () => {
		expect(slugify('Paid Search')).toBe('paid-search');
		expect(slugify('São Paulo & Zürich')).toBe('sao-paulo-zurich');
		expect(slugify('---Ops / Billing---')).toBe('ops-billing');
		expect(slugify('   &&&   ')).toBe('space');
		expect(slugify('')).toBe('space');
	});
});
