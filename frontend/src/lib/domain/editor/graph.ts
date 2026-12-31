import type {
	ConditionExpr,
	ExecutionPlan,
	ExecutionStep,
	Id,
	RunDetail,
	RunStep,
	WorkflowNote
} from '#lib/api/types.js';
import { getStepKindMeta, isHelperStepType } from './catalog.js';

export type BranchEdgeSlot =
	| { kind: 'next' }
	| { kind: 'onTrue' }
	| { kind: 'onFalse' }
	| { kind: 'defaultCase' }
	| { kind: 'switch-case'; caseIndex: number }
	| { kind: 'conditional-path'; pathIndex: number }
	| { kind: 'parallel-branch'; branchId: Id }
	| { kind: 'parallel-join' }
	| { kind: 'loop-body' }
	| { kind: 'error-default' }
	| { kind: 'error-path'; pathIndex: number }
	| { kind: 'on-wait' };

export type EdgeInsertTarget =
	| { kind: 'entry' }
	| { kind: 'step-next'; fromStepId: Id }
	| { kind: 'before-finish-copy'; fromStepId: Id; edgeSlot: BranchEdgeSlot; finishStepId: Id }
	| { kind: 'conditional'; fromStepId: Id; branch: 'onTrue' | 'onFalse' }
	| { kind: 'switch-case'; fromStepId: Id; caseIndex: number }
	| { kind: 'switch-default'; fromStepId: Id }
	| { kind: 'parallel-branch'; fromStepId: Id; branchId: Id }
	| { kind: 'parallel-join'; fromStepId: Id }
	| { kind: 'conditional-path'; fromStepId: Id; pathIndex: number }
	| { kind: 'loop-body'; boxStepId: Id }
	| { kind: 'error-default'; fromStepId: Id }
	| { kind: 'error-path'; fromStepId: Id; pathIndex: number }
	| { kind: 'on-wait'; fromStepId: Id };

export type BranchShapeKind = 'side-path' | 'columns' | 'parallel-join' | 'box' | 'linear' | 'end';

export interface FinishCallerRef {
	fromStepId: Id;
	label: string;
	slot: BranchEdgeSlot;
	target: EdgeInsertTarget;
}

export interface FinishCopyInfo {
	finishStepId: Id;
	totalCopies: number;
	callers: FinishCallerRef[];
}

export interface OrphanGroupMeta {
	id: string;
	rootStepId: Id;
	stepIds: Id[];
	label: string;
}

export interface PlanGraphMeta {
	reachableStepIds: Set<Id>;
	foldedHelpersByHost: Map<Id, ExecutionStep[]>;
	hostByHelperId: Map<Id, Id>;
	finishCopies: Map<Id, FinishCopyInfo>;
	orphanGroups: OrphanGroupMeta[];
	mainPathIds: Set<Id>;
	unpinnedNotes: WorkflowNote[];
	notesByStepId: Map<Id, WorkflowNote[]>;
	scopeByStepId: Map<Id, Id[]>;
	branchShapeByStep: Map<Id, BranchShapeKind>;
	maxDepthByStep: Map<Id, number>;
	sideArmByConditionId: Map<Id, 'onTrue' | 'onFalse'>;
}

export interface AvailableValueEntry {
	key: string;
	stepId?: Id;
	path: string;
	label: string;
	sourceLabel: string;
	type: string;
	guaranteed: boolean;
	previewValue: unknown;
	scopeKind: 'input' | 'step' | 'loop_item' | 'loop_round' | 'error' | 'variable';
}

export interface AvailableValueScope {
	entries: AvailableValueEntry[];
	byStepId: Map<Id, AvailableValueEntry[]>;
}

export interface MutationResult {
	plan: ExecutionPlan;
	createdStepId?: Id;
	removedStepIds?: Id[];
	confirmRequired?: { kind: 'last-finish-copy'; stepId: Id };
}

export function getOutgoingEdges(
	step: ExecutionStep
): { targetId: Id; slot: BranchEdgeSlot; label: string }[] {
	const edges: { targetId: Id; slot: BranchEdgeSlot; label: string }[] = [];
	if (step.stepType === 'Condition' || step.stepType === 'Conditional') {
		if (step.onTrue) edges.push({ targetId: step.onTrue, slot: { kind: 'onTrue' }, label: 'Yes' });
		if (step.onFalse)
			edges.push({ targetId: step.onFalse, slot: { kind: 'onFalse' }, label: 'No' });
	} else if (step.stepType === 'Switch') {
		(step.cases ?? []).forEach((c, idx) => {
			if (c.next) {
				edges.push({
					targetId: c.next,
					slot: { kind: 'switch-case', caseIndex: idx },
					label: c.label || String(c.value)
				});
			}
		});
		if (step.defaultCase) {
			edges.push({ targetId: step.defaultCase, slot: { kind: 'defaultCase' }, label: 'Otherwise' });
		}
		if (step.next) {
			edges.push({ targetId: step.next, slot: { kind: 'next' }, label: 'Next' });
		}
	} else if (step.stepType === 'Parallel') {
		for (const b of step.branches ?? []) {
			if (b.entryPoint) {
				edges.push({
					targetId: b.entryPoint,
					slot: { kind: 'parallel-branch', branchId: b.id },
					label: b.label || 'Branch'
				});
			}
		}
		if (step.joinStepId) {
			edges.push({
				targetId: step.joinStepId,
				slot: { kind: 'parallel-join' },
				label: 'All finished'
			});
		}
	} else {
		if (step.loopBody) {
			edges.push({ targetId: step.loopBody, slot: { kind: 'loop-body' }, label: 'Inside' });
		}
		if (step.next) {
			edges.push({ targetId: step.next, slot: { kind: 'next' }, label: 'Next' });
		}
	}

	(step.conditionalPaths ?? []).forEach((p, idx) => {
		if (p.next) {
			edges.push({
				targetId: p.next,
				slot: { kind: 'conditional-path', pathIndex: idx },
				label: `${p.priority || idx + 1} · when`
			});
		}
	});
	if (step.onError) {
		edges.push({ targetId: step.onError, slot: { kind: 'error-default' }, label: 'If it fails' });
	}
	(step.errorPaths ?? []).forEach((p, idx) => {
		if (p.next) {
			edges.push({
				targetId: p.next,
				slot: { kind: 'error-path', pathIndex: idx },
				label: `Error ${p.priority || idx + 1}`
			});
		}
	});
	if (step.onWait) {
		edges.push({ targetId: step.onWait, slot: { kind: 'on-wait' }, label: 'Before waiting' });
	}
	return edges;
}

export function getAllReferencedStepIds(step: ExecutionStep): Id[] {
	return getOutgoingEdges(step).map((e) => e.targetId);
}

export function slotToInsertTarget(
	fromStepId: Id,
	slot: BranchEdgeSlot,
	finishStepId?: Id
): EdgeInsertTarget {
	if (finishStepId) {
		return { kind: 'before-finish-copy', fromStepId, edgeSlot: slot, finishStepId };
	}
	switch (slot.kind) {
		case 'next':
			return { kind: 'step-next', fromStepId };
		case 'onTrue':
			return { kind: 'conditional', fromStepId, branch: 'onTrue' };
		case 'onFalse':
			return { kind: 'conditional', fromStepId, branch: 'onFalse' };
		case 'defaultCase':
			return { kind: 'switch-default', fromStepId };
		case 'switch-case':
			return { kind: 'switch-case', fromStepId, caseIndex: slot.caseIndex };
		case 'conditional-path':
			return { kind: 'conditional-path', fromStepId, pathIndex: slot.pathIndex };
		case 'parallel-branch':
			return { kind: 'parallel-branch', fromStepId, branchId: slot.branchId };
		case 'parallel-join':
			return { kind: 'parallel-join', fromStepId };
		case 'loop-body':
			return { kind: 'loop-body', boxStepId: fromStepId };
		case 'error-default':
			return { kind: 'error-default', fromStepId };
		case 'error-path':
			return { kind: 'error-path', fromStepId, pathIndex: slot.pathIndex };
		case 'on-wait':
			return { kind: 'on-wait', fromStepId };
	}
}

export function analyzePlan(plan: ExecutionPlan): PlanGraphMeta {
	const steps = plan.steps ?? {};
	const reachableStepIds = new Set<Id>();
	const scopeByStepId = new Map<Id, Id[]>();
	const inDegree = new Map<Id, number>();

	// Reachability & box scope DFS
	const visitScope = (id: Id | null | undefined, scope: Id[]) => {
		if (!id || !steps[id]) return;
		const existingScope = scopeByStepId.get(id);
		if (!existingScope) {
			scopeByStepId.set(id, scope);
		}
		if (reachableStepIds.has(id)) return;
		reachableStepIds.add(id);
		const st = steps[id];
		const childScope =
			st.stepType === 'Split' || st.stepType === 'While' ? [...scope, st.id] : scope;

		for (const e of getOutgoingEdges(st)) {
			if (!steps[e.targetId]) continue;
			inDegree.set(e.targetId, (inDegree.get(e.targetId) ?? 0) + 1);
			if (e.slot.kind === 'loop-body') {
				visitScope(e.targetId, childScope);
			} else {
				visitScope(e.targetId, scope);
			}
		}
	};

	if (plan.entryPoint && steps[plan.entryPoint]) {
		visitScope(plan.entryPoint, []);
	}

	// Memoized longest chain depth for main-path tie-breaking
	const maxDepthByStep = new Map<Id, number>();
	const computeDepth = (id: Id | null | undefined, stack: Set<Id>): number => {
		if (!id || !steps[id]) return 0;
		if (maxDepthByStep.has(id)) return maxDepthByStep.get(id)!;
		if (stack.has(id)) return 0;
		stack.add(id);
		const st = steps[id];
		let best = 0;
		for (const e of getOutgoingEdges(st)) {
			if (
				e.slot.kind === 'error-default' ||
				e.slot.kind === 'error-path' ||
				e.slot.kind === 'on-wait' ||
				e.slot.kind === 'loop-body'
			) {
				continue;
			}
			best = Math.max(best, computeDepth(e.targetId, stack));
		}
		stack.delete(id);
		const res = 1 + best;
		maxDepthByStep.set(id, res);
		return res;
	};
	for (const id of Object.keys(steps)) {
		computeDepth(id, new Set());
	}

	// Notes grouping
	const unpinnedNotes: WorkflowNote[] = [];
	const notesByStepId = new Map<Id, WorkflowNote[]>();
	for (const note of plan.notes ?? []) {
		if (note.anchorStepId && steps[note.anchorStepId]) {
			const list = notesByStepId.get(note.anchorStepId) ?? [];
			list.push(note);
			notesByStepId.set(note.anchorStepId, list);
		} else {
			unpinnedNotes.push(note);
		}
	}

	// Branch shape classification per step
	const branchShapeByStep = new Map<Id, BranchShapeKind>();
	const sideArmByConditionId = new Map<Id, 'onTrue' | 'onFalse'>();
	for (const st of Object.values(steps)) {
		if (st.stepType === 'Finish' || st.stepType === 'Error') {
			branchShapeByStep.set(st.id, 'end');
			continue;
		}
		if (st.stepType === 'Split' || st.stepType === 'While') {
			branchShapeByStep.set(st.id, 'box');
			continue;
		}
		if (st.stepType === 'Parallel') {
			branchShapeByStep.set(st.id, 'parallel-join');
			continue;
		}
		if (st.stepType === 'Condition' || st.stepType === 'Conditional') {
			const tStep = st.onTrue ? steps[st.onTrue] : undefined;
			const fStep = st.onFalse ? steps[st.onFalse] : undefined;
			const isShortEnd = (target?: ExecutionStep) =>
				!target || target.stepType === 'Finish' || target.stepType === 'Error';
			if (isShortEnd(fStep) && !isShortEnd(tStep)) {
				branchShapeByStep.set(st.id, 'side-path');
				sideArmByConditionId.set(st.id, 'onFalse');
			} else if (isShortEnd(tStep) && !isShortEnd(fStep)) {
				branchShapeByStep.set(st.id, 'side-path');
				sideArmByConditionId.set(st.id, 'onTrue');
			} else {
				branchShapeByStep.set(st.id, 'columns');
			}
			continue;
		}
		if (st.stepType === 'Switch') {
			const hasRoutes = Boolean(st.defaultCase) || Boolean(st.cases?.some((c) => Boolean(c.next)));
			branchShapeByStep.set(st.id, hasRoutes ? 'columns' : 'linear');
			continue;
		}
		if ((st.conditionalPaths ?? []).length > 0) {
			branchShapeByStep.set(st.id, 'columns');
			continue;
		}
		branchShapeByStep.set(st.id, 'linear');
	}

	// Shared Finish copies across callers
	const callersByFinish = new Map<Id, FinishCallerRef[]>();
	for (const st of Object.values(steps)) {
		if (!reachableStepIds.has(st.id)) continue;
		for (const e of getOutgoingEdges(st)) {
			const target = steps[e.targetId];
			if (target?.stepType === 'Finish') {
				const list = callersByFinish.get(target.id) ?? [];
				list.push({
					fromStepId: st.id,
					label: e.label,
					slot: e.slot,
					target: slotToInsertTarget(st.id, e.slot, target.id)
				});
				callersByFinish.set(target.id, list);
			}
		}
	}
	const finishCopies = new Map<Id, FinishCopyInfo>();
	for (const [finishStepId, callers] of callersByFinish) {
		finishCopies.set(finishStepId, {
			finishStepId,
			totalCopies: callers.length,
			callers
		});
	}

	// Helper folding: fixed list of value-preparation steps folding into next card
	const foldedHelpersByHost = new Map<Id, ExecutionStep[]>();
	const hostByHelperId = new Map<Id, Id>();
	const hasExtraEdges = (st: ExecutionStep) =>
		Boolean(
			st.onError ||
			st.onWait ||
			(st.conditionalPaths?.length ?? 0) > 0 ||
			(st.errorPaths?.length ?? 0) > 0 ||
			(notesByStepId.get(st.id)?.length ?? 0) > 0
		);

	const canFoldHelper = (st: ExecutionStep): Id | null => {
		if (!reachableStepIds.has(st.id)) return null;
		if (!isHelperStepType(st.stepType)) return null;
		if ((inDegree.get(st.id) ?? 0) > 1) return null;
		if (hasExtraEdges(st)) return null;
		if (!st.next || !steps[st.next]) return null;
		const nextStep = steps[st.next];
		const nextMeta = getStepKindMeta(nextStep);
		if (nextMeta.isTerminal) return null;
		if ((inDegree.get(nextStep.id) ?? 0) !== 1) return null;
		const s1 = scopeByStepId.get(st.id) ?? [];
		const s2 = scopeByStepId.get(nextStep.id) ?? [];
		if (s1.join('|') !== s2.join('|')) return null;
		return nextStep.id;
	};

	// Resolve chains of helpers into their ultimate non-helper host
	const resolveHost = (stepId: Id, seen = new Set<Id>()): Id | null => {
		if (seen.has(stepId)) return null;
		seen.add(stepId);
		const st = steps[stepId];
		if (!st) return null;
		const nextId = canFoldHelper(st);
		if (!nextId) return null;
		const nextStep = steps[nextId];
		if (isHelperStepType(nextStep.stepType)) {
			return resolveHost(nextId, seen);
		}
		return nextId;
	};

	// Walk in topological/reachable order to keep helper list upstream->downstream
	const walkOrdered = (id: Id | null | undefined, visited = new Set<Id>()) => {
		if (!id || visited.has(id) || !steps[id]) return;
		visited.add(id);
		const st = steps[id];
		const hostId = resolveHost(st.id);
		if (hostId && hostId !== st.id) {
			const list = foldedHelpersByHost.get(hostId) ?? [];
			list.push(st);
			foldedHelpersByHost.set(hostId, list);
			hostByHelperId.set(st.id, hostId);
		}
		for (const e of getOutgoingEdges(st)) {
			walkOrdered(e.targetId, visited);
		}
	};
	walkOrdered(plan.entryPoint);

	// Main path identification (furthest depth at splits)
	const mainPathIds = new Set<Id>();
	const traceMain = (id: Id | null | undefined) => {
		if (!id || !steps[id] || mainPathIds.has(id)) return;
		mainPathIds.add(id);
		const st = steps[id];
		if (st.stepType === 'Condition' || st.stepType === 'Conditional') {
			const sideArm = sideArmByConditionId.get(st.id);
			if (sideArm === 'onFalse') {
				traceMain(st.onTrue);
			} else if (sideArm === 'onTrue') {
				traceMain(st.onFalse);
			} else {
				const dTrue = computeDepth(st.onTrue, new Set());
				const dFalse = computeDepth(st.onFalse, new Set());
				traceMain(dTrue >= dFalse ? st.onTrue : st.onFalse);
			}
		} else if (st.stepType === 'Switch') {
			const candidates = [...(st.cases ?? []).map((c) => c.next), st.defaultCase, st.next].filter(
				(x): x is Id => Boolean(x && steps[x])
			);
			candidates.sort((a, b) => computeDepth(b, new Set()) - computeDepth(a, new Set()));
			if (candidates[0]) traceMain(candidates[0]);
		} else if (st.stepType === 'Parallel') {
			traceMain(st.joinStepId);
		} else {
			traceMain(st.next);
		}
	};
	traceMain(plan.entryPoint);

	// Disconnected orphan components
	const unreachableIds = Object.keys(steps).filter((id) => !reachableStepIds.has(id));
	const unreachableSet = new Set(unreachableIds);
	const unreachableInDegree = new Map<Id, number>();
	for (const id of unreachableIds) {
		const st = steps[id];
		for (const target of getAllReferencedStepIds(st)) {
			if (unreachableSet.has(target)) {
				unreachableInDegree.set(target, (unreachableInDegree.get(target) ?? 0) + 1);
			}
		}
	}
	const orphanRoots = unreachableIds
		.filter((id) => (unreachableInDegree.get(id) ?? 0) === 0)
		.sort();
	// Also pick up pure cycles with no zero-in-degree root
	const assignedOrphan = new Set<Id>();
	const orphanGroups: OrphanGroupMeta[] = [];
	const collectComponent = (rootId: Id): Id[] => {
		const comp: Id[] = [];
		const q: Id[] = [rootId];
		while (q.length > 0) {
			const cur = q.shift()!;
			if (assignedOrphan.has(cur) || !unreachableSet.has(cur)) continue;
			assignedOrphan.add(cur);
			comp.push(cur);
			const st = steps[cur];
			for (const nx of getAllReferencedStepIds(st)) {
				if (unreachableSet.has(nx) && !assignedOrphan.has(nx)) q.push(nx);
			}
		}
		return comp;
	};
	for (const rootId of [...orphanRoots, ...unreachableIds.sort()]) {
		if (assignedOrphan.has(rootId)) continue;
		const comp = collectComponent(rootId);
		if (comp.length === 0) continue;
		const rootStep = steps[rootId];
		orphanGroups.push({
			id: `orphan:${rootId}`,
			rootStepId: rootId,
			stepIds: comp,
			label: rootStep?.name?.trim() || getStepKindMeta(rootStep).label
		});
	}

	return {
		reachableStepIds,
		foldedHelpersByHost,
		hostByHelperId,
		finishCopies,
		orphanGroups,
		mainPathIds,
		unpinnedNotes,
		notesByStepId,
		scopeByStepId,
		branchShapeByStep,
		maxDepthByStep,
		sideArmByConditionId
	};
}

// ---------------------------------------------------------------- Value Scoping

function findRunStepForPlanStep(
	step: ExecutionStep,
	stepIndex: number,
	previewSteps?: RunStep[]
): RunStep | undefined {
	if (!previewSteps || previewSteps.length === 0) return undefined;
	return (
		previewSteps.find((rs) => rs.stepId === step.id) ??
		previewSteps.find((rs) => rs.number === stepIndex + 1 && rs.stepName === step.name)
	);
}

function isInsideErrorBranch(plan: ExecutionPlan, targetId: Id): boolean {
	const steps = plan.steps ?? {};
	const visited = new Set<Id>();
	const q: Id[] = [];
	for (const st of Object.values(steps)) {
		if (st.onError) q.push(st.onError);
		for (const ep of st.errorPaths ?? []) {
			if (ep.next) q.push(ep.next);
		}
	}
	while (q.length > 0) {
		const cur = q.shift()!;
		if (cur === targetId) return true;
		if (visited.has(cur)) continue;
		visited.add(cur);
		const st = steps[cur];
		if (!st) continue;
		for (const e of getOutgoingEdges(st)) {
			q.push(e.targetId);
		}
	}
	return false;
}

export function availableValuesAt(
	plan: ExecutionPlan,
	stepId: Id,
	previewSteps?: RunStep[],
	runDetail?: RunDetail
): AvailableValueScope {
	const steps = plan.steps ?? {};
	const entries: AvailableValueEntry[] = [];
	const byStepId = new Map<Id, AvailableValueEntry[]>();
	const meta = analyzePlan(plan);

	const pushEntry = (e: AvailableValueEntry) => {
		entries.push(e);
		const groupKey = e.stepId ?? `__${e.scopeKind}`;
		const list = byStepId.get(groupKey) ?? [];
		list.push(e);
		byStepId.set(groupKey, list);
	};

	// 1. Workflow inputs (always guaranteed)
	const runInputs =
		runDetail?.inputs && typeof runDetail.inputs === 'object' && !Array.isArray(runDetail.inputs)
			? (runDetail.inputs as Record<string, unknown>)
			: undefined;

	const runInputsLower = new Map<string, unknown>();
	if (runInputs) {
		for (const [rk, rv] of Object.entries(runInputs)) {
			const lower = rk.trim().toLowerCase();
			if (!runInputsLower.has(lower)) runInputsLower.set(lower, rv);
		}
	}
	const findRunInputValue = (key: string, label?: string | null): unknown => {
		if (!runInputs) return undefined;
		if (runInputs[key] !== undefined) return runInputs[key];
		if (label && runInputs[label] !== undefined) return runInputs[label];
		const keyLower = key.trim().toLowerCase();
		if (runInputsLower.has(keyLower)) return runInputsLower.get(keyLower);
		if (label) {
			const labelLower = label.trim().toLowerCase();
			if (runInputsLower.has(labelLower)) return runInputsLower.get(labelLower);
		}
		return undefined;
	};

	const seenInputKeys = new Set<string>();
	const seenInputLabels = new Set<string>();

	for (const [k, field] of Object.entries(plan.inputSchema ?? {})) {
		const label = field.label || k;
		seenInputKeys.add(k.trim().toLowerCase());
		seenInputLabels.add(label.trim().toLowerCase());
		pushEntry({
			key: `__input.${k}`,
			stepId: '__input',
			path: k,
			label,
			sourceLabel: 'Workflow input',
			type: field.type,
			guaranteed: true,
			previewValue: findRunInputValue(k, field.label) ?? field.default ?? null,
			scopeKind: 'input'
		});
	}
	if (runInputs) {
		for (const [k, v] of Object.entries(runInputs)) {
			const kLower = k.trim().toLowerCase();
			if (plan.inputSchema?.[k] || seenInputKeys.has(kLower) || seenInputLabels.has(kLower)) {
				continue;
			}
			seenInputKeys.add(kLower);
			seenInputLabels.add(kLower);
			pushEntry({
				key: `__input.${k}`,
				stepId: '__input',
				path: k,
				label: k,
				sourceLabel: 'Workflow input',
				type: typeof v,
				guaranteed: true,
				previewValue: v,
				scopeKind: 'input'
			});
		}
	}

	// 2. Loop context when inside Split / While boxes
	const scope = meta.scopeByStepId.get(stepId) ?? [];
	for (const boxId of scope) {
		const boxStep = steps[boxId];
		if (!boxStep) continue;
		const boxName = boxStep.name?.trim() || getStepKindMeta(boxStep).label;
		if (boxStep.stepType === 'Split') {
			pushEntry({
				key: `${boxId}.item`,
				stepId: '__loop',
				path: 'item',
				label: `This item · ${boxName}`,
				sourceLabel: boxName,
				type: 'object',
				guaranteed: true,
				previewValue: null,
				scopeKind: 'loop_item'
			});
			pushEntry({
				key: `${boxId}.index`,
				stepId: '__loop',
				path: 'index',
				label: `Position · ${boxName}`,
				sourceLabel: boxName,
				type: 'integer',
				guaranteed: true,
				previewValue: 0,
				scopeKind: 'loop_item'
			});
		} else if (boxStep.stepType === 'While') {
			pushEntry({
				key: `${boxId}.round`,
				stepId: '__loop',
				path: 'round',
				label: `Round number · ${boxName}`,
				sourceLabel: boxName,
				type: 'integer',
				guaranteed: true,
				previewValue: 1,
				scopeKind: 'loop_round'
			});
			pushEntry({
				key: `${boxId}.previousOutputs`,
				stepId: '__loop',
				path: 'previousOutputs',
				label: `Previous round · ${boxName}`,
				sourceLabel: boxName,
				type: 'object',
				guaranteed: false,
				previewValue: null,
				scopeKind: 'loop_round'
			});
		}
	}

	// 3. Error values when inside an error handler branch
	if (isInsideErrorBranch(plan, stepId)) {
		pushEntry({
			key: '__error.code',
			stepId: '__error',
			path: 'code',
			label: 'Error code',
			sourceLabel: 'If it fails',
			type: 'string',
			guaranteed: true,
			previewValue: 'TIMEOUT',
			scopeKind: 'error'
		});
		pushEntry({
			key: '__error.message',
			stepId: '__error',
			path: 'message',
			label: 'Error message',
			sourceLabel: 'If it fails',
			type: 'string',
			guaranteed: true,
			previewValue: 'Request timed out',
			scopeKind: 'error'
		});
		pushEntry({
			key: '__error.kind',
			stepId: '__error',
			path: 'kind',
			label: 'Error kind',
			sourceLabel: 'If it fails',
			type: 'string',
			guaranteed: true,
			previewValue: 'temporary',
			scopeKind: 'error'
		});
	}

	// 4. Upstream reachable steps + strict dominator check for guaranteed vs "may be missing"
	if (plan.entryPoint && steps[plan.entryPoint] && meta.reachableStepIds.has(stepId)) {
		const canReachTargetWithout = (
			startId: Id,
			targetId: Id,
			excludedId: Id,
			activePairs = new Set<string>(),
			stopBeforeId?: Id
		): boolean => {
			if (stopBeforeId && startId === stopBeforeId) return false;
			if (startId === targetId) return true;
			const pairKey = `${startId}->${targetId}:${stopBeforeId ?? ''}`;
			if (activePairs.has(pairKey)) return false;
			activePairs.add(pairKey);

			const visited = new Set<Id>();
			const q: Id[] = [startId];
			while (q.length > 0) {
				const cur = q.shift()!;
				if (stopBeforeId && cur === stopBeforeId) continue;
				if (cur === targetId) {
					activePairs.delete(pairKey);
					return true;
				}
				if (visited.has(cur)) continue;
				visited.add(cur);
				const st = steps[cur];
				if (!st) continue;

				if (cur === excludedId) {
					// excludedId did not complete normally: only error and onWait edges may still run
					for (const e of getOutgoingEdges(st)) {
						if (
							(e.slot.kind === 'error-default' ||
								e.slot.kind === 'error-path' ||
								e.slot.kind === 'on-wait') &&
							!visited.has(e.targetId)
						) {
							q.push(e.targetId);
						}
					}
					continue;
				}

				if (st.stepType === 'Parallel') {
					const nonEmptyBranches = (st.branches ?? []).filter(
						(b): b is { id: Id; label?: string; entryPoint: Id } =>
							Boolean(b.entryPoint && steps[b.entryPoint])
					);
					if (st.joinStepId && steps[st.joinStepId] && st.joinStepId !== excludedId) {
						const allBranchesReachJoin =
							nonEmptyBranches.length === 0 ||
							nonEmptyBranches.every((b) =>
								canReachTargetWithout(b.entryPoint, st.joinStepId!, excludedId, activePairs)
							);
						if (allBranchesReachJoin && !visited.has(st.joinStepId)) {
							q.push(st.joinStepId);
						}
					}
					for (const b of nonEmptyBranches) {
						if (
							canReachTargetWithout(
								b.entryPoint,
								targetId,
								excludedId,
								activePairs,
								st.joinStepId ?? undefined
							)
						) {
							activePairs.delete(pairKey);
							return true;
						}
					}
					for (const e of getOutgoingEdges(st)) {
						if (
							e.slot.kind !== 'parallel-branch' &&
							e.slot.kind !== 'parallel-join' &&
							!visited.has(e.targetId)
						) {
							q.push(e.targetId);
						}
					}
					continue;
				}

				for (const e of getOutgoingEdges(st)) {
					if (!visited.has(e.targetId)) {
						q.push(e.targetId);
					}
				}
			}
			activePairs.delete(pairKey);
			return false;
		};

		const canReachWithout = (excludedId: Id): boolean =>
			canReachTargetWithout(plan.entryPoint!, stepId, excludedId);

		// Collect ancestors of stepId in topological order
		const revAdj = new Map<Id, Id[]>();
		for (const st of Object.values(steps)) {
			if (!meta.reachableStepIds.has(st.id)) continue;
			for (const e of getOutgoingEdges(st)) {
				const list = revAdj.get(e.targetId) ?? [];
				list.push(st.id);
				revAdj.set(e.targetId, list);
			}
		}
		const ancestors = new Set<Id>();
		const aq: Id[] = [...(revAdj.get(stepId) ?? [])];
		while (aq.length > 0) {
			const cur = aq.shift()!;
			if (ancestors.has(cur) || cur === stepId) continue;
			ancestors.add(cur);
			for (const prev of revAdj.get(cur) ?? []) {
				if (!ancestors.has(prev)) aq.push(prev);
			}
		}

		// Order ancestors by entryPoint BFS
		const orderedAncestors: Id[] = [];
		const bfsVisited = new Set<Id>();
		const bq: Id[] = [plan.entryPoint];
		while (bq.length > 0) {
			const cur = bq.shift()!;
			if (bfsVisited.has(cur)) continue;
			bfsVisited.add(cur);
			if (ancestors.has(cur)) orderedAncestors.push(cur);
			const st = steps[cur];
			if (!st) continue;
			for (const e of getOutgoingEdges(st)) {
				if (!bfsVisited.has(e.targetId)) bq.push(e.targetId);
			}
		}

		const enclosingLoopIds = new Set(scope);
		orderedAncestors.forEach((ancId, idx) => {
			const anc = steps[ancId];
			if (!anc || anc.stepType === 'Finish' || anc.stepType === 'Error') return;
			if (enclosingLoopIds.has(ancId)) return;
			const guaranteed = !canReachWithout(ancId);
			const sourceLabel = anc.name?.trim() || getStepKindMeta(anc).label;
			const runStep = findRunStepForPlanStep(anc, idx, previewSteps);
			const runOut =
				runStep?.outputs && typeof runStep.outputs === 'object' && !Array.isArray(runStep.outputs)
					? (runStep.outputs as Record<string, unknown>)
					: undefined;

			const seenPaths = new Set<string>();
			const addField = (path: string, label: string, type: string, previewValue: unknown) => {
				if (seenPaths.has(path)) return;
				seenPaths.add(path);
				pushEntry({
					key: `${anc.id}.${path}`,
					stepId: anc.id,
					path,
					label,
					sourceLabel,
					type,
					guaranteed,
					previewValue,
					scopeKind: 'step'
				});
			};

			if (anc.outputSchema) {
				for (const [fKey, f] of Object.entries(anc.outputSchema)) {
					addField(fKey, f.label || fKey, f.type, runOut?.[fKey] ?? null);
				}
			}
			if (anc.outputs) {
				for (const fKey of Object.keys(anc.outputs)) {
					addField(fKey, fKey, typeof runOut?.[fKey], runOut?.[fKey] ?? null);
				}
			}
			if (anc.stepType === 'WaitForSignal' && anc.responseSchema) {
				for (const [fKey, f] of Object.entries(anc.responseSchema)) {
					addField(fKey, f.label || fKey, f.type, runOut?.[fKey] ?? null);
				}
			}
			if (anc.stepType === 'Switch' && !anc.cases?.some((c) => c.next) && !anc.defaultCase) {
				for (const c of anc.cases ?? []) {
					for (const fKey of Object.keys(c.outputs ?? {})) {
						addField(fKey, fKey, 'unknown', runOut?.[fKey] ?? null);
					}
				}
			}
			if (runOut) {
				for (const [fKey, val] of Object.entries(runOut)) {
					addField(fKey, fKey, Array.isArray(val) ? 'array' : typeof val, val);
				}
			}
			if (seenPaths.size === 0) {
				if (anc.stepType === 'Split') {
					addField('results', 'results', 'array', null);
					addField('completedCount', 'completed count', 'integer', null);
				} else if (anc.stepType === 'Table') {
					addField('rows', 'rows', 'array', null);
				} else {
					addField('output', 'output', 'object', runStep?.outputs ?? null);
				}
			}
		});
	}

	return { entries, byStepId };
}

// ---------------------------------------------------------------- Immutable Plan Mutations

function clonePlan(plan: ExecutionPlan): ExecutionPlan {
	return structuredClone(plan);
}

function setSlotTarget(
	steps: Record<Id, ExecutionStep>,
	target: EdgeInsertTarget,
	newTargetId: Id | null,
	plan: ExecutionPlan
): Id | null {
	if (target.kind === 'entry') {
		const prev = plan.entryPoint;
		plan.entryPoint = newTargetId;
		return prev;
	}
	if (target.kind === 'before-finish-copy') {
		const from = steps[target.fromStepId];
		if (!from) return null;
		const innerTarget = slotToInsertTarget(target.fromStepId, target.edgeSlot);
		return setSlotTarget(steps, innerTarget, newTargetId, plan);
	}
	const from = target.kind === 'loop-body' ? steps[target.boxStepId] : steps[target.fromStepId];
	if (!from) return null;

	switch (target.kind) {
		case 'step-next': {
			const prev = from.next ?? null;
			from.next = newTargetId;
			return prev;
		}
		case 'conditional': {
			const prev = from[target.branch] ?? null;
			from[target.branch] = newTargetId;
			return prev;
		}
		case 'switch-case': {
			const c = from.cases?.[target.caseIndex];
			if (!c) return null;
			const prev = c.next ?? null;
			c.next = newTargetId;
			return prev;
		}
		case 'switch-default': {
			const prev = from.defaultCase ?? null;
			from.defaultCase = newTargetId;
			return prev;
		}
		case 'parallel-branch': {
			const b = from.branches?.find((x) => x.id === target.branchId);
			if (!b) return null;
			const prev = b.entryPoint ?? null;
			b.entryPoint = newTargetId;
			return prev;
		}
		case 'parallel-join': {
			const prev = from.joinStepId ?? null;
			from.joinStepId = newTargetId;
			return prev;
		}
		case 'conditional-path': {
			const list = from.conditionalPaths;
			const p = list?.[target.pathIndex];
			if (!list || !p) return null;
			const prev = p.next ?? null;
			if (newTargetId === null) {
				list.splice(target.pathIndex, 1);
				list.forEach((item, idx) => {
					item.priority = idx + 1;
				});
			} else {
				p.next = newTargetId;
			}
			return prev;
		}
		case 'loop-body': {
			const prev = from.loopBody ?? null;
			from.loopBody = newTargetId;
			return prev;
		}
		case 'error-default': {
			const prev = from.onError ?? null;
			from.onError = newTargetId;
			return prev;
		}
		case 'error-path': {
			const list = from.errorPaths;
			const p = list?.[target.pathIndex];
			if (!list || !p) return null;
			const prev = p.next ?? null;
			if (newTargetId === null) {
				list.splice(target.pathIndex, 1);
				list.forEach((item, idx) => {
					item.priority = idx + 1;
				});
			} else {
				p.next = newTargetId;
			}
			return prev;
		}
		case 'on-wait': {
			const prev = from.onWait ?? null;
			from.onWait = newTargetId;
			return prev;
		}
	}
}

export function insertStepOnEdge(
	plan: ExecutionPlan,
	target: EdgeInsertTarget,
	step: ExecutionStep
): MutationResult {
	const nextPlan = clonePlan(plan);
	const newStep = structuredClone(step);
	const prevTargetId = setSlotTarget(nextPlan.steps, target, newStep.id, nextPlan);

	const isParallelJoinInsert =
		target.kind === 'parallel-join' ||
		(target.kind === 'before-finish-copy' && target.edgeSlot.kind === 'parallel-join');

	if (newStep.stepType !== 'Finish' && newStep.stepType !== 'Error' && prevTargetId) {
		if (newStep.stepType === 'Condition' || newStep.stepType === 'Conditional') {
			newStep.onTrue = prevTargetId;
		} else if (newStep.stepType === 'Parallel') {
			newStep.joinStepId = prevTargetId;
		} else {
			newStep.next = prevTargetId;
		}
	}

	if (isParallelJoinInsert) {
		const parId = target.fromStepId;
		const parStep = nextPlan.steps[parId];
		if (parStep?.stepType === 'Parallel') {
			const visited = new Set<Id>();
			const q: Id[] = [];
			for (const b of parStep.branches ?? []) {
				if (prevTargetId ? b.entryPoint === prevTargetId : !b.entryPoint) {
					b.entryPoint = newStep.id;
				} else if (b.entryPoint && nextPlan.steps[b.entryPoint]) {
					q.push(b.entryPoint);
				}
			}
			while (q.length > 0) {
				const cur = q.shift()!;
				if ((prevTargetId && cur === prevTargetId) || cur === newStep.id || visited.has(cur)) {
					continue;
				}
				visited.add(cur);
				const cs: ExecutionStep | undefined = nextPlan.steps[cur];
				if (!cs) continue;

				const enqueueIfNeeded = (nx: Id | null | undefined) => {
					if (nx && nx !== prevTargetId && nx !== newStep.id && !visited.has(nx)) {
						q.push(nx);
					}
				};

				if (prevTargetId) {
					if (cs.next === prevTargetId) cs.next = newStep.id;
					else enqueueIfNeeded(cs.next);

					if (cs.onTrue === prevTargetId) cs.onTrue = newStep.id;
					else enqueueIfNeeded(cs.onTrue);

					if (cs.onFalse === prevTargetId) cs.onFalse = newStep.id;
					else enqueueIfNeeded(cs.onFalse);

					if (cs.defaultCase === prevTargetId) cs.defaultCase = newStep.id;
					else enqueueIfNeeded(cs.defaultCase);

					if (cs.joinStepId === prevTargetId) cs.joinStepId = newStep.id;
					else enqueueIfNeeded(cs.joinStepId);

					for (const c of cs.cases ?? []) {
						if (c.next === prevTargetId) c.next = newStep.id;
						else enqueueIfNeeded(c.next);
					}
					for (const cp of cs.conditionalPaths ?? []) {
						if (cp.next === prevTargetId) cp.next = newStep.id;
						else enqueueIfNeeded(cp.next);
					}
					for (const b of cs.branches ?? []) {
						if (b.entryPoint === prevTargetId) b.entryPoint = newStep.id;
						else enqueueIfNeeded(b.entryPoint);
					}
				} else {
					if (cs.stepType === 'Finish' || cs.stepType === 'Error') continue;
					if (cs.stepType === 'Condition' || cs.stepType === 'Conditional') {
						if (!cs.onTrue) cs.onTrue = newStep.id;
						else enqueueIfNeeded(cs.onTrue);

						if (!cs.onFalse) cs.onFalse = newStep.id;
						else enqueueIfNeeded(cs.onFalse);
					} else if (cs.stepType === 'Switch') {
						const hasRoutes =
							Boolean(cs.defaultCase) || Boolean(cs.cases?.some((c) => Boolean(c.next)));
						if (hasRoutes) {
							for (const c of cs.cases ?? []) {
								if (!c.next) c.next = newStep.id;
								else enqueueIfNeeded(c.next);
							}
							if (!cs.defaultCase) cs.defaultCase = newStep.id;
							else enqueueIfNeeded(cs.defaultCase);
						} else {
							if (!cs.next) cs.next = newStep.id;
							else enqueueIfNeeded(cs.next);
						}
					} else if (cs.stepType === 'Parallel') {
						if (!cs.joinStepId) {
							cs.joinStepId = newStep.id;
							for (const b of cs.branches ?? []) {
								if (!b.entryPoint) b.entryPoint = newStep.id;
								else enqueueIfNeeded(b.entryPoint);
							}
						} else {
							enqueueIfNeeded(cs.joinStepId);
						}
					} else {
						if (!cs.next) cs.next = newStep.id;
						else enqueueIfNeeded(cs.next);
					}
					for (const cp of cs.conditionalPaths ?? []) {
						if (!cp.next) cp.next = newStep.id;
						else enqueueIfNeeded(cp.next);
					}
				}
			}
		}
	}
	nextPlan.steps[newStep.id] = newStep;
	return { plan: nextPlan, createdStepId: newStep.id };
}

export function addDoneAfter(
	plan: ExecutionPlan,
	target: EdgeInsertTarget,
	name = 'Done'
): MutationResult {
	const existingIds = new Set(Object.keys(plan.steps ?? {}));
	let idx = existingIds.size + 1;
	while (existingIds.has(`finish_${idx}`)) idx += 1;
	const id = `finish_${idx}`;
	return insertStepOnEdge(plan, target, {
		id,
		name,
		stepType: 'Finish'
	});
}

export function removeStep(
	plan: ExecutionPlan,
	stepId: Id,
	opts?: { copyTarget?: EdgeInsertTarget; confirmDeleteFinish?: boolean }
): MutationResult {
	const currentMeta = analyzePlan(plan);
	const targetStep = plan.steps?.[stepId];
	if (!targetStep) return { plan: clonePlan(plan), removedStepIds: [] };

	// Shared Finish single-copy vs last-copy semantics (Spec 15:117-118)
	if (targetStep.stepType === 'Finish') {
		const copyInfo = currentMeta.finishCopies.get(stepId);
		const totalCopies = copyInfo?.totalCopies ?? 1;
		if (totalCopies > 1 && opts?.copyTarget) {
			const nextPlan = clonePlan(plan);
			setSlotTarget(nextPlan.steps, opts.copyTarget, null, nextPlan);
			return { plan: nextPlan, removedStepIds: [] };
		}
		if (!opts?.confirmDeleteFinish) {
			return {
				plan: clonePlan(plan),
				removedStepIds: [],
				confirmRequired: { kind: 'last-finish-copy', stepId }
			};
		}
	}

	const nextPlan = clonePlan(plan);
	const st = nextPlan.steps[stepId];
	if (!st) return { plan: nextPlan, removedStepIds: [] };
	const continuationId = st.next ?? st.onTrue ?? st.joinStepId ?? null;

	if (nextPlan.entryPoint === stepId) {
		nextPlan.entryPoint = continuationId;
	}
	for (const s of Object.values(nextPlan.steps)) {
		if (s.id === stepId) continue;
		if (s.next === stepId) s.next = continuationId;
		if (s.onTrue === stepId) s.onTrue = continuationId;
		if (s.onFalse === stepId) s.onFalse = continuationId;
		if (s.defaultCase === stepId) s.defaultCase = continuationId;
		if (s.joinStepId === stepId) s.joinStepId = continuationId;
		if (s.loopBody === stepId) s.loopBody = continuationId;
		if (s.onError === stepId) s.onError = continuationId;
		if (s.onWait === stepId) s.onWait = continuationId;
		for (const c of s.cases ?? []) {
			if (c.next === stepId) c.next = continuationId;
		}
		for (const b of s.branches ?? []) {
			if (b.entryPoint === stepId) b.entryPoint = continuationId;
		}
		if (s.conditionalPaths) {
			s.conditionalPaths = s.conditionalPaths
				.map((p) => (p.next === stepId ? { ...p, next: continuationId ?? '' } : p))
				.filter((p) => Boolean(p.next))
				.map((p, idx) => ({ ...p, priority: idx + 1 }));
		}
		if (s.errorPaths) {
			s.errorPaths = s.errorPaths
				.map((p) => (p.next === stepId ? { ...p, next: continuationId ?? '' } : p))
				.filter((p) => Boolean(p.next))
				.map((p, idx) => ({ ...p, priority: idx + 1 }));
		}
	}
	delete nextPlan.steps[stepId];
	if (nextPlan.notes) {
		nextPlan.notes = nextPlan.notes.map((n) =>
			n.anchorStepId === stepId ? { ...n, anchorStepId: null } : n
		);
	}
	return { plan: nextPlan, removedStepIds: [stepId] };
}

export function moveStep(
	plan: ExecutionPlan,
	stepId: Id,
	target: EdgeInsertTarget
): MutationResult {
	const step = plan.steps?.[stepId];
	if (!step) return { plan: clonePlan(plan) };
	const detached = removeStep(plan, stepId, { confirmDeleteFinish: true });
	const cleanStep = structuredClone(step);
	delete cleanStep.next;
	return insertStepOnEdge(detached.plan, target, cleanStep);
}

export function addBranch(
	plan: ExecutionPlan,
	stepId: Id,
	branch?: { label?: string; value?: unknown; condition?: ConditionExpr }
): MutationResult {
	const nextPlan = clonePlan(plan);
	const st = nextPlan.steps[stepId];
	if (!st) return { plan: nextPlan };

	if (st.stepType === 'Switch') {
		st.cases ??= [];
		const n = st.cases.length + 1;
		st.cases.push({
			value: branch?.value ?? `case_${n}`,
			label: branch?.label ?? `Case ${n}`,
			next: null
		});
	} else if (st.stepType === 'Parallel') {
		st.branches ??= [];
		const n = st.branches.length + 1;
		st.branches.push({
			id: `branch_${n}_${Date.now().toString(36)}`,
			label: branch?.label ?? `Branch ${n}`,
			entryPoint: null
		});
	} else {
		st.conditionalPaths ??= [];
		const n = st.conditionalPaths.length + 1;
		st.conditionalPaths.push({
			priority: n,
			condition: branch?.condition ?? { logic: 'and', rules: [] },
			next: ''
		});
	}
	return { plan: nextPlan };
}

export function removeBranch(
	plan: ExecutionPlan,
	stepId: Id,
	ref: { kind: 'case' | 'parallel' | 'conditional' | 'error'; indexOrId: number | string }
): MutationResult {
	const nextPlan = clonePlan(plan);
	const st = nextPlan.steps[stepId];
	if (!st) return { plan: nextPlan };

	if (ref.kind === 'case' && Array.isArray(st.cases) && typeof ref.indexOrId === 'number') {
		st.cases.splice(ref.indexOrId, 1);
	} else if (ref.kind === 'parallel' && Array.isArray(st.branches)) {
		st.branches = st.branches.filter((b, i) =>
			typeof ref.indexOrId === 'number' ? i !== ref.indexOrId : b.id !== ref.indexOrId
		);
	} else if (
		ref.kind === 'conditional' &&
		Array.isArray(st.conditionalPaths) &&
		typeof ref.indexOrId === 'number'
	) {
		st.conditionalPaths.splice(ref.indexOrId, 1);
		st.conditionalPaths.forEach((p, idx) => {
			p.priority = idx + 1;
		});
	} else if (
		ref.kind === 'error' &&
		Array.isArray(st.errorPaths) &&
		typeof ref.indexOrId === 'number'
	) {
		st.errorPaths.splice(ref.indexOrId, 1);
		st.errorPaths.forEach((p, idx) => {
			p.priority = idx + 1;
		});
	}
	return { plan: nextPlan };
}

export function reorderConditionalPaths(
	plan: ExecutionPlan,
	stepId: Id,
	fromIndex: number,
	toIndex: number
): MutationResult {
	const nextPlan = clonePlan(plan);
	const st = nextPlan.steps[stepId];
	if (!st?.conditionalPaths) return { plan: nextPlan };
	if (
		fromIndex < 0 ||
		fromIndex >= st.conditionalPaths.length ||
		toIndex < 0 ||
		toIndex >= st.conditionalPaths.length ||
		fromIndex === toIndex
	) {
		return { plan: nextPlan };
	}
	const [moved] = st.conditionalPaths.splice(fromIndex, 1);
	st.conditionalPaths.splice(toIndex, 0, moved);
	st.conditionalPaths.forEach((p, idx) => {
		p.priority = idx + 1;
	});
	return { plan: nextPlan };
}

export function connectOrphanGroup(
	plan: ExecutionPlan,
	orphanRootId: Id,
	target: EdgeInsertTarget
): MutationResult {
	const nextPlan = clonePlan(plan);
	if (!nextPlan.steps[orphanRootId]) return { plan: nextPlan };
	const prev = setSlotTarget(nextPlan.steps, target, orphanRootId, nextPlan);
	if (prev) {
		// Find tail of orphan chain to reconnect prev if tail has no next
		let cur: ExecutionStep | undefined = nextPlan.steps[orphanRootId];
		const seen = new Set<Id>();
		while (cur && !seen.has(cur.id)) {
			seen.add(cur.id);
			if (!cur.next && cur.stepType !== 'Finish' && cur.stepType !== 'Error') {
				cur.next = prev;
				break;
			}
			cur = cur.next ? nextPlan.steps[cur.next] : undefined;
		}
	}
	return { plan: nextPlan };
}

export function removeOrphanGroup(plan: ExecutionPlan, stepIds: Id[]): MutationResult {
	const nextPlan = clonePlan(plan);
	for (const id of stepIds) {
		delete nextPlan.steps[id];
	}
	if (nextPlan.notes) {
		const removed = new Set(stepIds);
		nextPlan.notes = nextPlan.notes.map((n) =>
			n.anchorStepId && removed.has(n.anchorStepId) ? { ...n, anchorStepId: null } : n
		);
	}
	return { plan: nextPlan, removedStepIds: [...stepIds] };
}
