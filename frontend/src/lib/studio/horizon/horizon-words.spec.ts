import { describe, expect, it } from 'vitest';
import {
	formatBindingOrigin,
	formatEffectType,
	indexHorizonByStep,
	resolveEffectTypePath
} from './horizon-words';
import type { EffectType, HorizonPlan } from '../types';

describe('horizon-words', () => {
	it('formats nested EffectType schemas and resolves static keyword paths', () => {
		const orderType: EffectType = {
			type: 'object',
			fields: {
				id: { type: 'string' },
				status: { type: 'string', enumValues: ['paid', 'pending'], nullable: true },
				customer: {
					type: 'object',
					fields: {
						zip: { type: 'string' }
					}
				}
			}
		};

		expect(formatEffectType(orderType)).toBe('object {:id :status :customer}');
		expect(formatEffectType(resolveEffectTypePath(orderType, ['status']))).toBe(
			'string ("paid" | "pending") | nil'
		);
		expect(formatEffectType(resolveEffectTypePath(orderType, ['customer', 'zip']))).toBe('string');
		expect(resolveEffectTypePath(orderType, ['missing'])).toBeNull();
		expect(formatBindingOrigin('step-output')).toBe('step result');
	});

	it('indexes HorizonPlan suspension weights, waves, narrowed bindings, and elided lists by step', () => {
		const plan: HorizonPlan = {
			aheadEnabled: true,
			maxPathDepth: 2,
			branches: [
				{
					id: 0,
					isEachItem: false,
					deferError: false,
					numStates: 4,
					numSlots: 14,
					numBuffers: 1,
					maxLocalPathDepth: 1,
					suspensionPoints: [
						{
							pc: 2,
							kind: 'effect',
							effect: 'wf/delay',
							stepId: 'wait-1',
							liveSlots: ['order:id'],
							liveSlotCount: 13,
							liveBufferCount: 0,
							openGroups: ['wait-1'],
							deadlineDepth: 0
						}
					]
				}
			],
			waves: [
				{
					branch: 0,
					pc: 1,
					kind: 'parallel',
					stepId: 'fanout',
					childBranches: [1, 2],
					overlaps: true,
					blockingEffects: []
				}
			],
			eachBuffers: [{ branch: 0, pc: 3, stepId: 'notify-all', elided: true }],
			narrowedBindings: [
				{ branch: 0, binding: 'order', fields: ['customer.id'], eliminatedSites: 2 }
			],
			budget: {
				maxLiveSlots: 13,
				maxLiveBuffers: 0,
				highLiveSlotThreshold: 12,
				nestedBufferSites: [],
				highLiveSlotSites: [{ branch: 0, pc: 2, stepId: 'wait-1', liveSlots: 13 }]
			},
			diagnostics: []
		};

		const indexed = indexHorizonByStep(plan);
		expect(indexed.get('wait-1')).toMatchObject({ liveSlots: 13, highLiveSlots: true });
		expect(indexed.get('fanout')).toMatchObject({ waveOverlaps: true });
		expect(indexed.get('notify-all')).toMatchObject({ eachBufferElided: true });
		expect(indexed.get('order')).toMatchObject({
			narrowedFields: ['customer.id'],
			narrowedEliminatedSites: 2
		});
	});
});
