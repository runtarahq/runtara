import { describe, expect, it } from 'vitest';
import type { SchemaField } from '#lib/api/types.js';
import {
	checkInputs,
	draftOf,
	fieldLabel,
	initialDrafts,
	inputKind,
	isEmpty,
	isNeeded,
	isShown,
	orderedFields,
	payloadOf
} from './run-inputs';
import { asksFirst, runPlanOf } from './run-plan';

const blob = {
	$runtaraBlob: 'blob_abcdefgh1234',
	contentType: 'application/pdf',
	sizeBytes: 10,
	filename: 'invoice.pdf'
};

describe('inputKind: a control for every type runtara accepts', () => {
	it.each<[SchemaField, string]>([
		[{ type: 'string' }, 'text'],
		[{ type: 'string', format: 'textarea' }, 'longtext'],
		[{ type: 'string', format: 'markdown' }, 'longtext'],
		[{ type: 'string', format: 'email' }, 'email'],
		[{ type: 'string', format: 'url' }, 'url'],
		[{ type: 'string', format: 'tel' }, 'tel'],
		[{ type: 'string', format: 'password' }, 'password'],
		[{ type: 'string', format: 'color' }, 'color'],
		[{ type: 'string', format: 'date' }, 'date'],
		[{ type: 'string', format: 'datetime' }, 'datetime'],
		[{ type: 'string', format: 'something-new' }, 'text'],
		[{ type: 'integer' }, 'integer'],
		[{ type: 'number' }, 'number'],
		[{ type: 'number', format: 'currency' }, 'number'],
		[{ type: 'boolean' }, 'onoff'],
		[{ type: 'string', enum: ['low', 'high'] }, 'choice'],
		[{ type: 'integer', enum: [1, 2, 3] }, 'choice'],
		[{ type: 'file' }, 'file'],
		[{ type: 'connection' }, 'connection'],
		[{ type: 'object', properties: { sku: { type: 'string' } } }, 'group'],
		[{ type: 'object' }, 'json'],
		[{ type: 'array', items: { type: 'string' } }, 'list'],
		[{ type: 'array', items: { type: 'object', properties: { a: { type: 'string' } } } }, 'list'],
		[{ type: 'array', items: { type: 'file' } }, 'list'],
		[{ type: 'array' }, 'json'],
		[{ type: 'array', items: { type: 'array', items: { type: 'string' } } }, 'json']
	])('%j → %s', (f, kind) => {
		expect(inputKind(f)).toBe(kind);
	});
});

describe('labels and order', () => {
	it('uses the author’s label, else the name in words', () => {
		expect(fieldLabel('maxIterations', { type: 'integer' })).toBe('Max iterations');
		expect(fieldLabel('llm', { type: 'connection', label: 'AI model' })).toBe('AI model');
		expect(fieldLabel('llm', { type: 'connection' })).toBe('LLM');
		expect(fieldLabel('mcpServerUrl', { type: 'string' })).toBe('MCP server URL');
	});

	it('keeps the declared order unless an order is given', () => {
		const schema: Record<string, SchemaField> = {
			b: { type: 'string' },
			a: { type: 'string' },
			first: { type: 'string', order: 1 }
		};
		expect(orderedFields(schema).map(([k]) => k)).toEqual(['first', 'b', 'a']);
	});
});

describe('drafts start from the workflow’s defaults', () => {
	it('fills defaults of every kind', () => {
		const schema: Record<string, SchemaField> = {
			text: { type: 'string', default: 'hi' },
			n: { type: 'integer', default: 40 },
			on: { type: 'boolean', default: true },
			pick: { type: 'string', enum: ['a', 'b'], default: 'b' },
			raw: { type: 'object', default: { x: 1 } },
			tags: { type: 'array', items: { type: 'string' }, default: ['a', 'b'] },
			when: { type: 'string', format: 'date', default: '2026-12-17T10:00:00Z' }
		};
		expect(initialDrafts(schema)).toEqual({
			text: 'hi',
			n: '40',
			on: true,
			pick: '1',
			raw: '{\n  "x": 1\n}',
			tags: ['a', 'b'],
			when: '2026-12-17'
		});
	});

	it('leaves an optional yes/no unset, and starts a required one at no', () => {
		expect(draftOf({ type: 'boolean' }, undefined)).toBeNull();
		expect(draftOf({ type: 'boolean', required: true }, undefined)).toBe(false);
	});

	it('starts a required list with one row to fill in, an optional one empty', () => {
		expect(
			draftOf({ type: 'array', items: { type: 'string' }, required: true }, undefined)
		).toEqual(['']);
		expect(draftOf({ type: 'array', items: { type: 'string' } }, undefined)).toEqual([]);
	});

	it('builds an object’s fields from their own defaults', () => {
		const f: SchemaField = {
			type: 'object',
			properties: { sku: { type: 'string' }, qty: { type: 'integer', default: 1 } }
		};
		expect(draftOf(f, undefined)).toEqual({ sku: '', qty: '1' });
	});
});

describe('checkInputs', () => {
	it('names what is missing in plain words, per kind', () => {
		const schema: Record<string, SchemaField> = {
			text: { type: 'string', required: true },
			file: { type: 'file', required: true },
			conn: { type: 'connection', required: true },
			pick: { type: 'string', enum: ['a'], required: true },
			list: { type: 'array', items: { type: 'string' }, required: true }
		};
		const drafts = initialDrafts(schema);
		drafts.list = [];
		expect(checkInputs(schema, drafts)).toEqual({
			text: 'Fill this in.',
			file: 'Choose a file.',
			conn: 'Pick a connection.',
			pick: 'Pick one.',
			list: 'Add at least one.'
		});
	});

	it('points a needed list at its blank first row', () => {
		const schema: Record<string, SchemaField> = {
			tags: { type: 'array', items: { type: 'string' }, required: true },
			lines: {
				type: 'array',
				required: true,
				items: { type: 'object', properties: { sku: { type: 'string', required: true } } }
			}
		};
		expect(checkInputs(schema, initialDrafts(schema))).toEqual({
			'tags.0': 'Fill this in.',
			'lines.0.sku': 'Fill this in.'
		});
	});

	it('lets optional fields stay empty', () => {
		const schema: Record<string, SchemaField> = {
			model: { type: 'string' },
			cache: { type: 'boolean' },
			mcp: { type: 'array' },
			memory: { type: 'object' }
		};
		expect(checkInputs(schema, initialDrafts(schema))).toEqual({});
	});

	it('checks numbers, limits, formats and patterns', () => {
		const schema: Record<string, SchemaField> = {
			n: { type: 'integer' },
			x: { type: 'number', min: 0, max: 10 },
			code: { type: 'string', pattern: '^[A-Z]{3}$' },
			short: { type: 'string', max: 3 },
			mail: { type: 'string', format: 'email' },
			site: { type: 'string', format: 'url' }
		};
		expect(
			checkInputs(schema, {
				n: '1.5',
				x: '11',
				code: 'abc',
				short: 'abcd',
				mail: 'nope',
				site: 'example.com'
			})
		).toEqual({
			n: 'Enter a whole number.',
			x: 'Enter 10 or less.',
			code: 'This is not in the expected format.',
			short: 'Use at most 3 characters.',
			mail: 'Enter an email address.',
			site: 'Enter a full web address, starting with https://.'
		});
		expect(checkInputs(schema, { n: 'abc' })).toEqual({ n: 'Enter a number.' });
	});

	it('leaves a pattern the browser cannot read to the server', () => {
		expect(checkInputs({ s: { type: 'string', pattern: '(?<' } }, { s: 'x' })).toEqual({});
	});

	it('reads JSON for shapes with no fields declared', () => {
		const schema: Record<string, SchemaField> = {
			list: { type: 'array' },
			obj: { type: 'object' }
		};
		expect(checkInputs(schema, { list: '{"a": 1}', obj: '[1]' })).toEqual({
			list: 'Write a list: [ … ].',
			obj: 'Write an object: { … }.'
		});
		expect(checkInputs(schema, { list: '[1,', obj: '{}' }).list).toMatch(/JSON list/);
	});

	it('points at the fields inside objects and list items', () => {
		const order: SchemaField = {
			type: 'object',
			properties: {
				sku: { type: 'string', required: true },
				qty: { type: 'integer', required: true }
			}
		};
		const schema: Record<string, SchemaField> = {
			orders: { type: 'array', items: order, required: true, max: 2 }
		};
		expect(
			checkInputs(schema, {
				orders: [
					{ sku: 'A-1', qty: '2.5' },
					{ sku: '', qty: '' }
				]
			})
		).toEqual({
			'orders.0.qty': 'Enter a whole number.',
			'orders.1': 'Fill this in, or remove it.'
		});
		expect(
			checkInputs(schema, {
				orders: [
					{ sku: 'A', qty: '1' },
					{ sku: 'B', qty: '1' },
					{ sku: 'C', qty: '1' }
				]
			})
		).toEqual({ orders: 'Keep it to 2 items.' });
	});

	it('asks for a needed object’s own needed fields', () => {
		const schema: Record<string, SchemaField> = {
			address: {
				type: 'object',
				required: true,
				properties: { city: { type: 'string', required: true }, zip: { type: 'string' } }
			}
		};
		expect(checkInputs(schema, initialDrafts(schema))).toEqual({
			'address.city': 'Fill this in.'
		});
	});
});

describe('conditional fields', () => {
	const schema: Record<string, SchemaField> = {
		approved: { type: 'boolean', required: true },
		reason: {
			type: 'string',
			requiredWhen: { field: 'approved', equals: false },
			visibleWhen: { field: 'approved', equals: false }
		}
	};

	it('shows and requires a field only when its sibling says so', () => {
		expect(isShown(schema.reason, schema, { approved: true })).toBe(false);
		expect(isShown(schema.reason, schema, { approved: false })).toBe(true);
		expect(isNeeded(schema.reason, schema, { approved: false, reason: '' })).toBe(true);
		expect(checkInputs(schema, { approved: false, reason: '' })).toEqual({
			reason: 'Fill this in.'
		});
		expect(checkInputs(schema, { approved: true, reason: '' })).toEqual({});
	});

	it('does not send a hidden field', () => {
		expect(payloadOf(schema, { approved: true, reason: 'left over' })).toEqual({
			approved: true
		});
	});
});

describe('payloadOf: what the workflow receives', () => {
	it('sends each type as itself and leaves empty fields out', () => {
		const schema: Record<string, SchemaField> = {
			text: { type: 'string' },
			note: { type: 'string', format: 'textarea' },
			n: { type: 'integer' },
			price: { type: 'number', format: 'currency' },
			on: { type: 'boolean' },
			off: { type: 'boolean', required: true },
			unset: { type: 'boolean' },
			level: { type: 'integer', enum: [1, 2, 3] },
			doc: { type: 'file' },
			llm: { type: 'connection' },
			raw: { type: 'object' },
			tags: { type: 'array', items: { type: 'string' } },
			order: {
				type: 'object',
				properties: { sku: { type: 'string' }, qty: { type: 'integer' } }
			},
			skipped: { type: 'string' }
		};
		expect(
			payloadOf(schema, {
				text: '  hello  ',
				note: ' keep my spaces ',
				n: '40',
				price: '9.99',
				on: true,
				off: false,
				unset: null,
				level: '2',
				doc: blob,
				llm: 'conn-1',
				raw: '{"a": [1, 2]}',
				tags: ['a', '', 'b'],
				order: { sku: 'A-1', qty: '' },
				skipped: ''
			})
		).toEqual({
			text: 'hello',
			note: ' keep my spaces ',
			n: 40,
			price: 9.99,
			on: true,
			off: false,
			level: 3,
			doc: blob,
			llm: 'conn-1',
			raw: { a: [1, 2] },
			tags: ['a', 'b'],
			order: { sku: 'A-1' }
		});
	});

	it('sends a date and time as the moment it names', () => {
		const out = payloadOf(
			{ at: { type: 'string', format: 'datetime' } },
			{ at: '2026-12-17T10:30' }
		);
		expect(out.at).toBe(new Date('2026-12-17T10:30').toISOString());
	});

	it('treats an object with only switches off as empty', () => {
		const f: SchemaField = { type: 'object', properties: { on: { type: 'boolean' } } };
		expect(isEmpty(f, { on: false })).toBe(true);
		expect(isEmpty(f, { on: true })).toBe(false);
	});
});

describe('runPlanOf', () => {
	const base = {
		id: 'w',
		name: 'W',
		description: '',
		created: '',
		updated: '',
		currentVersionNumber: 3,
		lastVersionNumber: 3
	};

	it('runs at once when a workflow takes nothing', () => {
		const plan = runPlanOf({ ...base, inputSchema: {}, executionGraph: '{"name":"W"}' });
		expect(asksFirst(plan)).toBe(false);
		expect(plan.version).toBe(3);
	});

	it('asks first for inputs', () => {
		const plan = runPlanOf({ ...base, inputSchema: { text: { type: 'string', required: true } } });
		expect(asksFirst(plan)).toBe(true);
	});

	it('asks for a label when the workflow keeps records', () => {
		const plan = runPlanOf({
			...base,
			inputSchema: {},
			executionGraph: JSON.stringify({ labelConcurrency: 'queue', carryStateForward: true })
		});
		expect(plan.label.asks).toBe(true);
		expect(plan.label.required).toBe(false);
		expect(asksFirst(plan)).toBe(true);
	});

	it('reads a required label from a plan given as an object', () => {
		const plan = runPlanOf({
			...base,
			executionGraph: { entryPoint: null, steps: {}, labelRequired: true }
		});
		expect(plan.label).toMatchObject({ asks: true, required: true });
	});
});
