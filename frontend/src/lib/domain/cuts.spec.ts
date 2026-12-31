import { describe, expect, it } from 'vitest';
import type { GroupRow, Rollup, Space } from '#lib/api/types.js';
import { cutLine, flattenGroups, groupBySubSpace, groupFootnote } from './cuts';

const emptyRollup = (spaceId: string, workflows = 0): Rollup => ({
	scope: { spaceId },
	runsToday: 0,
	handoffsToday: 0,
	waiting: 0,
	failing: 0,
	running: 0,
	workflows,
	connections: 0,
	spaces: 0,
	status: { tone: 'muted', text: 'Quiet' },
	series24h: Array.from({ length: 24 }, () => 0),
	handsWorkTo: []
});

const makeSpace = (id: string, name: string, parentId: string | null = null): Space => ({
	id,
	name,
	slug: name.toLowerCase(),
	parentId,
	dimensionId: 'dim_region',
	path: [{ id, name, slug: name.toLowerCase() }],
	icon: null,
	createdAt: '2026-11-27T00:00:00Z'
});

const sampleRows: GroupRow[] = [
	{
		value: makeSpace('sp_emea', 'EMEA'),
		label: 'EMEA',
		note: 'DACH, CEE, Nordics, UK',
		rollup: emptyRollup('sp_emea', 6),
		children: [
			{
				value: makeSpace('sp_dach', 'DACH', 'sp_emea'),
				label: 'DACH',
				note: null,
				rollup: emptyRollup('sp_dach', 3),
				children: []
			},
			{
				value: makeSpace('sp_cee', 'CEE', 'sp_emea'),
				label: 'CEE',
				note: null,
				rollup: emptyRollup('sp_cee', 1),
				children: []
			},
			{
				value: makeSpace('sp_nordics', 'Nordics', 'sp_emea'),
				label: 'Nordics',
				note: null,
				rollup: emptyRollup('sp_nordics', 1),
				children: []
			},
			{
				value: makeSpace('sp_uk', 'UK', 'sp_emea'),
				label: 'UK',
				note: null,
				rollup: emptyRollup('sp_uk', 1),
				children: []
			}
		]
	},
	{
		value: makeSpace('sp_americas', 'Americas'),
		label: 'Americas',
		note: null,
		rollup: emptyRollup('sp_americas', 2),
		children: []
	},
	{
		value: makeSpace('sp_apac', 'APAC'),
		label: 'APAC',
		note: null,
		rollup: emptyRollup('sp_apac', 1),
		children: []
	},
	{
		value: null,
		label: 'No region',
		note: 'Work for every region',
		rollup: emptyRollup('sp_top', 1),
		children: []
	}
];

describe('cuts', () => {
	it('flattens nested group rows with depth, keeping the none row last', () => {
		expect(flattenGroups(sampleRows).map((x) => `${x.depth}:${x.row.label}`)).toEqual([
			'0:EMEA',
			'1:DACH',
			'1:CEE',
			'1:Nordics',
			'1:UK',
			'0:Americas',
			'0:APAC',
			'0:No region'
		]);
		expect(sampleRows.at(-1)!.note).toBe('Work for every region');
	});

	it('says what the grouped and narrowed views mean', () => {
		expect(groupFootnote(sampleRows, 'region', 'No region')).toBe(
			'EMEA includes everything in DACH, CEE, Nordics and UK. No region is work that is not tagged with any region.'
		);
		expect(cutLine('Marketing', 'DACH', 3, 141)).toBe(
			'Tagged both Marketing and DACH · 3 workflows · 141 runs today'
		);
		expect(cutLine('Marketing', 'DACH', 1, 1)).toBe(
			'Tagged both Marketing and DACH · 1 workflow · 1 run today'
		);
	});

	it('groups a long cut list by the space’s own sub-spaces, direct items first', () => {
		const item = (spacePath: string) => ({ spacePath });
		const short = [item(''), item('Paid › Search'), item('Content')];
		expect(groupBySubSpace(short)).toBeNull();
		const long = [
			item('Paid › Search'),
			item(''),
			item('Content'),
			item('Paid'),
			...Array.from({ length: 5 }, () => item('Content'))
		];
		const g = groupBySubSpace(long)!;
		expect(g.map((x) => [x.key, x.items.length])).toEqual([
			['', 1],
			['Content', 6],
			['Paid', 2]
		]);
		expect(groupBySubSpace(Array.from({ length: 9 }, () => item('Content')))).toBeNull();
	});
});
