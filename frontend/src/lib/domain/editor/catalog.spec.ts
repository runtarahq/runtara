import { describe, expect, it } from 'vitest';
import {
	HELPER_STEP_TYPES,
	formatConditionSummary,
	formatFailurePolicyWords,
	formatMappingValueWords,
	formatStepSummary,
	getStepKindMeta,
	searchPaletteItems
} from './catalog';

describe('editor catalog', () => {
	it('maps DSL step types to plain-language labels and differentiates Switch/WaitForSignal variants', () => {
		expect(getStepKindMeta({ stepType: 'Split' }).label).toBe('For each');
		expect(getStepKindMeta({ stepType: 'While' }).label).toBe('Repeat while');
		expect(getStepKindMeta({ stepType: 'Parallel' }).label).toBe('At the same time');
		expect(getStepKindMeta({ stepType: 'EmbedWorkflow' }).label).toBe('Run another workflow');
		expect(getStepKindMeta({ stepType: 'Finish' }).label).toBe('Done');
		expect(getStepKindMeta({ stepType: 'Error' }).label).toBe('Stop with an error');

		expect(getStepKindMeta({ stepType: 'Switch', cases: [{ value: 'a', next: 's2' }] }).label).toBe(
			'Route by value'
		);
		expect(getStepKindMeta({ stepType: 'Switch', cases: [{ value: 'a' }] }).label).toBe(
			'Pick a value'
		);

		expect(getStepKindMeta({ stepType: 'WaitForSignal', actionKey: 'ask_split' }).label).toBe(
			'Ask a person'
		);
		expect(getStepKindMeta({ stepType: 'WaitForSignal' }).label).toBe('Wait for a signal');

		const unknown = getStepKindMeta({ stepType: 'CustomWebhook' });
		expect(unknown.label).toBe('Custom webhook');
		expect(unknown.icon).toBe('step');
	});

	it('enforces distinct default failure policies and formats overrides mechanically', () => {
		expect(getStepKindMeta({ stepType: 'Http' }).defaultFailure.maxRetries).toBe(3);
		expect(getStepKindMeta({ stepType: 'Split' }).defaultFailure.maxRetries).toBe(0);

		expect(formatFailurePolicyWords({ id: 's1', stepType: 'Http' })).toBeNull();
		expect(formatFailurePolicyWords({ id: 's1', stepType: 'Http', maxRetries: 1 })).toBe(
			'retries once'
		);
		expect(formatFailurePolicyWords({ id: 's1', stepType: 'Http', maxRetries: 0 })).toBe(
			'no retries'
		);
		expect(formatFailurePolicyWords({ id: 's1', stepType: 'Split', maxRetries: 2 })).toBe(
			'2 retries'
		);
	});

	it('exposes fixed helper step types', () => {
		expect(HELPER_STEP_TYPES.has('CurrentTimestamp')).toBe(true);
		expect(HELPER_STEP_TYPES.has('FormatString')).toBe(true);
		expect(HELPER_STEP_TYPES.has('Http')).toBe(false);
	});

	it('formats Rule-2 step summaries, conditions, mappings, and searches palette items', () => {
		expect(formatStepSummary({ id: 's1', stepType: 'Table', action: 'query' })).toBe('Query');

		expect(
			formatStepSummary(
				{ id: 's2', stepType: 'Split', items: { type: 'reference', stepId: 's1', path: 'rows' } },
				{ stepNames: { s1: 'Find unanalyzed jobs' } }
			)
		).toBe('each item of Find unanalyzed jobs › rows');

		expect(
			formatStepSummary(
				{ id: 's3', stepType: 'EmbedWorkflow', workflowId: 'wf_inv', pinnedVersion: 12 },
				{
					workflows: [{ id: 'wf_inv', name: 'Create invoice' } as never],
					workflowVersions: { wf_inv: 14 }
				}
			)
		).toBe('Create invoice · v12 · newer v14 exists');

		expect(
			formatConditionSummary({
				logic: 'and',
				rules: [
					{
						fact: { type: 'reference', stepId: 's1', path: 'fit_score' },
						op: 'gte',
						value: { type: 'immediate', value: 9 }
					}
				]
			})
		).toBe('fit_score ≥ 9');

		expect(
			formatMappingValueWords({ type: 'reference', stepId: 's1', path: 'rows' }, { s1: 'Jobs' })
		).toBe('Jobs › rows');

		const items = searchPaletteItems(
			'slack',
			[{ id: 'c_slack', title: 'Slack', app: 'Slack' } as never],
			[]
		);
		expect(items.some((i) => i.stepType === 'Slack')).toBe(true);
	});
});
