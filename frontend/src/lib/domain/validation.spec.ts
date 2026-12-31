import { describe, expect, it } from 'vitest';
import type { Dimension, Space } from '#lib/api/types.js';
import { SpaceTree } from './tree';
import { checkSpaceName, slugifySpaceName } from './validation';

const now = '2026-11-27T00:00:00Z';
const dimensions: Dimension[] = [
	{
		id: 'dim_function',
		key: 'function',
		name: 'Function',
		noun: 'team',
		noneLabel: 'No function',
		position: 0
	},
	{
		id: 'dim_region',
		key: 'region',
		name: 'Region',
		noun: 'region',
		noneLabel: 'No region',
		position: 1
	}
];

const spaces: Space[] = [
	{
		id: 'sp_top',
		name: 'Acme',
		slug: '',
		parentId: null,
		dimensionId: null,
		path: [],
		icon: null,
		createdAt: now
	},
	{
		id: 'sp_marketing',
		name: 'Marketing',
		slug: 'marketing',
		parentId: 'sp_top',
		dimensionId: 'dim_function',
		path: [{ id: 'sp_marketing', name: 'Marketing', slug: 'marketing' }],
		icon: null,
		createdAt: now
	},
	{
		id: 'sp_content',
		name: 'Content',
		slug: 'content',
		parentId: 'sp_marketing',
		dimensionId: 'dim_function',
		path: [
			{ id: 'sp_marketing', name: 'Marketing', slug: 'marketing' },
			{ id: 'sp_content', name: 'Content', slug: 'content' }
		],
		icon: null,
		createdAt: now
	},
	{
		id: 'sp_sales',
		name: 'Sales',
		slug: 'sales',
		parentId: 'sp_top',
		dimensionId: 'dim_function',
		path: [{ id: 'sp_sales', name: 'Sales', slug: 'sales' }],
		icon: null,
		createdAt: now
	},
	{
		id: 'sp_emea',
		name: 'EMEA',
		slug: 'emea',
		parentId: 'sp_top',
		dimensionId: 'dim_region',
		path: [{ id: 'sp_emea', name: 'EMEA', slug: 'emea' }],
		icon: null,
		createdAt: now
	},
	{
		id: 'sp_dach',
		name: 'DACH',
		slug: 'dach',
		parentId: 'sp_emea',
		dimensionId: 'dim_region',
		path: [
			{ id: 'sp_emea', name: 'EMEA', slug: 'emea' },
			{ id: 'sp_dach', name: 'DACH', slug: 'dach' }
		],
		icon: null,
		createdAt: now
	}
];

describe('creating a space', () => {
	const t = new SpaceTree(spaces, dimensions);
	const team = 'dim_function';
	const region = 'dim_region';

	it('blocks a name that already exists in that parent, ignoring case and spaces', () => {
		expect(
			checkSpaceName(t, { name: ' content ', parentId: 'sp_marketing', dimensionId: team })
		).toEqual({
			ok: false,
			error: 'There is already a space called content here.'
		});
	});
	it('allows the same name in another parent', () => {
		expect(checkSpaceName(t, { name: 'Content', parentId: 'sp_sales', dimensionId: team })).toEqual(
			{ ok: true, warning: null }
		);
	});
	it('warns, but allows, a team space named like a region', () => {
		expect(
			checkSpaceName(t, { name: 'DACH', parentId: 'sp_marketing', dimensionId: team })
		).toEqual({
			ok: true,
			warning: 'DACH is already a region. Tag work with it instead of making a space for it.'
		});
	});
	it('blocks a region named like a team space', () => {
		expect(
			checkSpaceName(t, { name: 'Marketing', parentId: 'sp_top', dimensionId: region })
		).toEqual({
			ok: false,
			error: 'Marketing is already a team space. Pick another name for the region.'
		});
	});
	it('slugifies space names and blocks punctuation/case/diacritic variants of reserved names', () => {
		expect(slugifySpaceName('Activity!')).toBe('activity');
		expect(slugifySpaceName('  --Library--  ')).toBe('library');
		expect(slugifySpaceName('Café Zürich!')).toBe('cafe-zurich');
		expect(slugifySpaceName('---')).toBe('space');
		expect(slugifySpaceName('   ---   ')).toBe('space');

		for (const bad of ['Activity', 'activity!', '  --Library--  ', 'Actívity!']) {
			expect(checkSpaceName(t, { name: bad, parentId: 'sp_top', dimensionId: team })).toEqual({
				ok: false,
				error: `“${bad.trim()}” is a reserved page name in Runtara. Pick another name for the space.`
			});
		}

		expect(
			checkSpaceName(t, { name: 'Activity 2', parentId: 'sp_top', dimensionId: team })
		).toEqual({
			ok: true,
			warning: null
		});
	});
});
