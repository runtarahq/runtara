import { describe, expect, it } from 'vitest';
import type { ExecutionPlan } from '#lib/api/types.js';
import { ASK_PERSON_PLANS } from './ask-person.fixtures.js';
import {
	addFactFromScopeEntry,
	applyDraftQuestionResponse,
	bracketLabelForEntry,
	bracketTextToMappingValue,
	bracketToMustacheText,
	buildLocalPreviewDecision,
	buildPreviewQuestionRequest,
	canPublishAskPerson,
	collectRunValueTokens,
	compileAskPersonToPlan,
	createDefaultManualDraft,
	decompileAskPerson,
	deriveActionKey,
	ensureAskSwitchStep,
	formatAssigneeSummary,
	formatWithinLabel,
	getAskPersonBranches,
	insertBracketToken,
	isTargetOwnedByAskStep,
	listUnusedFactTokens,
	mappingValueToBracketText,
	maskPublishQuestion,
	mustacheToBracketText,
	parseAskFactNumber,
	switchDraftMode,
	toAskAPersonApiStep,
	validateAskPersonModel
} from './ask-person.js';
import { analyzePlan, availableValuesAt, type AvailableValueScope } from './graph.js';
import { collectStepDiagnostics } from './values.js';

function getAcmePlan(workflowName: string): { workflowId: string; plan: ExecutionPlan } {
	const entry = ASK_PERSON_PLANS[workflowName];
	if (!entry) throw new Error(`Missing plan: ${workflowName}`);
	return { workflowId: entry.workflowId, plan: structuredClone(entry.plan) };
}

function makeDuplicateLabelScope(): AvailableValueScope {
	const entries = [
		{
			key: '__input.order_id',
			stepId: '__input',
			path: 'order_id',
			label: 'Order',
			sourceLabel: 'Workflow input',
			type: 'string',
			guaranteed: true,
			previewValue: '#1042',
			scopeKind: 'input' as const
		},
		{
			key: '__input.extra_shipping',
			stepId: '__input',
			path: 'extra_shipping',
			label: 'Extra shipping',
			sourceLabel: 'Workflow input',
			type: 'number',
			guaranteed: true,
			previewValue: 6.9,
			scopeKind: 'input' as const
		},
		{
			key: 'step-a.status',
			stepId: 'step-a',
			path: 'status',
			label: 'Status',
			sourceLabel: 'Check warehouse',
			type: 'string',
			guaranteed: true,
			previewValue: 'open',
			scopeKind: 'step' as const
		},
		{
			key: 'step-b.status',
			stepId: 'step-b',
			path: 'status',
			label: 'Status',
			sourceLabel: 'Read shipping',
			type: 'string',
			guaranteed: true,
			previewValue: 'delayed',
			scopeKind: 'step' as const
		}
	];
	return { entries, byStepId: new Map() };
}

describe('ask-person DSL compiler & domain model', () => {
	it('translates between [Bracket], {{stepId.path}}, and MappingValue with duplicate disambiguation', () => {
		const scope = makeDuplicateLabelScope();

		expect(bracketLabelForEntry(scope.entries[0], scope)).toBe('Order');
		expect(bracketLabelForEntry(scope.entries[2], scope)).toBe('Check warehouse › Status');
		expect(bracketLabelForEntry(scope.entries[3], scope)).toBe('Read shipping › Status');

		expect(mustacheToBracketText('Ship {{__input.order_id}}?', scope)).toBe('Ship [Order]?');
		expect(mustacheToBracketText('State: {{step-b.status}}', scope)).toBe(
			'State: [Read shipping › Status]'
		);

		expect(bracketToMustacheText('Ship [Order] and [Unknown literal]', scope)).toBe(
			'Ship {{__input.order_id}} and [Unknown literal]'
		);

		expect(bracketTextToMappingValue('[Order]', scope)).toEqual({
			type: 'reference',
			stepId: '__input',
			path: 'order_id'
		});
		expect(bracketTextToMappingValue('€[Extra shipping]', scope)).toEqual({
			type: 'template',
			template: '€{{__input.extra_shipping}}'
		});
		expect(bracketTextToMappingValue('in 6 days', scope)).toEqual({
			type: 'immediate',
			value: 'in 6 days'
		});
		// Unscoped manual/run.state tokens stay immediate so values.ts never emits invalid_template_ref
		expect(bracketTextToMappingValue('[CustomStateVar]', scope)).toEqual({
			type: 'immediate',
			value: '[CustomStateVar]'
		});

		expect(
			mappingValueToBracketText({ type: 'reference', stepId: 'step-a', path: 'status' }, scope)
		).toBe('[Check warehouse › Status]');
		expect(
			mappingValueToBracketText({ type: 'template', template: 'Order {{__input.order_id}}' }, scope)
		).toBe('Order [Order]');
	});

	it('decompiles acme Ask-a-person fixtures (wfSplit, wfPayBill, wfDiscount, wfReturn) accurately', () => {
		const split = getAcmePlan('Split shipments when stock is short');
		const mSplit = decompileAskPerson(split.plan, 'step-ask-split');
		expect(mSplit.started).toBe(true);
		expect(mSplit.actionKey).toBe('ask_split');
		expect(mSplit.mode).toBe('choice');
		expect(mSplit.question).toBe('Ship order [Order] in two parts?');
		expect(mSplit.facts.map((f) => [f.label, f.value])).toEqual([
			['Order', '[Order]'],
			['Customer', '[Customer]'],
			['In stock', '[In stock]'],
			['Back Friday', '[Back Friday]'],
			['Extra shipping', '[Extra shipping]']
		]);
		expect(mSplit.answers.map((a) => [a.value, a.label, a.next])).toEqual([
			['split', 'Split it', 'step-dhl-split'],
			['wait', 'Wait for Friday', 'step-email-wait']
		]);
		expect(mSplit.defaultAnswer).toBe('split');
		expect(mSplit.onWait).toBe('step-notify-warehouse');
		expect(mSplit.within).toBe(21 * 3_600_000);
		expect(mSplit.onTimeout).toBe('remind');
		expect(mSplit.assignee).toEqual({ kind: 'person', personId: 'u_me', name: 'Lena Fischer' });

		const payBill = getAcmePlan('Pay approved vendor bills');
		const mPay = decompileAskPerson(payBill.plan, 'step-ask-pay-bill');
		expect(mPay.answers).toHaveLength(3);
		expect(mPay.facts.find((f) => f.label === 'Due')?.value).toBe('in 6 days');
		expect(mPay.warning).toEqual({
			fact: 'Purchase order',
			op: 'eq',
			value: 'None found',
			text: 'No purchase order matches this bill. The last bill from Nordlicht was €2,150.'
		});

		const ret = getAcmePlan('Approve return requests');
		const mRet = decompileAskPerson(ret.plan, 'step-ask-return');
		expect(mRet.started).toBe(true);
		expect(mRet.switchStepId).toBeNull();
		expect(mRet.fallbackNext).toBe('finish-done');
		expect(mRet.facts.map((f) => [f.key, f.label])).toEqual([
			['return_reason', 'Return reason'],
			['refund_amount', 'Refund amount'],
			['days_since_delivery', 'Days since delivery']
		]);
		expect(mRet.answers.map((a) => [a.value, a.label])).toEqual([
			['approve', 'Approve'],
			['reject', 'Reject']
		]);
		expect(mRet.assignee).toBeNull();
	});

	it('marks newly created blank WaitForSignal step as unstarted and normalizes {{...}} on decompile', () => {
		const blankPlan: ExecutionPlan = {
			entryPoint: 'ask_1',
			inputSchema: {
				order_id: { type: 'string', label: 'Order', default: '#1042' }
			},
			steps: {
				ask_1: {
					id: 'ask_1',
					name: 'Ask a person',
					stepType: 'WaitForSignal',
					actionKey: 'ask_ask_1',
					mode: 'choice',
					label: '',
					onTimeout: 'remind',
					responseSchema: {
						decision: {
							type: 'string',
							required: true,
							enum: ['approve', 'reject'],
							enumOptions: [
								{ value: 'approve', label: 'Approve', description: '' },
								{ value: 'reject', label: 'Reject', description: '' }
							]
						}
					}
				}
			}
		};

		const blankModel = decompileAskPerson(blankPlan, 'ask_1');
		expect(blankModel.started).toBe(false);

		const mustachePlan: ExecutionPlan = {
			...blankPlan,
			steps: {
				ask_1: {
					...blankPlan.steps.ask_1,
					label: 'Check {{__input.order_id}}?',
					message: { type: 'template', template: 'Order {{__input.order_id}} is flagged.' }
				}
			}
		};
		const m2 = decompileAskPerson(mustachePlan, 'ask_1');
		expect(m2.started).toBe(true);
		expect(m2.question).toBe('Check [Order]?');
		expect(m2.why).toBe('Order [Order] is flagged.');
	});

	it('enforces immutable actionKey across question renames and Draft it responses', () => {
		const split = getAcmePlan('Split shipments when stock is short');
		const mSplit = decompileAskPerson(split.plan, 'step-ask-split');
		mSplit.question = 'Completely renamed question?';
		mSplit.actionKey = 'attempt_to_overwrite';

		const compiledSplit = compileAskPersonToPlan(split.plan, mSplit);
		expect(compiledSplit.steps['step-ask-split'].actionKey).toBe('ask_split');

		// New uninitialized step derives actionKey once on first non-empty question, then locks
		const freshPlan: ExecutionPlan = {
			entryPoint: 'ask_9',
			steps: {
				ask_9: {
					id: 'ask_9',
					name: 'Ask a person',
					stepType: 'WaitForSignal',
					actionKey: 'ask_ask_9',
					mode: 'choice',
					label: '',
					responseSchema: {
						decision: {
							type: 'string',
							required: true,
							enum: ['approve', 'reject'],
							enumOptions: [
								{ value: 'approve', label: 'Approve' },
								{ value: 'reject', label: 'Reject' }
							]
						}
					}
				}
			}
		};
		const m1 = decompileAskPerson(freshPlan, 'ask_9');
		m1.question = 'Refund damaged lamp?';
		const afterFirst = compileAskPersonToPlan(freshPlan, m1);
		expect(afterFirst.steps.ask_9.actionKey).toBe('ask_refund_damaged_lamp');

		const m2 = decompileAskPerson(afterFirst, 'ask_9');
		m2.question = 'Send replacement instead?';
		const afterSecond = compileAskPersonToPlan(afterFirst, m2);
		expect(afterSecond.steps.ask_9.actionKey).toBe('ask_refund_damaged_lamp');

		// Draft it response must also keep already-committed actionKey
		const drafted = applyDraftQuestionResponse(m2, {
			actionKey: 'ask_from_assistant',
			mode: 'choice',
			question: 'Different drafted question?',
			why: 'Because of damage.',
			facts: [],
			answers: [
				{ value: 'yes', label: 'Yes', effect: null },
				{ value: 'no', label: 'No', effect: null }
			],
			defaultAnswer: null,
			assignee: null,
			within: null,
			onTimeout: 'remind',
			warning: null
		});
		const afterDraft = compileAskPersonToPlan(afterSecond, drafted);
		expect(afterDraft.steps.ask_9.actionKey).toBe('ask_refund_damaged_lamp');
	});

	it('syncs Switch cases, retains removed branch steps as orphans, and keeps shared steps reachable', () => {
		const split = getAcmePlan('Split shipments when stock is short');
		const m = decompileAskPerson(split.plan, 'step-ask-split');

		// Add a 3rd answer
		m.answers.push({ id: 'a3', value: 'cancel', label: 'Cancel order', effect: '', next: null });
		const withThree = compileAskPersonToPlan(split.plan, m);
		expect(withThree.steps['step-route'].cases).toHaveLength(3);
		expect(withThree.steps['step-route'].cases?.[2]).toEqual({
			value: 'cancel',
			label: 'Cancel order',
			next: null
		});

		// Remove the 2nd answer ("Wait for Friday" -> step-email-wait)
		const mRemoved = decompileAskPerson(withThree, 'step-ask-split');
		mRemoved.answers = mRemoved.answers.filter((a) => a.value !== 'wait');
		const afterRemove = compileAskPersonToPlan(withThree, mRemoved);
		expect(afterRemove.steps['step-email-wait']).toBeTruthy();
		const metaAfterRemove = analyzePlan(afterRemove);
		expect(metaAfterRemove.orphanGroups.some((g) => g.stepIds.includes('step-email-wait'))).toBe(
			true
		);

		// Shared downstream step (wfDiscount): removing 1 of 2 cases pointing to step-send-quote keeps it reachable
		const discount = getAcmePlan('Approve partner discounts');
		const mDisc = decompileAskPerson(discount.plan, 'step-ask-discount');
		mDisc.answers = mDisc.answers.slice(0, 1);
		const afterDisc = compileAskPersonToPlan(discount.plan, mDisc);
		expect(analyzePlan(afterDisc).orphanGroups).toHaveLength(0);
		expect(analyzePlan(afterDisc).reachableStepIds.has('step-send-quote')).toBe(true);
	});

	it('lazily creates Switch on wfReturn via ensureAskSwitchStep without losing finish-done', () => {
		const ret = getAcmePlan('Approve return requests');
		const mRet = decompileAskPerson(ret.plan, 'step-ask-return');
		const { plan: withSwitch, switchStepId } = ensureAskSwitchStep(ret.plan, mRet);

		expect(switchStepId).toBe('switch-step-ask-return');
		expect(withSwitch.steps['step-ask-return'].next).toBe(switchStepId);
		expect(withSwitch.steps[switchStepId].stepType).toBe('Switch');
		expect(withSwitch.steps[switchStepId].defaultCase).toBe('finish-done');
		expect(analyzePlan(withSwitch).reachableStepIds.has('finish-done')).toBe(true);
	});

	it('supports choice -> yesno and choice -> form mode switching and orphan retention', () => {
		const split = getAcmePlan('Split shipments when stock is short');
		const m = decompileAskPerson(split.plan, 'step-ask-split');

		const mYesNo = switchDraftMode(m, 'yesno');
		const planYesNo = compileAskPersonToPlan(split.plan, mYesNo);
		expect(planYesNo.steps['step-ask-split'].responseSchema?.decision.type).toBe('boolean');
		expect(planYesNo.steps['step-route'].cases?.map((c) => c.value)).toEqual([true, false]);
		expect(analyzePlan(planYesNo).orphanGroups.length).toBeGreaterThan(0);

		const mForm = switchDraftMode(m, 'form');
		const planForm = compileAskPersonToPlan(split.plan, mForm);
		expect(planForm.steps['step-ask-split'].mode).toBe('form');
		expect(planForm.steps['step-route']).toBeUndefined();
		expect(planForm.steps['step-ask-split'].next).toBe('finish-done');
		expect(planForm.steps['step-dhl-split']).toBeTruthy();
		expect(analyzePlan(planForm).orphanGroups.length).toBeGreaterThan(0);
	});

	it('clones safely with Proxy inputs (zero structuredClone) and produces clean MappingValues', () => {
		const split = getAcmePlan('Split shipments when stock is short');
		const m = decompileAskPerson(split.plan, 'step-ask-split');
		m.why = '[In stock] delayed; custom [ManualVar]';
		m.facts.push({ id: 'f_manual', key: 'manual', label: 'Manual', value: '[ManualVar]' });

		const proxiedPlan = new Proxy(split.plan, {});
		const proxiedModel = new Proxy(m, {});
		const compiled = compileAskPersonToPlan(proxiedPlan, proxiedModel);

		expect(compiled).not.toBe(split.plan);
		expect(compiled.steps['step-ask-split'].context?.manual).toEqual({
			type: 'immediate',
			value: '[ManualVar]'
		});
		const scope = availableValuesAt(compiled, 'step-ask-split');
		const diags = collectStepDiagnostics(compiled.steps['step-ask-split'], compiled, { scope });
		expect(diags.filter((d) => d.code === 'invalid_template_ref')).toHaveLength(0);
	});

	it('validates Ask a person rules, builds local preview with warnings, and formats helpers', () => {
		const manual = createDefaultManualDraft('ask_1', 'ask_ask_1');
		expect(canPublishAskPerson(manual)).toBe(false);
		expect(validateAskPersonModel(manual).map((p) => p.code)).toContain('missing_question');

		manual.question = 'Ship order [Order]?';
		expect(canPublishAskPerson(manual)).toBe(true);

		manual.answers = [{ id: 'a1', value: 'only', label: 'Only one', effect: '', next: null }];
		expect(canPublishAskPerson(manual)).toBe(false);
		expect(validateAskPersonModel(manual).map((p) => p.code)).toContain('too_few_answers');

		const formModel = switchDraftMode(manual, 'form');
		expect(canPublishAskPerson(formModel)).toBe(true);
		formModel.formFields = [];
		expect(validateAskPersonModel(formModel).map((p) => p.code)).toContain('empty_form');

		// Caret insertion
		expect(insertBracketToken('Ship order  now?', 11, 11, 'Order')).toEqual({
			nextText: 'Ship order [Order] now?',
			nextCaret: 18
		});

		// Preview & warning evaluation
		const payBill = getAcmePlan('Pay approved vendor bills');
		const mPay = decompileAskPerson(payBill.plan, 'step-ask-pay-bill');
		const scope = availableValuesAt(payBill.plan, 'step-ask-pay-bill');
		const preview = buildLocalPreviewDecision({
			model: mPay,
			plan: payBill.plan,
			scope,
			workflowId: payBill.workflowId,
			workflowName: 'Pay approved vendor bills',
			spaceId: 'sp_fin',
			spacePath: 'Finance'
		});
		expect(preview.decision.question).toBe("Pay Nordlicht Leuchten GmbH's bill of 4820?");
		expect(preview.decision.warning).toBe(
			'No purchase order matches this bill. The last bill from Nordlicht was €2,150.'
		);

		const req = buildPreviewQuestionRequest(mPay, 'run_1');
		expect(req.instanceId).toBe('run_1');
		expect(req.step.warning?.op).toBe('eq');

		// Helpers
		expect(maskPublishQuestion('Ship order [Order] in two parts?')).toBe(
			'Ship order … in two parts?'
		);
		expect(formatAssigneeSummary(null)).toBe('anyone');
		expect(formatAssigneeSummary({ kind: 'team', teamId: 't1', teamName: 'Fulfilment' })).toBe(
			'the Fulfilment team'
		);
		expect(formatAssigneeSummary({ kind: 'team', teamId: 't2', teamName: 'Fulfilment team' })).toBe(
			'the Fulfilment team'
		);
		expect(formatWithinLabel(4 * 3_600_000)).toBe('4 hours');
		expect(formatWithinLabel(null)).toBe('No limit');
		expect(deriveActionKey('Ship order [Order] in two parts?')).toBe('ask_ship_order_in_two_parts');

		const split = getAcmePlan('Split shipments when stock is short');
		const splitScope = availableValuesAt(split.plan, 'step-ask-split');
		const tokens = collectRunValueTokens(splitScope, null);
		expect(tokens.map((t) => t.label)).toContain('Order');
		const mSplit = decompileAskPerson(split.plan, 'step-ask-split');
		expect(listUnusedFactTokens(mSplit.facts, splitScope, null).map((u) => u.label)).not.toContain(
			'Order'
		);
		const reducedFacts = mSplit.facts.slice(1);
		const unused = listUnusedFactTokens(reducedFacts, splitScope, null);
		const orderTok = unused.find((u) => u.label === 'Order')!;
		expect(orderTok).toBeTruthy();
		const restoredFacts = addFactFromScopeEntry(reducedFacts, orderTok, splitScope);
		expect(restoredFacts[restoredFacts.length - 1].value).toBe('[Order]');

		const branches = getAskPersonBranches(split.plan, 'step-ask-split');
		expect(branches.switchStepId).toBe('step-route');
		expect(branches.branches).toHaveLength(2);
		expect(
			isTargetOwnedByAskStep(split.plan, 'step-ask-split', {
				kind: 'on-wait',
				fromStepId: 'step-ask-split'
			})
		).toBe(true);
		expect(
			isTargetOwnedByAskStep(split.plan, 'step-ask-split', {
				kind: 'step-next',
				fromStepId: 'step-dhl-split'
			})
		).toBe(true);
		expect(
			isTargetOwnedByAskStep(split.plan, 'step-ask-split', {
				kind: 'step-next',
				fromStepId: 'step-1'
			})
		).toBe(false);
	});

	it('preserves blank answer labels across compile/decompile round-trip, handles form before-finish-copy, supports allowRederiveActionKey, and ignores empty gt thresholds', () => {
		// Defect 3: choice & yesno blank labels survive round-trip and fail validation
		const split = getAcmePlan('Split shipments when stock is short');
		const mChoice = decompileAskPerson(split.plan, 'step-ask-split');
		mChoice.answers[0].label = '';
		mChoice.answers[1].label = '';
		const compiledChoice = compileAskPersonToPlan(split.plan, mChoice);
		const roundChoice = decompileAskPerson(compiledChoice, 'step-ask-split');
		expect(roundChoice.answers.map((a) => a.label)).toEqual(['', '']);
		expect(validateAskPersonModel(roundChoice).map((p) => p.code)).toContain('too_few_answers');

		const mYesNo = switchDraftMode(decompileAskPerson(split.plan, 'step-ask-split'), 'yesno');
		mYesNo.answers[0].label = '';
		const compiledYesNo = compileAskPersonToPlan(split.plan, mYesNo);
		const roundYesNo = decompileAskPerson(compiledYesNo, 'step-ask-split');
		expect(roundYesNo.answers[0].label).toBe('');
		expect(validateAskPersonModel(roundYesNo).map((p) => p.code)).toContain('too_few_answers');

		// Defect 4: allowRederiveActionKey updates across char-by-char edits, then locks once false
		const freshPlan: ExecutionPlan = {
			entryPoint: 'ask_9',
			steps: {
				ask_9: {
					id: 'ask_9',
					name: 'Ask a person',
					stepType: 'WaitForSignal',
					actionKey: 'ask_ask_9',
					mode: 'choice',
					label: ''
				}
			}
		};
		let curPlan = freshPlan;
		let curModel = decompileAskPerson(curPlan, 'ask_9');
		for (const partial of ['R', 'Re', 'Ref', 'Refund damaged lamp?']) {
			curModel = { ...curModel, question: partial };
			curPlan = compileAskPersonToPlan(curPlan, curModel, undefined, {
				allowRederiveActionKey: true
			});
			curModel = { ...curModel, actionKey: curPlan.steps.ask_9.actionKey ?? '' };
		}
		expect(curPlan.steps.ask_9.actionKey).toBe('ask_refund_damaged_lamp');
		const lockedPlan = compileAskPersonToPlan(curPlan, {
			...curModel,
			question: 'Changed later?'
		});
		expect(lockedPlan.steps.ask_9.actionKey).toBe('ask_refund_damaged_lamp');

		// Defect 5: form mode before-finish-copy is owned by Ask step
		const ret = getAcmePlan('Approve return requests');
		const mForm = switchDraftMode(decompileAskPerson(ret.plan, 'step-ask-return'), 'form');
		const formPlan = compileAskPersonToPlan(ret.plan, mForm);
		expect(
			isTargetOwnedByAskStep(formPlan, 'step-ask-return', {
				kind: 'before-finish-copy',
				fromStepId: 'step-ask-return',
				edgeSlot: { kind: 'next' },
				finishStepId: 'finish-done'
			})
		).toBe(true);

		// Defect 6: empty gt/gte/lt/lte threshold does not fire warning locally
		const manual = createDefaultManualDraft('ask_1', 'ask_1');
		manual.question = 'Check?';
		manual.facts = [{ id: 'f1', key: 'extra', label: 'Extra', value: '100' }];
		for (const op of ['gt', 'gte', 'lt', 'lte'] as const) {
			manual.warning = { fact: 'Extra', op, value: '', text: 'Warn' };
			const preview = buildLocalPreviewDecision({
				model: manual,
				plan: { entryPoint: 'ask_1', steps: {} },
				scope: { entries: [], byStepId: new Map() },
				workflowId: 'wf_1',
				workflowName: 'WF',
				spaceId: 'sp_1',
				spacePath: 'Ops'
			});
			expect(preview.decision.warning).toBeNull();
		}
	});

	it('collectRunValueTokens deduplicates custom-labeled inputSchema keys against runDetail.inputs by seenKeys (A7)', () => {
		const plan: ExecutionPlan = {
			entryPoint: 'ask_1',
			inputSchema: {
				min_buffer_days: { type: 'number', label: 'Buffer days' }
			},
			steps: {
				ask_1: {
					id: 'ask_1',
					name: 'Ask a person',
					stepType: 'WaitForSignal',
					actionKey: 'ask_buffer',
					mode: 'choice'
				}
			}
		};
		const scope = availableValuesAt(plan, 'ask_1');
		const runDetail = {
			inputs: {
				min_buffer_days: 5,
				extra_flag: true
			},
			state: {
				state_note: 'ready'
			}
		} as unknown as Parameters<typeof collectRunValueTokens>[1];

		const tokens = collectRunValueTokens(scope, runDetail);
		expect(tokens.filter((t) => t.key === '__input.min_buffer_days')).toHaveLength(1);
		expect(tokens.map((t) => t.label)).toContain('Buffer days');
		expect(tokens.map((t) => t.label)).not.toContain('Min buffer days');
		expect(tokens.map((t) => t.label)).toContain('Extra flag');
		expect(tokens.map((t) => t.label)).toContain('State note');
	});

	it('rejects non-numeric gt/gte/lt/lte fallback, empty neq/eq/contains thresholds, and malformed currency while parsing negative currencies', () => {
		expect(parseAskFactNumber('-€50.00')).toBe(-50);
		expect(parseAskFactNumber('€-50.00')).toBe(-50);
		expect(parseAskFactNumber('€4,820.00')).toBe(4820);
		expect(parseAskFactNumber('1€00')).toBeNull();
		expect(parseAskFactNumber('NaN')).toBeNull();
		expect(parseAskFactNumber('9 USD')).toBeNull();
		expect(parseAskFactNumber('')).toBeNull();

		const previewFor = (
			factVal: string,
			op: 'gt' | 'gte' | 'lt' | 'lte' | 'eq' | 'neq' | 'contains' | 'exists',
			threshold: string
		) => {
			const manual = createDefaultManualDraft('ask_1', 'ask_1');
			manual.question = 'Check?';
			manual.facts = [{ id: 'f1', key: 'amount', label: 'Amount', value: factVal }];
			manual.warning = { fact: 'Amount', op, value: threshold, text: 'Warning fired' };
			return buildLocalPreviewDecision({
				model: manual,
				plan: { entryPoint: 'ask_1', steps: {} },
				scope: { entries: [], byStepId: new Map() },
				workflowId: 'wf_1',
				workflowName: 'WF',
				spaceId: 'sp_1',
				spacePath: 'Ops'
			});
		};

		// Non-numeric operands never fire numeric operators via UTF-16 string comparison
		for (const op of ['gt', 'gte', 'lt', 'lte'] as const) {
			expect(previewFor('NaN', op, '5').decision.warning).toBeNull();
			expect(previewFor('9 USD', op, '10').decision.warning).toBeNull();
			expect(previewFor('10', op, 'abc').decision.warning).toBeNull();
		}

		// Empty threshold does not fire eq/neq/contains; exists still fires on '0'
		for (const op of ['neq', 'eq', 'contains'] as const) {
			expect(previewFor('0', op, '').decision.warning).toBeNull();
			expect(previewFor('', op, '   ').decision.warning).toBeNull();
		}
		expect(previewFor('0', 'exists', '').decision.warning).toBe('Warning fired');

		// Negative currency extraction & numeric comparison
		const negBefore = previewFor('-€50.00', 'lt', '0');
		expect(negBefore.decision.factValues.amount).toBe(-50);
		expect(negBefore.decision.warning).toBe('Warning fired');

		const negAfter = previewFor('€-50.00', 'lt', '0');
		expect(negAfter.decision.factValues.amount).toBe(-50);
		expect(negAfter.decision.warning).toBe('Warning fired');

		// Malformed mid-string currency stays string and does not match gt '50'
		const malformed = previewFor('1€00', 'gt', '50');
		expect(malformed.decision.factValues.amount).toBe('1€00');
		expect(malformed.decision.warning).toBeNull();

		// Formatted currency facts match `contains` against displayed string while keeping numeric factValues
		const currencyContainsSymbol = previewFor('€4,820.00', 'contains', '€');
		expect(currencyContainsSymbol.decision.factValues.amount).toBe(4820);
		expect(currencyContainsSymbol.decision.warning).toBe('Warning fired');

		const currencyContainsComma = previewFor('€4,820.00', 'contains', '4,820');
		expect(currencyContainsComma.decision.factValues.amount).toBe(4820);
		expect(currencyContainsComma.decision.warning).toBe('Warning fired');
	});

	it('preserves raw numeric-looking contains threshold strings across local preview, toAskAPersonApiStep, buildPreviewQuestionRequest, and compileAskPersonToPlan', () => {
		const cases = [
			{ factValue: '€4,820.50', pattern: '00' },
			{ factValue: '123', pattern: '01' },
			{ factValue: '12.5', pattern: '12.50' }
		];

		for (const { factValue, pattern } of cases) {
			const manual = createDefaultManualDraft('ask_1', 'ask_1');
			manual.question = 'Check pattern?';
			manual.facts = [{ id: 'f1', key: 'amount', label: 'Amount', value: factValue }];
			manual.warning = { fact: 'Amount', op: 'contains', value: pattern, text: 'Warning fired' };

			// 1. Synchronous local preview stays null
			const local = buildLocalPreviewDecision({
				model: manual,
				plan: { entryPoint: 'ask_1', steps: {} },
				scope: { entries: [], byStepId: new Map() },
				workflowId: 'wf_1',
				workflowName: 'WF',
				spaceId: 'sp_1',
				spacePath: 'Ops'
			});
			expect(local.decision.warning).toBeNull();

			// 2. API step & preview request preserve verbatim string
			const apiStep = toAskAPersonApiStep(manual);
			expect(apiStep.warning?.value).toBe(pattern);
			expect(typeof apiStep.warning?.value).toBe('string');

			const previewReq = buildPreviewQuestionRequest(manual);
			expect(previewReq.step.warning?.value).toBe(pattern);
			expect(typeof previewReq.step.warning?.value).toBe('string');

			// 3. Compiled workflow plan preserves verbatim string
			const basePlan: ExecutionPlan = {
				entryPoint: 'ask_1',
				steps: {
					ask_1: {
						id: 'ask_1',
						name: 'Ask a person',
						stepType: 'WaitForSignal',
						actionKey: 'ask_1',
						mode: 'choice'
					}
				}
			};
			const compiled = compileAskPersonToPlan(basePlan, manual);
			const compiledWarning = compiled.steps.ask_1.warning as { value?: unknown } | undefined;
			expect(compiledWarning?.value).toBe(pattern);
			expect(typeof compiledWarning?.value).toBe('string');
		}

		// Non-contains numeric operators still coerce numeric strings via parseWarningValue
		const eqModel = createDefaultManualDraft('ask_1', 'ask_1');
		eqModel.question = 'Check eq?';
		eqModel.facts = [{ id: 'f1', key: 'amount', label: 'Amount', value: '12.50' }];
		eqModel.warning = { fact: 'Amount', op: 'eq', value: '12.50', text: 'Warning fired' };
		expect(toAskAPersonApiStep(eqModel).warning?.value).toBe(12.5);
	});
});
