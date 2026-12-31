import { describe, expect, it } from 'vitest';
import type {
	ConnectionSummary,
	ExecutionPlan,
	RunDetail,
	RunStep,
	StepTypeSchema
} from '#lib/api/types.js';
import { availableValuesAt } from './graph.js';
import {
	buildStepNamesMap,
	clonePlain,
	collectStepDiagnostics,
	createSlotCache,
	findRunStep,
	insertTemplateToken,
	lookupPreviewValue,
	normalizeMappingForSave,
	parseTemplateSegments,
	resolveConnectionDisplay,
	resolveReference,
	switchSlotMode,
	updateReferenceMetadata,
	validateMappingSlot,
	walkJsonPath
} from './values.js';

function makePlan(): ExecutionPlan {
	return {
		entryPoint: 's1',
		inputSchema: {
			warehouse: { type: 'string', label: 'Warehouse', default: 'Leipzig' },
			min_qty: { type: 'integer', label: 'Min qty', default: 5 }
		},
		steps: {
			s1: {
				id: 's1',
				name: 'Read stock',
				stepType: 'Table',
				outputSchema: {
					rows: { type: 'array', label: 'Rows' }
				},
				outputs: {
					rows: {
						type: 'immediate',
						value: [{ sku: 'LMP-01', qty: 4 }]
					}
				},
				next: 'cond'
			},
			cond: {
				id: 'cond',
				name: 'Needs reorder?',
				stepType: 'Condition',
				onTrue: 'vip_branch',
				onFalse: 'std_branch'
			},
			vip_branch: {
				id: 'vip_branch',
				name: 'Lookup VIP',
				stepType: 'Http',
				outputSchema: {
					vipCode: { type: 'string', label: 'VIP code' }
				},
				next: 'notify'
			},
			std_branch: {
				id: 'std_branch',
				name: 'Standard prep',
				stepType: 'Transform',
				next: 'notify'
			},
			notify: {
				id: 'notify',
				name: 'Notify Slack',
				stepType: 'Slack',
				next: 'done'
			},
			done: {
				id: 'done',
				name: 'Done',
				stepType: 'Finish'
			}
		}
	};
}

function makeRunDetail(): RunDetail {
	return {
		id: 'run_1',
		workflowId: 'wf_1',
		workflowName: 'Test',
		spaceId: 'sp_1',
		spacePath: 'Operations',
		startedBy: 'Schedule',
		startedAt: '2026-11-27T10:00:00Z',
		durationMs: 120,
		status: 'completed',
		statusText: 'Finished',
		decisionId: null,
		runLabel: 'Run 1',
		version: 1,
		startedByAt: '2026-11-27T10:00:00Z',
		failedStep: null,
		retriedAt: null,
		retriedFromStep: null,
		parentInstanceId: null,
		executionPhase: null,
		suspensionReason: null,
		terminationType: null,
		queueDurationSeconds: null,
		processingOverheadSeconds: null,
		maxMemoryMb: null,
		guestOutput: null,
		state: null,
		stateUpdatedAt: null,
		inputs: { warehouse: 'Munich', min_qty: 10 }
	};
}

function makeRunSteps(): RunStep[] {
	return [
		{
			stepId: 's1',
			number: 1,
			stepName: 'Read stock',
			stepType: 'Table',
			kindLabel: 'Use a table',
			named: true,
			status: 'completed',
			startedAt: '2026-11-27T10:00:00Z',
			durationMs: 25,
			inputs: null,
			outputs: { rows: [{ sku: 'LMP-01', qty: 4 }] },
			error: null,
			connection: null,
			attempts: []
		},
		{
			stepId: 'other_id',
			number: 3,
			stepName: 'Lookup VIP',
			stepType: 'Http',
			kindLabel: 'HTTP request',
			named: true,
			status: 'completed',
			startedAt: '2026-11-27T10:00:01Z',
			durationMs: 40,
			inputs: null,
			outputs: { vipCode: 'VIP-99' },
			error: null,
			connection: null,
			attempts: []
		}
	];
}

describe('editor values domain', () => {
	it('walks nested dot and bracket paths including rows.0.qty', () => {
		const data = {
			rows: [
				{ sku: 'A', qty: 4 },
				{ sku: 'B', qty: 12 }
			]
		};
		expect(walkJsonPath(data, 'rows.0.qty')).toEqual({ found: true, value: 4 });
		expect(walkJsonPath(data, 'rows[1].sku')).toEqual({ found: true, value: 'B' });
		expect(walkJsonPath(data, 'rows.5.qty')).toEqual({ found: false, value: undefined });
	});

	it('resolves RunStep by stepId, stepName, and 1-based number fallback', () => {
		const plan = makePlan();
		const steps = makeRunSteps();
		expect(findRunStep(plan, 's1', steps)?.stepId).toBe('s1');
		expect(findRunStep(plan, 'vip_branch', steps)?.stepName).toBe('Lookup VIP');
	});

	it('resolves references across all modes, propagates mayBeMissing, and interpolates templates', () => {
		const plan = makePlan();
		const runDetail = makeRunDetail();
		const previewSteps = makeRunSteps();
		const scope = availableValuesAt(plan, 'notify', previewSteps, runDetail);
		const stepNames = buildStepNamesMap(plan);
		const ctx = { plan, scope, stepNames, previewSteps, runDetail };

		// Nested path rows.0.qty
		const nested = resolveReference({ type: 'reference', stepId: 's1', path: 'rows.0.qty' }, ctx);
		expect(nested.exists).toBe(true);
		expect(nested.inScope).toBe(true);
		expect(nested.mayBeMissing).toBe(false);
		expect(nested.previewValue).toBe(4);
		expect(nested.resolvedType).toBe('integer');

		// Partial branch reference -> mayBeMissing = true
		const partial = resolveReference(
			{ type: 'reference', stepId: 'vip_branch', path: 'vipCode' },
			ctx
		);
		expect(partial.exists).toBe(true);
		expect(partial.inScope).toBe(true);
		expect(partial.mayBeMissing).toBe(true);
		expect(partial.previewValue).toBe('VIP-99');

		// Template interpolation with {{stepId.path}} and [Bracket]
		const tmplPreview = lookupPreviewValue(
			{ type: 'template', template: 'Warehouse {{__input.warehouse}}: {{s1.rows.0.sku}}' },
			ctx
		);
		expect(tmplPreview).toEqual({ found: true, value: 'Warehouse Munich: LMP-01' });

		// Fallback default on reference when preview value is missing
		const withDefault = lookupPreviewValue(
			{ type: 'reference', stepId: '__input', path: 'warehouse', default: 'Berlin' },
			{ plan, scope, stepNames }
		);
		expect(withDefault.found).toBe(true);
	});

	it('validates required_empty (red), removed_reference (red), out_of_scope (red), and type_mismatch (amber)', () => {
		const plan = makePlan();
		const scopeAtCond = availableValuesAt(plan, 'cond');
		const scopeAtNotify = availableValuesAt(plan, 'notify');
		const stepNames = buildStepNamesMap(plan);

		// Required empty -> red error
		const emptyCheck = validateMappingSlot(undefined, {
			plan,
			scope: scopeAtNotify,
			required: true,
			fieldLabel: 'Channel'
		});
		expect(emptyCheck.valid).toBe(false);
		expect(emptyCheck.severity).toBe('error');
		expect(emptyCheck.issues[0]?.code).toBe('required_empty');

		// Removed step reference -> red error
		const missingStep = validateMappingSlot(
			{ type: 'reference', stepId: 'deleted_step', path: 'id' },
			{ plan, scope: scopeAtNotify, stepNames }
		);
		expect(missingStep.valid).toBe(false);
		expect(missingStep.severity).toBe('error');
		expect(missingStep.issues[0]?.code).toBe('removed_reference');

		// Removed field on existing step -> red error
		const removedField = validateMappingSlot(
			{ type: 'reference', stepId: 's1', path: 'missing_col' },
			{ plan, scope: scopeAtNotify, stepNames }
		);
		expect(removedField.valid).toBe(false);
		expect(removedField.issues[0]?.code).toBe('removed_reference');

		// Out of scope reference (cond referencing vip_branch downstream) -> red error
		const outOfScope = validateMappingSlot(
			{ type: 'reference', stepId: 'vip_branch', path: 'vipCode' },
			{ plan, scope: scopeAtCond, stepNames }
		);
		expect(outOfScope.valid).toBe(false);
		expect(outOfScope.issues[0]?.code).toBe('out_of_scope_reference');

		// Type mismatch -> amber warning naming both types
		const mismatch = validateMappingSlot(
			{ type: 'reference', stepId: '__input', path: 'warehouse' },
			{ plan, scope: scopeAtNotify, stepNames, expectedType: 'integer' }
		);
		expect(mismatch.valid).toBe(true);
		expect(mismatch.severity).toBe('warning');
		expect(mismatch.issues[0]?.code).toBe('type_mismatch');
		expect(mismatch.issues[0]?.message).toContain('whole number');
		expect(mismatch.issues[0]?.message).toContain('text');

		// Template invalid token -> red error
		const badTmpl = validateMappingSlot(
			{ type: 'template', template: 'Hi {{nope.field}}' },
			{ plan, scope: scopeAtNotify, stepNames }
		);
		expect(badTmpl.valid).toBe(false);
		expect(badTmpl.issues[0]?.code).toBe('invalid_template_ref');
	});

	it('retains prior mode values across switchSlotMode and strips empty metadata on save', () => {
		const refVal = { type: 'reference' as const, stepId: '__input', path: 'warehouse' };
		const cache0 = createSlotCache(refVal);

		const toImm = switchSlotMode(refVal, 'immediate', cache0, {
			type: 'string',
			default: 'Berlin'
		});
		expect(toImm.value).toEqual({ type: 'immediate', value: 'Berlin' });

		const editedImm = { type: 'immediate' as const, value: 'Hamburg' };
		const backToRef = switchSlotMode(editedImm, 'reference', toImm.cache);
		expect(backToRef.value).toEqual(refVal);

		const backToImm = switchSlotMode(backToRef.value, 'immediate', backToRef.cache);
		expect(backToImm.value).toEqual(editedImm);

		const updatedMeta = updateReferenceMetadata(refVal, { default: 'Leipzig', typeHint: 'string' });
		expect(updatedMeta).toEqual({
			type: 'reference',
			stepId: '__input',
			path: 'warehouse',
			default: 'Leipzig',
			typeHint: 'string'
		});
		const clearedMeta = updateReferenceMetadata(updatedMeta, { default: '', typeHint: '' });
		expect(clearedMeta).toEqual(refVal);
		expect(normalizeMappingForSave({ ...refVal, default: '', typeHint: '' })).toEqual(refVal);
	});

	it('parses template segments, inserts tokens, resolves connectionRef, and collects step diagnostics', () => {
		const plan = makePlan();
		const scope = availableValuesAt(plan, 'notify', makeRunSteps(), makeRunDetail());
		const stepNames = buildStepNamesMap(plan);

		const inserted = insertTemplateToken('Order ', 6, { stepId: '__input', path: 'warehouse' });
		expect(inserted.template).toBe('Order {{__input.warehouse}}');

		const segs = parseTemplateSegments(
			'From {{__input.warehouse}} / {{vip_branch.vipCode}} / {{gone.x}}',
			scope,
			stepNames,
			plan
		);
		const refs = segs.filter((s) => s.kind === 'ref');
		expect(refs).toHaveLength(3);
		expect(refs[0].missing).toBe(false);
		expect(refs[1].mayBeMissing).toBe(true);
		expect(refs[2].missing).toBe(true);

		const connections: ConnectionSummary[] = [
			{
				id: 'c_slack',
				title: 'Acme Slack',
				app: 'Slack',
				spaceId: 'sp_1',
				spacePath: 'Operations',
				tags: [],
				shares: [],
				owner: null,
				usedBy: 1,
				credentials: 'OAuth',
				health: { tone: 'ok', text: 'Connected' },
				needsAttention: false,
				status: 'ACTIVE',
				validUntil: null
			}
		];
		const connDisp = resolveConnectionDisplay(
			{ connectionRef: { type: 'immediate', value: 'c_slack' } },
			connections,
			{ plan, scope, stepNames }
		);
		expect(connDisp.mode).toBe('ref');
		expect(connDisp.resolvedConnection?.id).toBe('c_slack');

		const diags = collectStepDiagnostics(
			{
				id: 'notify',
				name: 'Notify',
				stepType: 'Slack',
				inputMapping: {
					channel: { type: 'reference', stepId: 'missing_s', path: 'x' }
				}
			},
			plan,
			{ scope, stepNames }
		);
		expect(diags.some((d) => d.code === 'removed_reference')).toBe(true);
	});

	it('clonePlain deep-clones proxied objects, arrays, Date, Set, Map, and preserves undefined keys', () => {
		const date = new Date('2026-11-27T12:00:00Z');
		const raw = {
			nested: new Proxy({ a: 1, b: undefined as string | undefined }, {}),
			arr: [{ x: 0 }, false],
			when: date,
			tags: new Set(['one', 'two']),
			lookup: new Map([['k', { v: 2 }]])
		};
		const proxied = new Proxy(raw, {});
		const cloned = clonePlain(proxied);

		expect(cloned).toEqual(raw);
		expect(cloned).not.toBe(raw);
		expect(cloned.nested).not.toBe(raw.nested);
		expect(Object.prototype.hasOwnProperty.call(cloned.nested, 'b')).toBe(true);
		expect(cloned.nested.b).toBeUndefined();
		expect(cloned.when).toBeInstanceOf(Date);
		expect(cloned.when).not.toBe(date);
		expect(cloned.when.getTime()).toBe(date.getTime());
		expect(cloned.tags).toBeInstanceOf(Set);
		expect(cloned.tags.has('one')).toBe(true);
		expect(cloned.lookup).toBeInstanceOf(Map);
		expect(cloned.lookup.get('k')).toEqual({ v: 2 });
		expect(() => structuredClone(cloned)).not.toThrow();
	});

	it('keeps reference errors as error even when nonBlockingSchemaErrors is true, and catches null/whitespace required fields', () => {
		const plan = makePlan();
		plan.steps.s_custom = {
			id: 's_custom',
			name: 'Charge card',
			stepType: 'StripeCharge',
			amount: null,
			currency: '   ',
			inputMapping: {
				customer: { type: 'reference', stepId: 'deleted_step', path: 'id' },
				memo: { type: 'template', template: 'Order {{missing_step.num}}' },
				later: { type: 'reference', stepId: 'vip_branch', path: 'vipCode' },
				count: { type: 'reference', stepId: '__input', path: 'warehouse' }
			},
			next: 'done'
		};
		plan.steps.s1.next = 's_custom';

		const scopeAtCond = availableValuesAt(plan, 'cond');
		const stepNames = buildStepNamesMap(plan);
		const schema: StepTypeSchema = {
			stepType: 'StripeCharge',
			label: 'Stripe Charge',
			fields: {
				name: { type: 'string', label: 'Name', required: true },
				amount: { type: 'number', label: 'Amount', required: true },
				currency: { type: 'string', label: 'Currency', required: true },
				customer: { type: 'string', label: 'Customer', required: true },
				memo: { type: 'string', label: 'Memo' },
				later: { type: 'string', label: 'Later' },
				count: { type: 'integer', label: 'Count' }
			}
		};

		const diags = collectStepDiagnostics(plan.steps.s_custom, plan, {
			scope: scopeAtCond,
			stepNames,
			stepTypeSchema: schema,
			nonBlockingSchemaErrors: true
		});

		const removed = diags.find(
			(d) => d.field === 'inputMapping.customer' && d.code === 'removed_reference'
		);
		expect(removed?.severity).toBe('error');

		const invalidTmpl = diags.find(
			(d) => d.field === 'inputMapping.memo' && d.code === 'invalid_template_ref'
		);
		expect(invalidTmpl?.severity).toBe('error');

		const outOfScope = diags.find(
			(d) => d.field === 'inputMapping.later' && d.code === 'out_of_scope_reference'
		);
		expect(outOfScope?.severity).toBe('error');

		// Schema-only errors/warnings stay non-blocking warnings when nonBlockingSchemaErrors is true
		const nullReq = diags.find(
			(d) => d.field === 'inputMapping.amount' && d.code === 'required_empty'
		);
		expect(nullReq?.severity).toBe('warning');

		const wsReq = diags.find(
			(d) => d.field === 'inputMapping.currency' && d.code === 'required_empty'
		);
		expect(wsReq?.severity).toBe('warning');

		const mismatch = diags.find(
			(d) => d.field === 'inputMapping.count' && d.code === 'type_mismatch'
		);
		expect(mismatch?.severity).toBe('warning');
	});

	it('validates optional top-level step[k] MappingValues and emits error for broken references', () => {
		const plan = makePlan();
		plan.steps.s_opt = {
			id: 's_opt',
			name: 'Optional fields step',
			stepType: 'CustomOpt',
			optRef: { type: 'reference', stepId: 'deleted_step', path: 'id' },
			optOutOfScope: { type: 'reference', stepId: 'vip_branch', path: 'vipCode' },
			optTemplate: { type: 'template', template: 'Hi {{gone.field}}' },
			next: 'done'
		};
		plan.steps.s1.next = 's_opt';

		const scopeAtCond = availableValuesAt(plan, 'cond');
		const stepNames = buildStepNamesMap(plan);
		const schema: StepTypeSchema = {
			stepType: 'CustomOpt',
			label: 'Custom Optional',
			fields: {
				name: { type: 'string', label: 'Name', required: true },
				optRef: { type: 'string', label: 'Optional ref', required: false },
				optOutOfScope: { type: 'string', label: 'Optional later', required: false },
				optTemplate: { type: 'string', label: 'Optional template', required: false },
				optOmitted: { type: 'string', label: 'Optional omitted', required: false }
			}
		};

		const diags = collectStepDiagnostics(plan.steps.s_opt, plan, {
			scope: scopeAtCond,
			stepNames,
			stepTypeSchema: schema,
			nonBlockingSchemaErrors: true
		});

		expect(
			diags.find((d) => d.field === 'inputMapping.optRef' && d.code === 'removed_reference')
				?.severity
		).toBe('error');
		expect(
			diags.find(
				(d) => d.field === 'inputMapping.optOutOfScope' && d.code === 'out_of_scope_reference'
			)?.severity
		).toBe('error');
		expect(
			diags.find((d) => d.field === 'inputMapping.optTemplate' && d.code === 'invalid_template_ref')
				?.severity
		).toBe('error');
		expect(diags.some((d) => d.field === 'inputMapping.optOmitted')).toBe(false);
	});
});
