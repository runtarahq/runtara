import '../../routes/layout.css';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { BlobRef, Page, RunDetail, RunSummary } from '#lib/api/types.js';
import { parseEvalOutput } from '#lib/domain/eval-run.js';
import EvalResultsView from './EvalResultsView.svelte';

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

function makeRun(overrides: Partial<RunDetail> = {}): RunDetail {
	return {
		id: 'run_eval_2',
		workflowId: 'wf_eval',
		workflowName: 'Document extraction eval',
		spaceId: 'sp_top',
		spacePath: 'Acme',
		startedBy: 'manual',
		startedAt: '2026-12-19T12:00:00Z',
		durationMs: 4200,
		status: 'completed',
		statusText: 'Finished',
		decisionId: null,
		version: 5,
		usedVersion: 5,
		startedByAt: '2026-12-19T12:00:00Z',
		failedStep: null,
		retriedAt: null,
		retriedFromStep: null,
		terminationType: 'normal_completion',
		executionPhase: null,
		queueDurationSeconds: 0,
		maxMemoryMb: 64,
		inputs: { data: { model: 'claude-sonnet-4-6' } },
		outputs: {
			cases: 2,
			fields: 10,
			correct: 9,
			accuracy: 0.9,
			failed: 0,
			results: [
				{
					document: DOC_A,
					fields: 5,
					wrong: [],
					failure: null,
					usage: { promptTokens: 1000, completionTokens: 200, cacheReadTokens: 800 }
				},
				{
					document: DOC_B,
					fields: 5,
					wrong: [{ field: 'total', expected: 14820, got: 14280 }],
					failure: null,
					usage: { promptTokens: 1000, completionTokens: 200, cacheReadTokens: 800 }
				}
			]
		},
		...overrides
	};
}

describe('EvalResultsView', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
	});

	it('renders KPI strip, case table with auto-expanded field diff and BlobPreviewList, and compares against previous run', async () => {
		const current = makeRun();
		const prev = makeRun({
			id: 'run_eval_1',
			startedAt: '2026-12-18T12:00:00Z',
			version: 4,
			usedVersion: 4,
			inputs: { data: { model: 'gpt-4.1' } },
			outputs: {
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
							{ field: 'total', expected: 14820, got: 14280 },
							{ field: 'poNumber', expected: 'PO-58213', got: 'PO-5821' }
						],
						failure: null
					}
				]
			}
		});

		const summaryPage: Page<RunSummary> = {
			content: [
				{
					id: 'run_eval_2',
					workflowId: 'wf_eval',
					workflowName: 'Document extraction eval',
					spaceId: 'sp_top',
					spacePath: 'Acme',
					startedBy: 'manual',
					startedAt: '2026-12-19T12:00:00Z',
					durationMs: 4200,
					status: 'completed',
					statusText: 'Finished',
					decisionId: null
				},
				{
					id: 'run_eval_1',
					workflowId: 'wf_eval',
					workflowName: 'Document extraction eval',
					spaceId: 'sp_top',
					spacePath: 'Acme',
					startedBy: 'manual',
					startedAt: '2026-12-18T12:00:00Z',
					durationMs: 4100,
					status: 'completed',
					statusText: 'Finished',
					decisionId: null
				}
			],
			number: 0,
			size: 10,
			totalElements: 2,
			totalPages: 1,
			first: true,
			last: true,
			numberOfElements: 2
		};

		vi.spyOn(core, 'runs').mockResolvedValue({ data: summaryPage, cursor: '1' });
		vi.spyOn(core, 'run').mockResolvedValue({ data: prev, cursor: '1' });

		const evalSummary = parseEvalOutput(current.outputs)!;
		const screen = await render(EvalResultsView, { run: current, evalSummary, timeZone: 'UTC' });

		await expect.element(screen.getByTestId('eval-accuracy')).toHaveTextContent('90.0%');
		await expect.element(screen.getByTestId('eval-cases')).toHaveTextContent('1 / 2');
		await expect.element(screen.getByTestId('eval-failed')).toHaveTextContent('0');
		await expect.element(screen.getByTestId('eval-tokens')).toHaveTextContent('2,400');
		await expect.element(screen.getByTestId('eval-kpi-strip')).toMatchTextContent(/80% cached/);

		// Case with mismatch is auto-expanded with expected vs got diff and BlobPreviewList
		await expect.element(screen.getByTestId('eval-diff-table')).toMatchTextContent(/total/);
		await expect.element(screen.getByTestId('eval-diff-table')).toMatchTextContent(/14820/);
		await expect.element(screen.getByTestId('eval-diff-table')).toMatchTextContent(/14280/);
		await expect.element(screen.getByTestId('blob-preview-list')).toBeVisible();

		// Compare with previous run
		await screen.getByTestId('eval-compare-btn').click();
		await expect.element(screen.getByTestId('eval-compare-panel')).toBeVisible();
		await expect.element(screen.getByTestId('eval-accuracy-delta')).toHaveTextContent('+20.0%');
		await expect.element(screen.getByTestId('eval-case-changes')).toMatchTextContent(/2 improved/);
		await expect
			.element(screen.getByTestId('eval-model-diff'))
			.toHaveTextContent('v4 gpt-4.1 → v5 claude-sonnet-4-6');

		await screen.unmount();
	});
});
