import { describe, expect, it } from 'vitest';
import {
	LABEL_CONCURRENCY_CHOICES,
	RECORD_SWITCHES,
	columnWords,
	labelConcurrencyName,
	recordColumns,
	recordsSummary,
	runLabelFromDraft,
	testRunLabel,
	usesRecords
} from './records-words';

describe('record settings in words', () => {
	it('offers the four choices in order, each with what it says and when it is typical', () => {
		expect(LABEL_CONCURRENCY_CHOICES.map((c) => [c.value, c.name])).toEqual([
			['allow', 'Run anyway'],
			['queue', 'Wait in line'],
			['refuse', 'Turn it away'],
			['once', 'Only once']
		]);
		for (const c of LABEL_CONCURRENCY_CHOICES) {
			expect(c.says).toMatch(/\.$/);
			expect(c.typical).toMatch(/\.$/);
		}
		expect(RECORD_SWITCHES.map((s) => s.label)).toEqual([
			'Every run needs a label',
			"Start each run with the label's latest data",
			"Keep each label's latest run"
		]);
		expect(labelConcurrencyName(undefined)).toBe('Run anyway');
		expect(labelConcurrencyName('once')).toBe('Only once');
	});

	it('knows when a workflow uses records, and sums them up in one line', () => {
		expect(usesRecords({ rateLimitBudgetMs: 1 })).toBe(false);
		expect(usesRecords({ rateLimitBudgetMs: 1, labelConcurrency: 'allow' })).toBe(false);
		expect(usesRecords({ rateLimitBudgetMs: 1, keepLatestPerLabel: true })).toBe(true);
		expect(
			recordsSummary({
				rateLimitBudgetMs: 1,
				labelConcurrency: 'queue',
				carryStateForward: true,
				keepLatestPerLabel: true
			})
		).toBe('Wait in line · latest data · keeps latest run');
		expect(recordsSummary({ rateLimitBudgetMs: 1 })).toBe('Run anyway');
	});
});

describe('columns of the Records table', () => {
	it('says how each declared field shows, without paths or types', () => {
		expect(columnWords({ type: 'string' })).toBe('its own column');
		expect(columnWords({ type: 'number' })).toBe('its own column');
		expect(columnWords({ type: 'array', items: { type: 'string' } })).toBe('one cell, as chips');
		expect(columnWords({ type: 'array', items: { type: 'object' } })).toBe(
			'one cell, a count; opens the list'
		);
		expect(
			columnWords({
				type: 'object',
				properties: { name: { type: 'string' }, country: { type: 'string' } }
			})
		).toBe('2 columns, one for each of its fields');
		expect(columnWords({ type: 'object' })).toBe('one cell; opens its fields');
	});

	it('lists fields in the schema order, by their label', () => {
		const cols = recordColumns({
			stage: { type: 'string', label: 'Stage' },
			lineItems: { type: 'array', items: { type: 'object' } },
			tags: { type: 'array', items: { type: 'string' } }
		});
		expect(cols).toEqual([
			{ name: 'stage', label: 'Stage', shows: 'its own column' },
			{ name: 'lineItems', label: 'Line items', shows: 'one cell, a count; opens the list' },
			{ name: 'tags', label: 'Tags', shows: 'one cell, as chips' }
		]);
		expect(recordColumns(undefined)).toEqual([]);
	});
});

describe('Test run with a label', () => {
	it('asks for a label on a records workflow, and requires it when every run needs one', () => {
		expect(testRunLabel({ rateLimitBudgetMs: 1 }).asks).toBe(false);
		const queue = testRunLabel({ rateLimitBudgetMs: 1, labelConcurrency: 'queue' });
		expect(queue).toMatchObject({ asks: true, required: false });
		const required = testRunLabel({ rateLimitBudgetMs: 1, labelRequired: true });
		expect(required.required).toBe(true);
		expect(required.hint).toBe('This workflow needs a label: a start without one is turned away.');
	});

	it('sends a trimmed label, nothing when empty, and refuses an empty required one', () => {
		expect(runLabelFromDraft('  order-4711 ', false)).toEqual({ runLabel: 'order-4711' });
		expect(runLabelFromDraft('  ', false)).toEqual({});
		expect(runLabelFromDraft('', true)).toEqual({ error: 'Give the run a label.' });
	});
});
