import { describe, expect, it } from 'vitest';
import type { ExecutionPlan } from '#lib/api/types.js';
import type { FlowNode } from './flow-types.js';
import { CARD_HEIGHT_BASE, CARD_WIDTH, END_PILL_WIDTH, layoutExecutionPlan } from './layout';

function expectNoNodeOverlaps(nodes: FlowNode[]) {
	const checkable = nodes.filter(
		(n) => n.type !== 'box' && n.type !== 'orphanGroup' && n.type !== 'spacer'
	);
	for (let i = 0; i < checkable.length; i++) {
		const a = checkable[i];
		const aw = a.width ?? CARD_WIDTH;
		const ah = a.height ?? CARD_HEIGHT_BASE;
		for (let j = i + 1; j < checkable.length; j++) {
			const b = checkable[j];
			const bw = b.width ?? CARD_WIDTH;
			const bh = b.height ?? CARD_HEIGHT_BASE;
			const overlapX = a.position.x < b.position.x + bw && a.position.x + aw > b.position.x;
			const overlapY = a.position.y < b.position.y + bh && a.position.y + ah > b.position.y;
			if (overlapX && overlapY) {
				throw new Error(
					`Nodes overlap: ${a.id} (${a.position.x},${a.position.y},${aw}x${ah}) and ${b.id} (${b.position.x},${b.position.y},${bw}x${bh})`
				);
			}
		}
	}
}

describe('deterministic layout engine', () => {
	it('ignores stored step.position on read and places main line centered under Start', () => {
		const plan: ExecutionPlan = {
			entryPoint: 's1',
			notes: [{ id: 'n_top', text: 'Top note' }],
			steps: {
				s1: {
					id: 's1',
					name: 'Step 1',
					stepType: 'Http',
					position: { x: 9999, y: -5000 },
					next: 's2'
				},
				s2: {
					id: 's2',
					name: 'Step 2',
					stepType: 'Slack',
					position: { x: -4000, y: 9000 },
					next: 'f1'
				},
				f1: { id: 'f1', name: 'Done', stepType: 'Finish' }
			}
		};

		const a = layoutExecutionPlan(plan);
		const b = layoutExecutionPlan(plan);
		expect(a.nodes.map((n) => ({ id: n.id, pos: n.position }))).toEqual(
			b.nodes.map((n) => ({ id: n.id, pos: n.position }))
		);

		const s1Node = a.nodes.find((n) => n.id === 's1')!;
		const s2Node = a.nodes.find((n) => n.id === 's2')!;
		expect(s1Node.position.x).toBe(s2Node.position.x);
		expect(s1Node.position.y).toBeLessThan(s2Node.position.y);
		expect(a.nodes.some((n) => n.type === 'note' && n.position.y < 0)).toBe(true);
	});

	it('renders all 4 branch shapes: side path + balancing spacer, columns with Otherwise last, Parallel + JoinBar, and nested Split/While boxes', () => {
		const plan: ExecutionPlan = {
			entryPoint: 'cond',
			steps: {
				cond: {
					id: 'cond',
					name: 'Has order?',
					stepType: 'Condition',
					onTrue: 'par',
					onFalse: 'f-done',
					onError: 'err-slack'
				},
				'err-slack': { id: 'err-slack', name: 'Alert on error', stepType: 'Slack' },
				par: {
					id: 'par',
					name: 'Run together',
					stepType: 'Parallel',
					branches: [
						{ id: 'b1', label: 'CRM', entryPoint: 's-crm' },
						{ id: 'b2', label: 'Billing', entryPoint: 's-bill' }
					],
					joinStepId: 'sw'
				},
				's-crm': { id: 's-crm', name: 'Update CRM', stepType: 'Http', next: 'sw' },
				's-bill': { id: 's-bill', name: 'Create bill', stepType: 'Http', next: 'sw' },
				sw: {
					id: 'sw',
					name: 'Route tier',
					stepType: 'Switch',
					cases: [{ value: 'vip', label: 'VIP', next: 'loop-split' }],
					defaultCase: 'f-done'
				},
				'loop-split': {
					id: 'loop-split',
					name: 'Each item',
					stepType: 'Split',
					loopBody: 'inner-while',
					next: 'f-done'
				},
				'inner-while': {
					id: 'inner-while',
					name: 'Retry check',
					stepType: 'While',
					loopBody: 'inner-step',
					next: 'f-item'
				},
				'inner-step': { id: 'inner-step', name: 'Ping', stepType: 'Http' },
				'f-item': { id: 'f-item', name: 'Item done', stepType: 'Finish' },
				'f-done': { id: 'f-done', name: 'Done', stepType: 'Finish' }
			}
		};

		const res = layoutExecutionPlan(plan);
		expect(res.nodes.some((n) => n.type === 'spacer')).toBe(true);
		expect(res.nodes.some((n) => n.type === 'joinBar' && n.data.label === 'Both finished')).toBe(
			true
		);

		const swPills = res.nodes.filter((n) => n.type === 'pill' && n.data.ownerStepId === 'sw');
		expect(swPills.map((p) => p.data.label)).toEqual(['VIP', 'Otherwise']);
		expect(swPills[0].position.x).toBeLessThan(swPills[1].position.x);

		// Boxes emitted before their inner children
		const splitIdx = res.nodes.findIndex((n) => n.id === 'loop-split');
		const whileIdx = res.nodes.findIndex((n) => n.id === 'inner-while');
		const innerIdx = res.nodes.findIndex((n) => n.id === 'inner-step');
		expect(splitIdx).toBeLessThan(whileIdx);
		expect(whileIdx).toBeLessThan(innerIdx);

		// Shared Finish has 3 copies (cond.onFalse, sw.defaultCase, loop-split.next)
		const doneCopies = res.nodes.filter((n) => n.type === 'endPill' && n.data.stepId === 'f-done');
		expect(doneCopies).toHaveLength(3);
		expect(doneCopies.every((c) => c.data.totalCopies === 3)).toBe(true);
	});

	it('lays out implicit end W003, orphan groups, and A run mode overlay (ink vs faded + box iterationStats)', () => {
		const plan: ExecutionPlan = {
			entryPoint: 'loop1',
			steps: {
				loop1: {
					id: 'loop1',
					name: 'Translate each',
					stepType: 'Split',
					loopBody: 'ai1',
					next: 's-end'
				},
				ai1: { id: 'ai1', name: 'Translate', stepType: 'Http' },
				's-end': { id: 's-end', name: 'Post summary', stepType: 'Slack' },
				orphan1: { id: 'orphan1', name: 'Detached step', stepType: 'Http' }
			}
		};

		const res = layoutExecutionPlan(plan, {
			runMode: true,
			runSteps: [
				{
					stepId: 'loop1',
					number: 1,
					stepName: 'Translate each',
					stepType: 'Split',
					kindLabel: 'For each',
					named: true,
					status: 'failed',
					startedAt: '2026-11-27T10:00:00Z',
					durationMs: 1200,
					inputs: null,
					outputs: null,
					error: null,
					connection: null,
					attempts: [],
					iterationStats: { completed: 3, total: 5, failed: 1 }
				}
			]
		});

		const box = res.nodes.find((n) => n.id === 'loop1');
		expect(box?.type).toBe('box');
		if (box?.type === 'box') {
			expect(box.data.iterationStats).toEqual({ completed: 3, total: 5, failed: 1 });
		}
		const sEnd = res.nodes.find((n) => n.id === 's-end');
		expect(sEnd?.type === 'step' && sEnd.data.faded).toBe(true);
		expect(res.nodes.some((n) => n.type === 'endPill' && n.data.variant === 'implicit')).toBe(true);
		expect(res.nodes.some((n) => n.type === 'orphanGroup' && n.data.rootStepId === 'orphan1')).toBe(
			true
		);
	});

	it('avoids bounding-box overlaps on Parallel+onError (wf_013 shape), nested Switch/Split, wide Box+sidePath, and wide orphan groups', () => {
		// 1. wf_013-shaped Parallel with onError on left column
		const wf013Plan: ExecutionPlan = {
			entryPoint: 'step-parallel',
			steps: {
				'step-parallel': {
					id: 'step-parallel',
					name: 'Update systems at once',
					stepType: 'Parallel',
					branches: [
						{ id: 'b_crm', label: 'Update CRM', entryPoint: 'step-crm' },
						{ id: 'b_inv', label: 'Invoice', entryPoint: 'step-embed-invoice' }
					],
					joinStepId: 'step-notify-slack'
				},
				'step-crm': {
					id: 'step-crm',
					name: 'Update Salesforce deal',
					stepType: 'Http',
					onError: 'step-error-notify',
					next: 'step-notify-slack'
				},
				'step-error-notify': {
					id: 'step-error-notify',
					name: 'Notify Sales ops',
					stepType: 'Slack'
				},
				'step-embed-invoice': {
					id: 'step-embed-invoice',
					name: 'Create invoice',
					stepType: 'EmbedWorkflow',
					next: 'step-notify-slack'
				},
				'step-notify-slack': {
					id: 'step-notify-slack',
					name: 'Confirm in #orders',
					stepType: 'Slack',
					next: 'finish-done'
				},
				'finish-done': { id: 'finish-done', name: 'Done', stepType: 'Finish' }
			}
		};
		const res013 = layoutExecutionPlan(wf013Plan);
		expectNoNodeOverlaps(res013.nodes);
		// No spurious W003 implicit end on step-error-notify
		expect(res013.nodes.some((n) => n.type === 'endPill' && n.data.variant === 'implicit')).toBe(
			false
		);

		// 2. Nested Switch inside Parallel multi-step columns + Split box adjacent to sibling column
		const nestedPlan: ExecutionPlan = {
			entryPoint: 'par',
			steps: {
				par: {
					id: 'par',
					name: 'Par',
					stepType: 'Parallel',
					branches: [
						{ id: 'b1', label: 'Left', entryPoint: 'sw' },
						{ id: 'b2', label: 'Right', entryPoint: 'sp' }
					],
					joinStepId: 'join-s'
				},
				sw: {
					id: 'sw',
					name: 'Route',
					stepType: 'Switch',
					cases: [{ value: 'a', label: 'A', next: 'sa' }],
					defaultCase: 'sb'
				},
				sa: { id: 'sa', name: 'SA', stepType: 'Http', next: 'join-s' },
				sb: { id: 'sb', name: 'SB', stepType: 'Http', next: 'join-s' },
				sp: {
					id: 'sp',
					name: 'Each',
					stepType: 'Split',
					loopBody: 'sp-in',
					next: 'join-s'
				},
				'sp-in': { id: 'sp-in', name: 'Inner', stepType: 'Slack' },
				'join-s': { id: 'join-s', name: 'Done', stepType: 'Finish' }
			}
		};
		expectNoNodeOverlaps(layoutExecutionPlan(nestedPlan).nodes);

		// 3. Wide Split box containing 2-column Switch + onError side path + wide 3-column Switch orphan group
		const widePlan: ExecutionPlan = {
			entryPoint: 'wide-box',
			steps: {
				'wide-box': {
					id: 'wide-box',
					name: 'Wide loop',
					stepType: 'Split',
					loopBody: 'inner-sw',
					onError: 'box-err',
					next: 'f-main'
				},
				'inner-sw': {
					id: 'inner-sw',
					name: 'Inner switch',
					stepType: 'Switch',
					cases: [{ value: 'x', label: 'X', next: 'x-step' }],
					defaultCase: 'y-step'
				},
				'x-step': { id: 'x-step', name: 'X', stepType: 'Http' },
				'y-step': { id: 'y-step', name: 'Y', stepType: 'Http' },
				'box-err': { id: 'box-err', name: 'Box err', stepType: 'Slack' },
				'f-main': { id: 'f-main', name: 'Done', stepType: 'Finish' },
				'orphan-sw': {
					id: 'orphan-sw',
					name: 'Wide orphan switch',
					stepType: 'Switch',
					cases: [
						{ value: '1', label: 'One', next: 'o1' },
						{ value: '2', label: 'Two', next: 'o2' }
					],
					defaultCase: 'o3'
				},
				o1: { id: 'o1', name: 'O1', stepType: 'Http' },
				o2: { id: 'o2', name: 'O2', stepType: 'Http' },
				o3: { id: 'o3', name: 'O3', stepType: 'Http' }
			}
		};
		const wideRes = layoutExecutionPlan(widePlan);
		expectNoNodeOverlaps(wideRes.nodes);
		const boxNode = wideRes.nodes.find((n) => n.id === 'wide-box')!;
		const errNode = wideRes.nodes.find((n) => n.id === 'box-err')!;
		const spacerNode = wideRes.nodes.find((n) => n.type === 'spacer')!;
		expect(errNode.position.x).toBeGreaterThanOrEqual(boxNode.position.x + (boxNode.width ?? 0));
		expect(spacerNode.position.x + (spacerNode.width ?? 0)).toBeLessThanOrEqual(boxNode.position.x);
		const orphanGroup = wideRes.nodes.find((n) => n.type === 'orphanGroup')!;
		expect(orphanGroup.position.x).toBeGreaterThanOrEqual(
			boxNode.position.x + (boxNode.width ?? 0) + 120
		);
	});

	it('fades untaken shared Finish arms (wf_reorder run_8f2c41) and direct-to-merge / empty branch columns in A run mode', () => {
		const reorderPlan: ExecutionPlan = {
			entryPoint: 'step-1',
			steps: {
				'step-1': { id: 'step-1', name: 'Read inventory', stepType: 'Table', next: 'step-2' },
				'step-2': {
					id: 'step-2',
					name: 'Any below reorder point?',
					stepType: 'Condition',
					onTrue: 'step-3',
					onFalse: 'finish-done'
				},
				'step-3': {
					id: 'step-3',
					name: 'Order from supplier',
					stepType: 'Http',
					next: 'finish-done'
				},
				'finish-done': { id: 'finish-done', name: 'Done', stepType: 'Finish' }
			}
		};
		const reorderRes = layoutExecutionPlan(reorderPlan, {
			runMode: true,
			runSteps: [
				{
					stepId: 'step-1',
					number: 1,
					stepName: 'Read inventory',
					stepType: 'Table',
					kindLabel: 'Table',
					named: true,
					status: 'completed',
					startedAt: '2026-11-27T10:00:00Z',
					durationMs: 50,
					inputs: null,
					outputs: { rows: 5 },
					error: null,
					connection: null,
					attempts: []
				},
				{
					stepId: 'step-2',
					number: 2,
					stepName: 'Any below reorder point?',
					stepType: 'Condition',
					kindLabel: 'Yes / no',
					named: true,
					status: 'completed',
					startedAt: '2026-11-27T10:00:01Z',
					durationMs: 10,
					inputs: null,
					outputs: { ok: true },
					error: null,
					connection: null,
					attempts: []
				},
				{
					stepId: 'step-3',
					number: 3,
					stepName: 'Order from supplier',
					stepType: 'Http',
					kindLabel: 'HTTP',
					named: true,
					status: 'failed',
					startedAt: '2026-11-27T10:00:02Z',
					durationMs: 30000,
					inputs: null,
					outputs: null,
					error: { code: 'TIMEOUT', message: 'Timed out' },
					connection: null,
					attempts: []
				}
			]
		});
		const noPill = reorderRes.nodes.find(
			(n) => n.type === 'pill' && n.data.ownerStepId === 'step-2' && n.data.label === 'No'
		)!;
		const end1 = reorderRes.nodes.find((n) => n.id === 'end:finish-done#1')!;
		expect(noPill.type === 'pill' && noPill.data.faded).toBe(true);
		expect(end1.type === 'endPill' && end1.data.faded).toBe(true);
		expect(end1.type === 'endPill' && end1.data.runStatus).toBeUndefined();

		// Direct-to-merge column and empty branch column
		const mergePlan: ExecutionPlan = {
			entryPoint: 'sw',
			steps: {
				sw: {
					id: 'sw',
					name: 'Route',
					stepType: 'Switch',
					cases: [
						{ value: 'a', label: 'A', next: 'sa' },
						{ value: 'b', label: 'B', next: null }
					],
					defaultCase: 'merge-s'
				},
				sa: { id: 'sa', name: 'Step A', stepType: 'Http', next: 'merge-s' },
				'merge-s': { id: 'merge-s', name: 'Merge', stepType: 'Slack', next: 'f1' },
				f1: { id: 'f1', name: 'Done', stepType: 'Finish' }
			}
		};
		const mergeRes = layoutExecutionPlan(mergePlan, {
			runMode: true,
			runSteps: [
				{
					stepId: 'sw',
					number: 1,
					stepName: 'Route',
					stepType: 'Switch',
					kindLabel: 'Switch',
					named: true,
					status: 'completed',
					startedAt: '2026-11-27T10:00:00Z',
					durationMs: 5,
					inputs: null,
					outputs: { ok: true },
					error: null,
					connection: null,
					attempts: []
				},
				{
					stepId: 'sa',
					number: 2,
					stepName: 'Step A',
					stepType: 'Http',
					kindLabel: 'HTTP',
					named: true,
					status: 'completed',
					startedAt: '2026-11-27T10:00:01Z',
					durationMs: 20,
					inputs: null,
					outputs: { ok: true },
					error: null,
					connection: null,
					attempts: []
				},
				{
					stepId: 'merge-s',
					number: 3,
					stepName: 'Merge',
					stepType: 'Slack',
					kindLabel: 'Slack',
					named: true,
					status: 'completed',
					startedAt: '2026-11-27T10:00:02Z',
					durationMs: 20,
					inputs: null,
					outputs: { ok: true },
					error: null,
					connection: null,
					attempts: []
				}
			]
		});
		const pillA = mergeRes.nodes.find((n) => n.type === 'pill' && n.data.label === 'A')!;
		const pillB = mergeRes.nodes.find((n) => n.type === 'pill' && n.data.label === 'B')!;
		const pillOther = mergeRes.nodes.find(
			(n) => n.type === 'pill' && n.data.label === 'Otherwise'
		)!;
		expect(pillA.type === 'pill' && pillA.data.faded).toBe(false);
		expect(pillB.type === 'pill' && pillB.data.faded).toBe(true);
		expect(pillOther.type === 'pill' && pillOther.data.faded).toBe(true);
		const edgeOtherToMerge = mergeRes.edges.find(
			(e) => e.source === pillOther.id && e.target === 'merge-s'
		)!;
		expect(edgeOtherToMerge.data?.tone).toBe('faded');
	});

	it('lays out multi-step onWait & onError chains, handles onError rejoins, and preserves conditionalPaths origIdx & tail slot', () => {
		const chainPlan: ExecutionPlan = {
			entryPoint: 'ask',
			steps: {
				ask: {
					id: 'ask',
					name: 'Ask approver',
					stepType: 'WaitForSignal',
					onWait: 'w1',
					onError: 'e1',
					next: 'main-after'
				},
				w1: { id: 'w1', name: 'Log wait', stepType: 'Http', next: 'w2' },
				w2: { id: 'w2', name: 'Notify Slack', stepType: 'Slack' },
				e1: { id: 'e1', name: 'Retry prep', stepType: 'Transform', next: 'e2' },
				e2: { id: 'e2', name: 'Recover', stepType: 'Http', next: 'main-after' },
				'main-after': { id: 'main-after', name: 'Continue', stepType: 'Slack', next: 'f-done' },
				'f-done': { id: 'f-done', name: 'Done', stepType: 'Finish' }
			}
		};
		const chainRes = layoutExecutionPlan(chainPlan);
		expectNoNodeOverlaps(chainRes.nodes);
		expect(chainRes.nodes.some((n) => n.id === 'w2')).toBe(true);
		expect(chainRes.nodes.some((n) => n.id === 'e2')).toBe(true);
		// main-after appears exactly once and stays centered under Start (same center x as ask)
		const mainAfterNodes = chainRes.nodes.filter((n) => n.id === 'main-after');
		expect(mainAfterNodes).toHaveLength(1);
		const askNode = chainRes.nodes.find((n) => n.id === 'ask')!;
		expect(mainAfterNodes[0].position.x).toBe(askNode.position.x);
		// Rejoin edge from e2 to main-after exists
		expect(chainRes.edges.some((e) => e.source === 'e2' && e.target === 'main-after')).toBe(true);

		// Out-of-order conditionalPaths preserves origIdx, and direct-to-merge preserves tail.slot
		const cpPlan: ExecutionPlan = {
			entryPoint: 'router',
			steps: {
				router: {
					id: 'router',
					name: 'Check',
					stepType: 'Http',
					conditionalPaths: [
						{ priority: 2, condition: { logic: 'and', rules: [] }, next: 'merge-s' },
						{ priority: 1, condition: { logic: 'and', rules: [] }, next: 'p-high' }
					],
					next: 'merge-s'
				},
				'p-high': { id: 'p-high', name: 'High', stepType: 'Slack', next: 'merge-s' },
				'merge-s': { id: 'merge-s', name: 'After', stepType: 'Http', next: 'f1' },
				f1: { id: 'f1', name: 'Done', stepType: 'Finish' }
			}
		};
		const cpRes = layoutExecutionPlan(cpPlan);
		const pill1 = cpRes.nodes.find((n) => n.type === 'pill' && n.data.label.startsWith('1 ·'))!;
		const pill2 = cpRes.nodes.find((n) => n.type === 'pill' && n.data.label.startsWith('2 ·'))!;
		const edgeHigh = cpRes.edges.find((e) => e.source === pill1.id && e.target === 'p-high')!;
		expect(edgeHigh.data?.insertTarget).toEqual({
			kind: 'conditional-path',
			fromStepId: 'router',
			pathIndex: 1
		});
		const edgeMerge = cpRes.edges.find((e) => e.source === pill2.id && e.target === 'merge-s')!;
		expect(edgeMerge.data?.insertTarget).toEqual({
			kind: 'conditional-path',
			fromStepId: 'router',
			pathIndex: 0
		});
	});

	it('handles nested direct-to-outer-merge arms, empty null columns, onError recovery to Finish, and distinct Finish arms in A run mode', () => {
		// 1. Nested Switch inside outer Condition whose arms jump directly to outer-merge (in stopAtIds)
		const nestedMergePlan: ExecutionPlan = {
			entryPoint: 'outer',
			steps: {
				outer: {
					id: 'outer',
					name: 'Outer',
					stepType: 'Condition',
					onTrue: 'inner-sw',
					onFalse: 'outer-merge'
				},
				'inner-sw': {
					id: 'inner-sw',
					name: 'Inner',
					stepType: 'Switch',
					cases: [
						{ value: 'a', label: 'CaseA', next: 'a-step' },
						{ value: 'b', label: 'CaseB', next: 'outer-merge' }
					],
					defaultCase: 'outer-merge'
				},
				'a-step': { id: 'a-step', name: 'Step A', stepType: 'Http', next: 'outer-merge' },
				'outer-merge': { id: 'outer-merge', name: 'Merge', stepType: 'Slack', next: 'fin' },
				fin: { id: 'fin', name: 'Done', stepType: 'Finish' }
			}
		};
		const mkRunStep = (
			stepId: string,
			stepName: string,
			stepType: string,
			status: 'completed' | 'failed' | 'not_run'
		) => ({
			stepId,
			number: 1,
			stepName,
			stepType,
			kindLabel: stepType,
			named: true,
			status,
			startedAt: status === 'not_run' ? null : '2026-11-27T10:00:00Z',
			durationMs: status === 'not_run' ? null : 10,
			inputs: null,
			outputs: status === 'completed' ? { ok: true } : null,
			error: status === 'failed' ? { code: 'ERR', message: 'Boom' } : null,
			connection: null,
			attempts: []
		});

		const caseARes = layoutExecutionPlan(nestedMergePlan, {
			runMode: true,
			runSteps: [
				mkRunStep('outer', 'Outer', 'Condition', 'completed'),
				mkRunStep('inner-sw', 'Inner', 'Switch', 'completed'),
				mkRunStep('a-step', 'Step A', 'Http', 'completed'),
				mkRunStep('outer-merge', 'Merge', 'Slack', 'completed')
			]
		});
		const innerPillsA = caseARes.nodes.filter(
			(n) => n.type === 'pill' && n.data.ownerStepId === 'inner-sw'
		);
		expect(
			innerPillsA.filter((p) => p.type === 'pill' && !p.data.faded).map((p) => p.data.label)
		).toEqual(['CaseA']);

		const otherwiseRes = layoutExecutionPlan(nestedMergePlan, {
			runMode: true,
			runSteps: [
				mkRunStep('outer', 'Outer', 'Condition', 'completed'),
				mkRunStep('inner-sw', 'Inner', 'Switch', 'completed'),
				mkRunStep('a-step', 'Step A', 'Http', 'not_run'),
				mkRunStep('outer-merge', 'Merge', 'Slack', 'completed')
			]
		});
		const innerPillsOth = otherwiseRes.nodes.filter(
			(n) => n.type === 'pill' && n.data.ownerStepId === 'inner-sw'
		);
		expect(
			innerPillsOth.filter((p) => p.type === 'pill' && !p.data.faded).map((p) => p.data.label)
		).toEqual(['Otherwise']);

		// 2. Empty branch columns (targetId === null) in Switch and partial Condition
		const emptyColSwitch: ExecutionPlan = {
			entryPoint: 'sw',
			steps: {
				sw: {
					id: 'sw',
					name: 'Route',
					stepType: 'Switch',
					cases: [
						{ value: 'a', label: 'A', next: 'sa' },
						{ value: 'b', label: 'B', next: null }
					],
					defaultCase: null
				},
				sa: { id: 'sa', name: 'SA', stepType: 'Http' }
			}
		};
		const emptySwRes = layoutExecutionPlan(emptyColSwitch, {
			runMode: true,
			runSteps: [
				mkRunStep('sw', 'Route', 'Switch', 'completed'),
				mkRunStep('sa', 'SA', 'Http', 'not_run')
			]
		});
		const swPills = emptySwRes.nodes.filter(
			(n) => n.type === 'pill' && n.data.ownerStepId === 'sw'
		);
		expect(swPills.find((p) => p.data.label === 'A')?.data.faded).toBe(true);
		expect(swPills.find((p) => p.data.label === 'B')?.data.faded).toBe(true);
		const othPill = swPills.find((p) => p.data.label === 'Otherwise')!;
		expect(othPill.data.faded).toBe(false);
		const othEdge = emptySwRes.edges.find((e) => e.source === othPill.id)!;
		const othImplicitEnd = emptySwRes.nodes.find((n) => n.id === othEdge.target)!;
		expect(othImplicitEnd.type === 'endPill' && othImplicitEnd.data.faded).toBe(false);

		const partialCond: ExecutionPlan = {
			entryPoint: 'c',
			steps: {
				c: { id: 'c', name: 'Cond', stepType: 'Condition', onTrue: 'sa', onFalse: null },
				sa: { id: 'sa', name: 'SA', stepType: 'Http' }
			}
		};
		const partialCondRes = layoutExecutionPlan(partialCond, {
			runMode: true,
			runSteps: [
				mkRunStep('c', 'Cond', 'Condition', 'completed'),
				mkRunStep('sa', 'SA', 'Http', 'not_run')
			]
		});
		const saNode = partialCondRes.nodes.find((n) => n.id === 'sa')!;
		const noPill = partialCondRes.nodes.find((n) => n.type === 'pill' && n.data.label === 'No')!;
		expect(saNode.type === 'step' && saNode.data.faded).toBe(true);
		expect(noPill.data.faded).toBe(false);
		const noEdge = partialCondRes.edges.find((e) => e.source === noPill.id)!;
		const noImplicitEnd = partialCondRes.nodes.find((n) => n.id === noEdge.target)!;
		expect(noImplicitEnd.type === 'endPill' && noImplicitEnd.data.faded).toBe(false);

		const emptyColsCond: ExecutionPlan = {
			entryPoint: 'c',
			steps: {
				c: { id: 'c', name: 'Cond', stepType: 'Condition', onTrue: null, onFalse: null }
			}
		};
		const emptyColsCondRes = layoutExecutionPlan(emptyColsCond, {
			runMode: true,
			runSteps: [mkRunStep('c', 'Cond', 'Condition', 'completed')]
		});
		const yesColPill = emptyColsCondRes.nodes.find(
			(n) => n.type === 'pill' && n.data.label === 'Yes'
		)!;
		const noColPill = emptyColsCondRes.nodes.find(
			(n) => n.type === 'pill' && n.data.label === 'No'
		)!;
		expect(yesColPill.data.faded).toBe(true);
		expect(noColPill.data.faded).toBe(false);
		const noColEdge = emptyColsCondRes.edges.find((e) => e.source === noColPill.id)!;
		const noColEnd = emptyColsCondRes.nodes.find((n) => n.id === noColEdge.target)!;
		expect(noColEnd.type === 'endPill' && noColEnd.data.faded).toBe(false);

		// 3. onError recovery to Finish does not fade reached Finish copy
		const recoverPlan: ExecutionPlan = {
			entryPoint: 's1',
			steps: {
				s1: { id: 's1', name: 'Call API', stepType: 'Http', onError: 'err1', next: 'fin' },
				err1: { id: 'err1', name: 'Recover', stepType: 'Slack', next: 'fin' },
				fin: { id: 'fin', name: 'Done', stepType: 'Finish' }
			}
		};
		const recoverRes = layoutExecutionPlan(recoverPlan, {
			runMode: true,
			runSteps: [
				mkRunStep('s1', 'Call API', 'Http', 'failed'),
				mkRunStep('err1', 'Recover', 'Slack', 'completed')
			]
		});
		const endNodes = recoverRes.nodes.filter((n) => n.type === 'endPill');
		const s1End = endNodes.find((n) => n.data.afterStepId === 's1')!;
		const err1End = endNodes.find((n) => n.data.afterStepId === 'err1')!;
		expect(s1End.data.faded).toBe(true);
		expect(s1End.data.runStatus).toBeUndefined();
		expect(err1End.data.faded).toBe(false);
		expect(err1End.data.runStatus).toBe('completed');

		// 4. Condition branching to two distinct Finish steps never activates both
		const twoFinCond: ExecutionPlan = {
			entryPoint: 'c',
			steps: {
				c: { id: 'c', name: 'Check', stepType: 'Condition', onTrue: 'f-yes', onFalse: 'f-no' },
				'f-yes': { id: 'f-yes', name: 'Approved', stepType: 'Finish' },
				'f-no': { id: 'f-no', name: 'Rejected', stepType: 'Finish' }
			}
		};
		const twoFinExplicit = layoutExecutionPlan(twoFinCond, {
			runMode: true,
			runSteps: [
				mkRunStep('c', 'Check', 'Condition', 'completed'),
				mkRunStep('f-no', 'Rejected', 'Finish', 'completed')
			]
		});
		expect(
			twoFinExplicit.nodes.find((n) => n.type === 'endPill' && n.data.stepId === 'f-yes')?.data
				.faded
		).toBe(true);
		expect(
			twoFinExplicit.nodes.find((n) => n.type === 'endPill' && n.data.stepId === 'f-no')?.data.faded
		).toBe(false);

		const twoFinNoRunSteps = layoutExecutionPlan(twoFinCond, {
			runMode: true,
			runSteps: [mkRunStep('c', 'Check', 'Condition', 'completed')]
		});
		const activeEndCount = twoFinNoRunSteps.nodes.filter(
			(n) => n.type === 'endPill' && !n.data.faded
		).length;
		expect(activeEndCount).toBe(1);
	});

	it('trims whitespace-only errorCode, updates END_PILL_WIDTH=280 bounds cleanly, and lays out nested Split -> Split and Split -> While -> Finish', () => {
		expect(END_PILL_WIDTH).toBe(280);

		// 1. Whitespace vs padded errorCode
		const errPlan: ExecutionPlan = {
			entryPoint: 'c',
			steps: {
				c: { id: 'c', name: 'Branch', stepType: 'Condition', onTrue: 'e-ws', onFalse: 'e-pad' },
				'e-ws': { id: 'e-ws', name: '', stepType: 'Error', errorCode: '   ' },
				'e-pad': { id: 'e-pad', name: '', stepType: 'Error', errorCode: '  BUDGET_TOO_LOW  ' }
			}
		};
		const errRes = layoutExecutionPlan(errPlan);
		const wsNode = errRes.nodes.find((n) => n.type === 'endPill' && n.data.stepId === 'e-ws');
		const padNode = errRes.nodes.find((n) => n.type === 'endPill' && n.data.stepId === 'e-pad');
		expect(wsNode?.type === 'endPill' && wsNode.data.detail).toBeNull();
		expect(padNode?.type === 'endPill' && padNode.data.detail).toBe('BUDGET_TOO_LOW');
		expectNoNodeOverlaps(errRes.nodes);

		// 2. END_PILL_WIDTH (280) bounds on empty Split box, Parallel without joinStepId, linear implicit end, and side-path Condition
		const emptyBoxRes = layoutExecutionPlan({
			entryPoint: 'sp-empty',
			steps: {
				'sp-empty': { id: 'sp-empty', name: 'Empty loop', stepType: 'Split', loopBody: null }
			}
		});
		const emptyBox = emptyBoxRes.nodes.find((n) => n.id === 'sp-empty')!;
		const emptyInnerEnd = emptyBoxRes.nodes.find(
			(n) => n.type === 'endPill' && n.data.afterTarget?.kind === 'loop-body'
		)!;
		expect(emptyBox.position.x).toBeLessThanOrEqual(emptyInnerEnd.position.x);
		expect(emptyBox.position.x + (emptyBox.width ?? 0)).toBeGreaterThanOrEqual(
			emptyInnerEnd.position.x + END_PILL_WIDTH
		);
		expectNoNodeOverlaps(emptyBoxRes.nodes);

		const parOpenRes = layoutExecutionPlan({
			entryPoint: 'p1',
			steps: {
				p1: {
					id: 'p1',
					name: 'Par',
					stepType: 'Parallel',
					branches: [
						{ id: 'b1', label: 'A', entryPoint: 's1' },
						{ id: 'b2', label: 'B', entryPoint: 's2' }
					],
					joinStepId: null
				},
				s1: { id: 's1', name: 'S1', stepType: 'Http' },
				s2: { id: 's2', name: 'S2', stepType: 'Http' }
			}
		});
		expectNoNodeOverlaps(parOpenRes.nodes);

		const linearImplicitRes = layoutExecutionPlan({
			entryPoint: 's1',
			steps: {
				s1: { id: 's1', name: 'Single', stepType: 'Http' }
			}
		});
		expect(linearImplicitRes.bounds.minX).toBeLessThanOrEqual(-END_PILL_WIDTH / 2);
		expect(linearImplicitRes.bounds.maxX).toBeGreaterThanOrEqual(END_PILL_WIDTH / 2);
		expectNoNodeOverlaps(linearImplicitRes.nodes);

		const sideCondRes = layoutExecutionPlan({
			entryPoint: 'cond',
			steps: {
				cond: {
					id: 'cond',
					name: 'Check',
					stepType: 'Condition',
					onTrue: 'main-step',
					onFalse: 'side-step'
				},
				'main-step': { id: 'main-step', name: 'Main', stepType: 'Http' },
				'side-step': { id: 'side-step', name: 'Side', stepType: 'Slack' }
			}
		});
		expectNoNodeOverlaps(sideCondRes.nodes);

		// 3. Nested Split -> Split (depth >= 2) and Split -> While -> Finish preserving inForEach
		const nestedSplitPlan: ExecutionPlan = {
			entryPoint: 'outer-split',
			steps: {
				'outer-split': {
					id: 'outer-split',
					name: 'Each batch',
					stepType: 'Split',
					loopBody: 'inner-split',
					next: 'f-done'
				},
				'inner-split': {
					id: 'inner-split',
					name: 'Each item',
					stepType: 'Split',
					loopBody: 'inner-while',
					next: 'f-batch'
				},
				'inner-while': {
					id: 'inner-while',
					name: 'Retry item',
					stepType: 'While',
					loopBody: 'item-http',
					next: 'f-item'
				},
				'item-http': { id: 'item-http', name: 'Process item', stepType: 'Http' },
				'f-item': {
					id: 'f-item',
					name: 'Item done',
					stepType: 'Finish',
					outputs: { ok: { type: 'immediate', value: true } }
				},
				'f-batch': { id: 'f-batch', name: 'Batch done', stepType: 'Finish' },
				'f-done': { id: 'f-done', name: 'Done', stepType: 'Finish' }
			}
		};
		const nestedSplitRes = layoutExecutionPlan(nestedSplitPlan);
		expectNoNodeOverlaps(nestedSplitRes.nodes);
		const outerBox = nestedSplitRes.nodes.find((n) => n.id === 'outer-split')!;
		const innerBox = nestedSplitRes.nodes.find((n) => n.id === 'inner-split')!;
		const whileBox = nestedSplitRes.nodes.find((n) => n.id === 'inner-while')!;
		expect(outerBox.type).toBe('box');
		expect(innerBox.type).toBe('box');
		expect(whileBox.type).toBe('box');
		expect(outerBox.position.x).toBeLessThan(innerBox.position.x);
		expect(outerBox.width ?? 0).toBeGreaterThan(innerBox.width ?? 0);
		expect(innerBox.position.y).toBeGreaterThanOrEqual(outerBox.position.y + 70);
		const itemFinish = nestedSplitRes.nodes.find(
			(n) => n.type === 'endPill' && n.data.stepId === 'f-item'
		);
		expect(itemFinish?.type === 'endPill' && itemFinish.data.detail).toBe('Each item returns ok');
	});

	it('marks empty parallel branch edges with emptyPrompt even when joinStepId is set', () => {
		const plan: ExecutionPlan = {
			entryPoint: 'par',
			steps: {
				par: {
					id: 'par',
					name: 'At the same time',
					stepType: 'Parallel',
					branches: [
						{ id: 'b1', label: 'Branch 1', entryPoint: null },
						{ id: 'b2', label: 'Branch 2', entryPoint: null }
					],
					joinStepId: 'after'
				},
				after: { id: 'after', name: 'Notify', stepType: 'Slack', next: 'fin' },
				fin: { id: 'fin', name: 'Done', stepType: 'Finish' }
			}
		};
		const res = layoutExecutionPlan(plan);
		const branchEdges = res.edges.filter(
			(e) =>
				e.target === 'join:par' &&
				e.data?.insertTarget?.kind === 'parallel-branch' &&
				e.data?.emptyPrompt === true
		);
		expect(branchEdges).toHaveLength(2);
	});
});
