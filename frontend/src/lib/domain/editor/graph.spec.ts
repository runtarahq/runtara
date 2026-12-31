import { describe, expect, it } from 'vitest';
import type { ExecutionPlan, RunDetail } from '#lib/api/types.js';
import {
	addBranch,
	addDoneAfter,
	analyzePlan,
	availableValuesAt,
	connectOrphanGroup,
	insertStepOnEdge,
	removeBranch,
	removeOrphanGroup,
	removeStep,
	reorderConditionalPaths
} from './graph';

function branchPlan(): ExecutionPlan {
	return {
		entryPoint: 's1',
		inputSchema: {
			order_id: { type: 'string', label: 'Order ID', default: '#1042' }
		},
		steps: {
			s1: {
				id: 's1',
				name: 'Read order',
				stepType: 'Table',
				outputSchema: { total: { type: 'number', label: 'Order total' } },
				next: 's_helper'
			},
			s_helper: {
				id: 's_helper',
				name: 'Current timestamp',
				stepType: 'CurrentTimestamp',
				next: 's2'
			},
			s2: {
				id: 's2',
				name: 'Over €100?',
				stepType: 'Condition',
				onTrue: 's3',
				onFalse: 'f_done'
			},
			s3: {
				id: 's3',
				name: 'Notify Slack',
				stepType: 'Slack',
				outputSchema: { ts: { type: 'string', label: 'Message ts' } },
				next: 'f_done'
			},
			f_done: {
				id: 'f_done',
				name: 'Done',
				stepType: 'Finish'
			}
		}
	};
}

describe('editor graph analyzer, scoping & mutations', () => {
	it('folds fixed helper steps into host, classifies side-path Condition, and detects shared Finish copies', () => {
		const meta = analyzePlan(branchPlan());
		expect(meta.foldedHelpersByHost.get('s2')?.map((h) => h.id)).toEqual(['s_helper']);
		expect(meta.hostByHelperId.get('s_helper')).toBe('s2');
		expect(meta.branchShapeByStep.get('s2')).toBe('side-path');
		expect(meta.sideArmByConditionId.get('s2')).toBe('onFalse');
		expect(meta.mainPathIds.has('s3')).toBe(true);
		expect(meta.finishCopies.get('f_done')?.totalCopies).toBe(2);
	});

	it('scopes availableValuesAt with guaranteed vs "may be missing" upstream steps and loop variables', () => {
		const plan: ExecutionPlan = {
			entryPoint: 's1',
			inputSchema: { warehouse: { type: 'string', label: 'Warehouse' } },
			steps: {
				s1: {
					id: 's1',
					name: 'Fetch orders',
					stepType: 'Table',
					outputSchema: { rows: { type: 'array', label: 'Rows' } },
					next: 'cond'
				},
				cond: {
					id: 'cond',
					name: 'VIP?',
					stepType: 'Condition',
					onTrue: 'vip_step',
					onFalse: 'std_step'
				},
				vip_step: {
					id: 'vip_step',
					name: 'Lookup VIP',
					stepType: 'Http',
					outputSchema: { vipCode: { type: 'string', label: 'VIP code' } },
					next: 'merge'
				},
				std_step: {
					id: 'std_step',
					name: 'Standard prep',
					stepType: 'Transform',
					next: 'merge'
				},
				merge: {
					id: 'merge',
					name: 'For each row',
					stepType: 'Split',
					loopBody: 'inside_loop'
				},
				inside_loop: {
					id: 'inside_loop',
					name: 'Send message',
					stepType: 'Slack'
				}
			}
		};

		const atInside = availableValuesAt(plan, 'inside_loop');
		const inputEntry = atInside.entries.find((e) => e.key === '__input.warehouse');
		const s1Entry = atInside.entries.find((e) => e.key === 's1.rows');
		const vipEntry = atInside.entries.find((e) => e.key === 'vip_step.vipCode');
		const loopItem = atInside.entries.find((e) => e.path === 'item');

		expect(inputEntry?.guaranteed).toBe(true);
		expect(s1Entry?.guaranteed).toBe(true);
		expect(vipEntry?.guaranteed).toBe(false);
		expect(loopItem?.scopeKind).toBe('loop_item');
	});

	it('handles single-copy vs last-copy shared Finish removal and inserting before one copy', () => {
		const plan = branchPlan();
		const inserted = insertStepOnEdge(
			plan,
			{
				kind: 'before-finish-copy',
				fromStepId: 's2',
				edgeSlot: { kind: 'onFalse' },
				finishStepId: 'f_done'
			},
			{ id: 's_alt', name: 'Log skip', stepType: 'Transform' }
		);
		expect(inserted.plan.steps.s2.onFalse).toBe('s_alt');
		expect(inserted.plan.steps.s_alt.next).toBe('f_done');
		expect(inserted.plan.steps.s3.next).toBe('f_done');

		// Remove one copy -> only removes that edge, keeps f_done
		const removeOne = removeStep(plan, 'f_done', {
			copyTarget: {
				kind: 'before-finish-copy',
				fromStepId: 's2',
				edgeSlot: { kind: 'onFalse' },
				finishStepId: 'f_done'
			}
		});
		expect(removeOne.plan.steps.f_done).toBeDefined();
		expect(removeOne.plan.steps.s2.onFalse).toBeNull();
		expect(removeOne.plan.steps.s3.next).toBe('f_done');

		// Remove last copy without confirmation -> requests confirmation
		const needConfirm = removeStep(removeOne.plan, 'f_done');
		expect(needConfirm.confirmRequired).toEqual({ kind: 'last-finish-copy', stepId: 'f_done' });
		expect(needConfirm.plan.steps.f_done).toBeDefined();

		// Confirm delete -> removes Finish step
		const confirmed = removeStep(removeOne.plan, 'f_done', { confirmDeleteFinish: true });
		expect(confirmed.plan.steps.f_done).toBeUndefined();
	});

	it('supports addDoneAfter, branch add/remove/reorder, and orphan connect/remove', () => {
		const base: ExecutionPlan = {
			entryPoint: 's1',
			steps: {
				s1: {
					id: 's1',
					name: 'Check',
					stepType: 'Http',
					conditionalPaths: [
						{ priority: 1, condition: { logic: 'and', rules: [] }, next: 's2' },
						{ priority: 2, condition: { logic: 'and', rules: [] }, next: 's3' }
					],
					next: 's4'
				},
				s2: { id: 's2', name: 'A', stepType: 'Slack' },
				s3: { id: 's3', name: 'B', stepType: 'Gmail' },
				s4: { id: 's4', name: 'Fallback', stepType: 'Transform' }
			}
		};

		const reordered = reorderConditionalPaths(base, 's1', 0, 1).plan;
		expect(reordered.steps.s1.conditionalPaths?.map((p) => [p.priority, p.next])).toEqual([
			[1, 's3'],
			[2, 's2']
		]);

		// Removing branch detaches s3 into an orphan group
		const detached = removeBranch(reordered, 's1', { kind: 'conditional', indexOrId: 0 }).plan;
		const meta = analyzePlan(detached);
		expect(meta.orphanGroups.map((g) => g.rootStepId)).toEqual(['s3']);

		// Connect orphan back after s4
		const reconnected = connectOrphanGroup(detached, 's3', {
			kind: 'step-next',
			fromStepId: 's4'
		}).plan;
		expect(analyzePlan(reconnected).orphanGroups).toHaveLength(0);
		expect(reconnected.steps.s4.next).toBe('s3');

		// Remove orphan group permanently
		const purged = removeOrphanGroup(detached, ['s3']).plan;
		expect(purged.steps.s3).toBeUndefined();

		// Add branch and addDoneAfter
		const withDone = addDoneAfter(purged, { kind: 'step-next', fromStepId: 's4' }).plan;
		expect(withDone.steps.s4.next).toBeDefined();
		const switchPlan: ExecutionPlan = {
			entryPoint: 'sw',
			steps: { sw: { id: 'sw', stepType: 'Switch', cases: [] } }
		};
		const addedCase = addBranch(switchPlan, 'sw', { label: 'Gold', value: 'gold' }).plan;
		expect(addedCase.steps.sw.cases).toHaveLength(1);
	});

	it('scopes availableValuesAt across Parallel join, onError/rejoin, and a For each body', () => {
		const parPlan: ExecutionPlan = {
			entryPoint: 'par',
			steps: {
				par: {
					id: 'par',
					name: 'Fan out',
					stepType: 'Parallel',
					branches: [
						{ id: 'b1', label: 'Branch 1', entryPoint: 'cond_b1' },
						{ id: 'b2', label: 'Branch 2', entryPoint: 'p2' }
					],
					joinStepId: 'join_s'
				},
				cond_b1: {
					id: 'cond_b1',
					name: 'Check',
					stepType: 'Condition',
					outputSchema: { flag: { type: 'boolean', label: 'Flag' } },
					onTrue: 'p1a',
					onFalse: 'p1b'
				},
				p1a: {
					id: 'p1a',
					name: 'Path A',
					stepType: 'Http',
					outputSchema: { aVal: { type: 'string', label: 'A Val' } },
					next: 'join_s'
				},
				p1b: {
					id: 'p1b',
					name: 'Path B',
					stepType: 'Http',
					next: 'join_s'
				},
				p2: {
					id: 'p2',
					name: 'Linear branch',
					stepType: 'Http',
					outputSchema: { bVal: { type: 'string', label: 'B Val' } },
					next: 'join_s'
				},
				join_s: {
					id: 'join_s',
					name: 'After join',
					stepType: 'Slack',
					next: 'f_done'
				},
				f_done: { id: 'f_done', name: 'Done', stepType: 'Finish' }
			}
		};
		const atJoin = availableValuesAt(parPlan, 'join_s');
		expect(atJoin.entries.find((e) => e.key === 'cond_b1.flag')?.guaranteed).toBe(true);
		expect(atJoin.entries.find((e) => e.key === 'p2.bVal')?.guaranteed).toBe(true);
		expect(atJoin.entries.find((e) => e.key === 'p1a.aVal')?.guaranteed).toBe(false);

		const errPlan: ExecutionPlan = {
			entryPoint: 'p0',
			steps: {
				p0: {
					id: 'p0',
					name: 'Fetch user',
					stepType: 'Table',
					outputSchema: { user: { type: 'string', label: 'User' } },
					next: 'p1'
				},
				p1: {
					id: 'p1',
					name: 'Charge card',
					stepType: 'Http',
					outputSchema: { chargeId: { type: 'string', label: 'Charge ID' } },
					onError: 'err_step',
					errorPaths: [
						{
							priority: 1,
							condition: { logic: 'and', rules: [] },
							next: 'err_specific'
						}
					],
					next: 'rejoin'
				},
				err_step: {
					id: 'err_step',
					name: 'Fallback recover',
					stepType: 'Transform',
					next: 'rejoin'
				},
				err_specific: {
					id: 'err_specific',
					name: 'Rate limit alert',
					stepType: 'Slack'
				},
				rejoin: {
					id: 'rejoin',
					name: 'Finish up',
					stepType: 'Slack',
					next: 'f_done'
				},
				f_done: { id: 'f_done', name: 'Done', stepType: 'Finish' }
			}
		};
		const atErr = availableValuesAt(errPlan, 'err_step');
		expect(atErr.entries.find((e) => e.key === 'p0.user')?.guaranteed).toBe(true);
		expect(atErr.entries.find((e) => e.key === 'p1.chargeId')?.guaranteed).toBe(false);
		expect(atErr.entries.some((e) => e.scopeKind === 'error')).toBe(true);

		const atSpecificErr = availableValuesAt(errPlan, 'err_specific');
		expect(atSpecificErr.entries.find((e) => e.key === 'p0.user')?.guaranteed).toBe(true);
		expect(atSpecificErr.entries.find((e) => e.key === 'p1.chargeId')?.guaranteed).toBe(false);

		const atRejoin = availableValuesAt(errPlan, 'rejoin');
		expect(atRejoin.entries.find((e) => e.key === 'p0.user')?.guaranteed).toBe(true);
		expect(atRejoin.entries.find((e) => e.key === 'p1.chargeId')?.guaranteed).toBe(false);

		const loopPlan: ExecutionPlan = {
			entryPoint: 'step-fetch-articles',
			steps: {
				'step-fetch-articles': {
					id: 'step-fetch-articles',
					name: 'Fetch articles',
					stepType: 'Table',
					outputSchema: { rows: { type: 'array', label: 'Rows' } },
					next: 'step-for-each'
				},
				'step-for-each': {
					id: 'step-for-each',
					name: 'Each article',
					stepType: 'Split',
					loopBody: 'step-translate',
					next: 'f_done'
				},
				'step-translate': {
					id: 'step-translate',
					name: 'Translate',
					stepType: 'Http',
					next: 'f_item'
				},
				f_item: { id: 'f_item', name: 'Item done', stepType: 'Finish' },
				f_done: { id: 'f_done', name: 'Done', stepType: 'Finish' }
			}
		};
		const scope = availableValuesAt(loopPlan, 'step-translate');
		expect(scope.entries.find((e) => e.key === 'step-fetch-articles.rows')?.guaranteed).toBe(true);
		expect(scope.entries.some((e) => e.path === 'item')).toBe(true);
		expect(scope.entries.some((e) => e.path === 'index')).toBe(true);
	});

	it('handles Parallel.joinStepId insert/remove and shared Finish copy removal across all slot kinds', () => {
		const parPlan: ExecutionPlan = {
			entryPoint: 'par',
			steps: {
				par: {
					id: 'par',
					name: 'Run together',
					stepType: 'Parallel',
					branches: [
						{ id: 'b1', label: 'B1', entryPoint: 's1' },
						{ id: 'b2', label: 'B2', entryPoint: 's2' }
					],
					joinStepId: 'f1'
				},
				s1: { id: 's1', name: 'One', stepType: 'Http', next: 'f1' },
				s2: { id: 's2', name: 'Two', stepType: 'Http', next: 'f1' },
				f1: { id: 'f1', name: 'Done', stepType: 'Finish' }
			}
		};

		const inserted = insertStepOnEdge(
			parPlan,
			{
				kind: 'before-finish-copy',
				fromStepId: 'par',
				edgeSlot: { kind: 'parallel-join' },
				finishStepId: 'f1'
			},
			{ id: 'after_join', name: 'Notify', stepType: 'Slack' }
		);
		expect(inserted.plan.steps.par.joinStepId).toBe('after_join');
		expect(inserted.plan.steps.par.next).toBeUndefined();
		expect(inserted.plan.steps.s1.next).toBe('after_join');
		expect(inserted.plan.steps.s2.next).toBe('after_join');
		expect(inserted.plan.steps.after_join.next).toBe('f1');

		const sharedPlan: ExecutionPlan = {
			entryPoint: 's_entry',
			steps: {
				s_entry: {
					id: 's_entry',
					name: 'Dispatch',
					stepType: 'Http',
					conditionalPaths: [
						{ priority: 1, condition: { logic: 'and', rules: [] }, next: 'f1' },
						{ priority: 2, condition: { logic: 'and', rules: [] }, next: 's_cond' }
					],
					errorPaths: [
						{ priority: 1, condition: { logic: 'and', rules: [] }, next: 'f1' },
						{ priority: 2, condition: { logic: 'and', rules: [] }, next: 's_other' }
					],
					next: 'f1'
				},
				s_cond: {
					id: 's_cond',
					name: 'Cond',
					stepType: 'Condition',
					onTrue: 's_par',
					onFalse: 'f1'
				},
				s_par: {
					id: 's_par',
					name: 'Par',
					stepType: 'Parallel',
					branches: [
						{ id: 'b1', label: 'A', entryPoint: 's_a' },
						{ id: 'b2', label: 'B', entryPoint: 's_b' }
					],
					joinStepId: 'f1'
				},
				s_a: { id: 's_a', name: 'A', stepType: 'Http', next: 'f1' },
				s_b: { id: 's_b', name: 'B', stepType: 'Http', next: 'f1' },
				s_other: { id: 's_other', name: 'Other', stepType: 'Slack', next: 'f1' },
				f1: { id: 'f1', name: 'Done', stepType: 'Finish' }
			}
		};

		// Remove conditional-path copy -> splices index 0 and renumbers priority
		let cur = removeStep(sharedPlan, 'f1', {
			copyTarget: {
				kind: 'before-finish-copy',
				fromStepId: 's_entry',
				edgeSlot: { kind: 'conditional-path', pathIndex: 0 },
				finishStepId: 'f1'
			}
		}).plan;
		expect(cur.steps.s_entry.conditionalPaths).toHaveLength(1);
		expect(cur.steps.s_entry.conditionalPaths?.[0].next).toBe('s_cond');
		expect(cur.steps.s_entry.conditionalPaths?.[0].priority).toBe(1);
		expect(cur.steps.f1).toBeDefined();

		// Remove error-path copy -> splices index 0 and renumbers priority
		cur = removeStep(cur, 'f1', {
			copyTarget: {
				kind: 'before-finish-copy',
				fromStepId: 's_entry',
				edgeSlot: { kind: 'error-path', pathIndex: 0 },
				finishStepId: 'f1'
			}
		}).plan;
		expect(cur.steps.s_entry.errorPaths).toHaveLength(1);
		expect(cur.steps.s_entry.errorPaths?.[0].next).toBe('s_other');
		expect(cur.steps.s_entry.errorPaths?.[0].priority).toBe(1);

		// Remove next copy
		cur = removeStep(cur, 'f1', {
			copyTarget: {
				kind: 'before-finish-copy',
				fromStepId: 's_entry',
				edgeSlot: { kind: 'next' },
				finishStepId: 'f1'
			}
		}).plan;
		expect(cur.steps.s_entry.next).toBeNull();

		// Remove onFalse copy
		cur = removeStep(cur, 'f1', {
			copyTarget: {
				kind: 'before-finish-copy',
				fromStepId: 's_cond',
				edgeSlot: { kind: 'onFalse' },
				finishStepId: 'f1'
			}
		}).plan;
		expect(cur.steps.s_cond.onFalse).toBeNull();

		// Remove parallel-join copy -> clears joinStepId (NOT next)
		cur = removeStep(cur, 'f1', {
			copyTarget: {
				kind: 'before-finish-copy',
				fromStepId: 's_par',
				edgeSlot: { kind: 'parallel-join' },
				finishStepId: 'f1'
			}
		}).plan;
		expect(cur.steps.s_par.joinStepId).toBeNull();
		expect(cur.steps.f1).toBeDefined();
	});

	it('repoints null branch tails on Parallel join insert, splices onError/errorPaths/conditionalPaths on removeStep, and excludes enclosing loop aggregates in loopBody', () => {
		// 1. Parallel with joinStepId === null
		const nullJoinPar: ExecutionPlan = {
			entryPoint: 'par',
			steps: {
				par: {
					id: 'par',
					name: 'Fan out',
					stepType: 'Parallel',
					branches: [
						{ id: 'b1', label: 'B1', entryPoint: 's1' },
						{ id: 'b2', label: 'B2', entryPoint: 'sw_lookup' }
					],
					joinStepId: null
				},
				s1: { id: 's1', name: 'One', stepType: 'Http', onError: 'err_fire', next: null },
				err_fire: { id: 'err_fire', name: 'Fire & forget', stepType: 'Slack', next: null },
				sw_lookup: {
					id: 'sw_lookup',
					name: 'Pick value',
					stepType: 'Switch',
					cases: [{ value: 'x', label: 'X' }],
					next: null
				}
			}
		};
		const joined = insertStepOnEdge(
			nullJoinPar,
			{ kind: 'parallel-join', fromStepId: 'par' },
			{ id: 'j_new', name: 'After join', stepType: 'Slack' }
		).plan;
		expect(joined.steps.par.joinStepId).toBe('j_new');
		expect(joined.steps.s1.next).toBe('j_new');
		expect(joined.steps.err_fire.next).toBeNull();
		expect(joined.steps.sw_lookup.next).toBe('j_new');
		expect(joined.steps.sw_lookup.cases?.[0].next).toBeUndefined();

		const doneAdded = addDoneAfter(nullJoinPar, { kind: 'parallel-join', fromStepId: 'par' }).plan;
		const newFinishId = doneAdded.steps.par.joinStepId!;
		expect(doneAdded.steps[newFinishId]?.stepType).toBe('Finish');
		expect(doneAdded.steps.s1.next).toBe(newFinishId);
		expect(doneAdded.steps.sw_lookup.next).toBe(newFinishId);

		// 2. removeStep splicing onError, errorPaths, and renumbering conditionalPaths/errorPaths
		const chainPlan: ExecutionPlan = {
			entryPoint: 's1',
			steps: {
				s1: {
					id: 's1',
					name: 'Start',
					stepType: 'Http',
					onError: 'err1',
					errorPaths: [
						{ priority: 1, condition: { logic: 'and', rules: [] }, next: 'ep1' },
						{ priority: 2, condition: { logic: 'and', rules: [] }, next: 'ep3' }
					],
					conditionalPaths: [
						{ priority: 1, condition: { logic: 'and', rules: [] }, next: 'cp1' },
						{ priority: 2, condition: { logic: 'and', rules: [] }, next: 'cp2' }
					],
					next: 'f1'
				},
				err1: { id: 'err1', name: 'Err 1', stepType: 'Transform', next: 'err2' },
				err2: { id: 'err2', name: 'Err 2', stepType: 'Slack' },
				ep1: { id: 'ep1', name: 'EP 1', stepType: 'Transform', next: 'ep2' },
				ep2: { id: 'ep2', name: 'EP 2', stepType: 'Slack' },
				ep3: { id: 'ep3', name: 'EP 3', stepType: 'Slack' },
				cp1: { id: 'cp1', name: 'CP 1', stepType: 'Slack' },
				cp2: { id: 'cp2', name: 'CP 2', stepType: 'Slack' },
				f1: { id: 'f1', name: 'Done', stepType: 'Finish' }
			}
		};
		let p = removeStep(chainPlan, 'err1').plan;
		expect(p.steps.s1.onError).toBe('err2');
		p = removeStep(p, 'err2').plan;
		expect(p.steps.s1.onError).toBeNull();

		p = removeStep(p, 'ep1').plan;
		expect(p.steps.s1.errorPaths?.map((x) => [x.priority, x.next])).toEqual([
			[1, 'ep2'],
			[2, 'ep3']
		]);
		p = removeStep(p, 'ep2').plan;
		expect(p.steps.s1.errorPaths?.map((x) => [x.priority, x.next])).toEqual([[1, 'ep3']]);

		p = removeStep(p, 'cp1').plan;
		expect(p.steps.s1.conditionalPaths?.map((x) => [x.priority, x.next])).toEqual([[1, 'cp2']]);

		// 3. availableValuesAt excludes enclosing Split/While aggregate outputs inside loopBody
		const loopPlan: ExecutionPlan = {
			entryPoint: 'fetch',
			steps: {
				fetch: {
					id: 'fetch',
					name: 'Fetch rows',
					stepType: 'Table',
					outputSchema: { rows: { type: 'array', label: 'Rows' } },
					next: 'for_each'
				},
				for_each: {
					id: 'for_each',
					name: 'Each row',
					stepType: 'Split',
					loopBody: 'while_inner',
					next: 'after_split'
				},
				while_inner: {
					id: 'while_inner',
					name: 'Retry loop',
					stepType: 'While',
					outputSchema: { rounds: { type: 'integer', label: 'Rounds' } },
					loopBody: 'inner_work',
					next: 'item_done'
				},
				inner_work: { id: 'inner_work', name: 'Call', stepType: 'Http' },
				item_done: { id: 'item_done', name: 'Item done', stepType: 'Finish' },
				after_split: { id: 'after_split', name: 'Summary', stepType: 'Slack', next: 'f_done' },
				f_done: { id: 'f_done', name: 'Done', stepType: 'Finish' }
			}
		};
		const insideScope = availableValuesAt(loopPlan, 'inner_work');
		expect(insideScope.entries.some((e) => e.stepId === 'for_each')).toBe(false);
		expect(insideScope.entries.some((e) => e.stepId === 'while_inner')).toBe(false);
		expect(insideScope.entries.some((e) => e.key === 'for_each.item')).toBe(true);
		expect(insideScope.entries.some((e) => e.key === 'while_inner.round')).toBe(true);
		expect(insideScope.entries.find((e) => e.key === 'fetch.rows')?.guaranteed).toBe(true);

		const afterScope = availableValuesAt(loopPlan, 'after_split');
		expect(afterScope.entries.some((e) => e.key === 'for_each.results')).toBe(true);
		expect(afterScope.entries.some((e) => e.key === 'for_each.completedCount')).toBe(true);
	});

	it('deduplicates runDetail.inputs matching inputSchema keys or labels case-insensitively and merges previewValue', () => {
		const plan: ExecutionPlan = {
			entryPoint: 's1',
			inputSchema: {
				order_id: { type: 'string', label: 'Order', default: '#1000' },
				customer: { type: 'string', label: 'Customer', default: 'Default' }
			},
			steps: {
				s1: { id: 's1', name: 'Ask', stepType: 'WaitForSignal' }
			}
		};
		const scope = availableValuesAt(plan, 's1', [], {
			id: 'run_1',
			workflowId: 'wf_1',
			workflowName: 'Test',
			spaceId: 'sp_1',
			status: 'suspended',
			startedAt: new Date().toISOString(),
			startedBy: 'Lena',
			inputs: {
				Order: '#1042',
				customer: 'Jana Weber',
				extra_note: 'Handle with care'
			}
		} as unknown as RunDetail);

		const inputEntries = scope.entries.filter((e) => e.scopeKind === 'input');
		expect(inputEntries.map((e) => e.label)).toEqual(['Order', 'Customer', 'extra_note']);
		expect(inputEntries.find((e) => e.path === 'order_id')?.previewValue).toBe('#1042');
		expect(inputEntries.find((e) => e.path === 'customer')?.previewValue).toBe('Jana Weber');
	});
});
