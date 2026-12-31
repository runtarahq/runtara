import { describe, expect, it } from 'vitest';
import type { BlobRef, Space, WorkflowSummary } from '#lib/api/types.js';
import { SpaceTree } from './tree';
import {
	compareEvalRuns,
	extractEvalModel,
	formatAccuracy,
	isEvalOutput,
	isEvalWorkflow,
	parseEvalOutput
} from './eval-run';

const DOC_A: BlobRef = {
	$runtaraBlob: 'blob_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
	filename: 'invoice-a.pdf',
	contentType: 'application/pdf',
	sizeBytes: 12_400
};

const DOC_B: BlobRef = {
	$runtaraBlob: 'blob_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
	filename: 'invoice-b.pdf',
	contentType: 'application/pdf',
	sizeBytes: 18_200
};

describe('eval-run domain', () => {
	it('parses document-extraction-eval.rt output and sums token usage', () => {
		const raw = {
			cases: 2,
			fields: 10,
			correct: 8,
			accuracy: 0.8,
			failed: 0,
			results: [
				{
					document: DOC_A,
					fields: 5,
					wrong: [],
					failure: null,
					usage: { promptTokens: 1200, completionTokens: 150, cacheReadTokens: 800 }
				},
				{
					document: DOC_B,
					fields: 5,
					wrong: [
						{ field: 'total', expected: 14820, got: 14280 },
						{ field: 'poNumber', expected: 'PO-58213', got: 'PO-5821' }
					],
					failure: null,
					usage: { prompt_tokens: 1400, completion_tokens: 180, total_tokens: 1580 }
				}
			]
		};

		expect(isEvalOutput(raw)).toBe(true);
		const parsed = parseEvalOutput(raw)!;
		expect(parsed.cases).toBe(2);
		expect(parsed.fields).toBe(10);
		expect(parsed.correct).toBe(8);
		expect(parsed.accuracy).toBe(0.8);
		expect(formatAccuracy(parsed.accuracy)).toBe('80.0%');
		expect(parsed.results[0].passed).toBe(true);
		expect(parsed.results[0].documentLabel).toBe('invoice-a.pdf');
		expect(parsed.results[1].passed).toBe(false);
		expect(parsed.results[1].wrong).toHaveLength(2);
		expect(parsed.totalUsage).toEqual({
			promptTokens: 2600,
			completionTokens: 330,
			cacheReadTokens: 800,
			cacheWriteTokens: 0,
			totalTokens: 2930
		});
	});

	it('rejects non-eval run outputs', () => {
		expect(isEvalOutput(null)).toBe(false);
		expect(isEvalOutput({ response: 'Hello', iterations: 3 })).toBe(false);
		expect(isEvalOutput({ cases: 1, results: 'bad' })).toBe(false);
	});

	it('compares current and previous eval runs with regressions and improvements', () => {
		const previous = parseEvalOutput({
			cases: 2,
			fields: 10,
			correct: 7,
			accuracy: 0.7,
			failed: 0,
			results: [
				{
					document: DOC_A,
					fields: 5,
					wrong: [{ field: 'vendor', expected: 'Acme', got: 'ACME' }],
					failure: null
				},
				{
					document: DOC_B,
					fields: 5,
					wrong: [
						{ field: 'total', expected: 100, got: 90 },
						{ field: 'currency', expected: 'USD', got: 'EUR' }
					],
					failure: null
				}
			]
		})!;
		const current = parseEvalOutput({
			cases: 2,
			fields: 10,
			correct: 8,
			accuracy: 0.8,
			failed: 0,
			results: [
				{
					document: DOC_A,
					fields: 5,
					wrong: [],
					failure: null
				},
				{
					document: DOC_B,
					fields: 5,
					wrong: [
						{ field: 'total', expected: 100, got: 90 },
						{ field: 'tax', expected: 10, got: 0 }
					],
					failure: null
				}
			]
		})!;

		const diff = compareEvalRuns(current, previous, {
			previousVersion: 4,
			currentVersion: 5,
			previousModel: 'gpt-4.1',
			currentModel: 'claude-sonnet-4-6'
		});

		expect(diff.accuracyDeltaPct).toBeCloseTo(10.0, 4);
		expect(diff.correctDelta).toBe(1);
		expect(diff.improvements).toBe(1);
		expect(diff.regressions).toBe(0);
		expect(diff.cases[0]).toMatchObject({
			documentLabel: 'invoice-a.pdf',
			status: 'improved',
			fixedFields: ['vendor'],
			regressedFields: []
		});
		expect(diff.cases[1]).toMatchObject({
			documentLabel: 'invoice-b.pdf',
			status: 'unchanged',
			fixedFields: ['currency'],
			regressedFields: ['tax']
		});
		expect(diff.previousModel).toBe('gpt-4.1');
		expect(diff.currentModel).toBe('claude-sonnet-4-6');
	});

	it('extracts model from run inputs and detects eval workflows via tag, slug, or name', () => {
		expect(extractEvalModel({ data: { model: 'claude-sonnet-4-6' } })).toBe('claude-sonnet-4-6');
		expect(extractEvalModel({ data: {} })).toBeNull();

		const spaces: Space[] = [
			{
				id: 'sp_top',
				name: 'Acme',
				slug: 'acme',
				parentId: null,
				dimensionId: null,
				path: [],
				icon: null,
				createdAt: '2026-01-01T00:00:00Z'
			},
			{
				id: 'tag_eval',
				name: 'Eval suite',
				slug: 'eval-suite',
				parentId: 'sp_top',
				dimensionId: 'dim_tag',
				path: [],
				icon: null,
				createdAt: '2026-01-01T00:00:00Z'
			}
		];
		const tree = new SpaceTree(spaces, [
			{ id: 'dim_tag', key: 'tag', name: 'Tag', noun: 'tag', noneLabel: 'No tag', position: 1 }
		]);
		const base: Pick<WorkflowSummary, 'id' | 'name' | 'slug' | 'tags'> = {
			id: 'wf_1',
			name: 'Invoice extractor',
			slug: null,
			tags: []
		};

		expect(isEvalWorkflow(base, tree)).toBe(false);
		expect(isEvalWorkflow({ ...base, slug: 'document-extraction-eval' }, tree)).toBe(true);
		expect(isEvalWorkflow({ ...base, name: 'Nightly Eval Suite' }, tree)).toBe(true);
		expect(isEvalWorkflow({ ...base, tags: ['tag_eval'] }, tree)).toBe(true);
	});
});
