import type {
	ConnectionSummary,
	ExecutionPlan,
	ExecutionStep,
	Id,
	RunStep,
	Start,
	ValidationProblem,
	WorkflowSummary
} from '#lib/api/types.js';
import { duration } from '#lib/domain/format.js';
import {
	formatConditionSummary,
	formatStepSummary,
	getStepKindMeta,
	type SummaryContext
} from './catalog.js';
import {
	analyzePlan,
	getOutgoingEdges,
	slotToInsertTarget,
	type BranchEdgeSlot,
	type EdgeInsertTarget,
	type PlanGraphMeta
} from './graph.js';
import type {
	BoxFlowNode,
	EndPillFlowNode,
	FlowEdge,
	FlowNode,
	FoldedHelperInfo,
	JoinBarFlowNode,
	NoteFlowNode,
	OrphanGroupFlowNode,
	PillFlowNode,
	SpacerFlowNode,
	StartFlowNode,
	StepFlowNode
} from './flow-types.js';

export const CARD_WIDTH = 264;
export const CARD_HEIGHT_BASE = 64;
export const HELPER_ROW_COLLAPSED = 28;
export const HELPER_ROW_EXPANDED = 48;
export const START_WIDTH = 224;
export const START_HEIGHT = 44;
export const PILL_WIDTH = 176;
export const PILL_HEIGHT = 30;
export const END_PILL_WIDTH = 280;
export const END_PILL_HEIGHT = 34;
export const COLUMN_WIDTH = 296;
export const COLUMN_GAP = 32;
export const SIDE_PATH_OFFSET = 328;
export const ROW_GAP = 48;
export const BOX_HEADER_HEIGHT = 46;
export const BOX_PAD_X = 32;
export const BOX_PAD_TOP = 24;
export const BOX_PAD_BOTTOM = 28;
export const JOIN_BAR_HEIGHT = 28;
export const NOTE_WIDTH = 232;
export const NOTE_HEIGHT = 76;

export interface LayoutOptions {
	start?: Start | null;
	startedFrom?: WorkflowSummary[];
	problems?: ValidationProblem[];
	expandedHelperHosts?: ReadonlySet<Id>;
	runSteps?: RunStep[];
	runMode?: boolean;
	connections?: ConnectionSummary[];
	workflows?: (WorkflowSummary & { version?: number })[];
	workflowVersions?: Record<Id, number>;
}

export interface LayoutResult {
	nodes: FlowNode[];
	edges: FlowEdge[];
	meta: PlanGraphMeta;
	bounds: { minX: number; maxX: number; minY: number; maxY: number };
}

interface TailHandle {
	nodeId: string;
	sourceHandle?: string;
	fromStepId?: Id;
	slot?: BranchEdgeSlot;
	targetStepId?: Id;
	faded?: boolean;
	emptyPrompt?: boolean;
}

interface ChainLayoutOut {
	nextY: number;
	minX: number;
	maxX: number;
	tailHandles: TailHandle[];
}

function summarizeRunStepOutput(rs?: RunStep): string | null {
	if (!rs) return null;
	if (rs.status === 'failed') {
		const err = rs.error as { message?: string; code?: string } | null;
		return err?.message ?? err?.code ?? 'Failed';
	}
	if (rs.status === 'suspended') return 'Waiting on a person';
	if (rs.status === 'running') return 'Running…';
	if (rs.status === 'not_run') return null;
	const out = rs.outputs;
	if (out === null || out === undefined) return 'Finished';
	if (typeof out === 'string' || typeof out === 'number' || typeof out === 'boolean') {
		return String(out);
	}
	if (typeof out === 'object' && !Array.isArray(out)) {
		const entries = Object.entries(out as Record<string, unknown>);
		if (entries.length === 0) return 'Finished';
		const [k, v] = entries[0];
		if (Array.isArray(v)) return `${v.length} ${k}`;
		if (typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean') {
			return `${k}: ${v}`;
		}
		return entries
			.map(([ek]) => ek)
			.slice(0, 3)
			.join(', ');
	}
	return 'Finished';
}

export function layoutExecutionPlan(
	plan: ExecutionPlan,
	options: LayoutOptions = {}
): LayoutResult {
	const steps = plan.steps ?? {};
	const meta = analyzePlan(plan);
	const nodes: FlowNode[] = [];
	const edges: FlowEdge[] = [];
	const expandedHosts = options.expandedHelperHosts ?? new Set<Id>();
	const runMode = Boolean(options.runMode);

	// Build step names map & problems map
	const stepNames: Record<string, string> = {};
	for (const st of Object.values(steps)) {
		stepNames[st.id] = st.name?.trim() || getStepKindMeta(st).label;
	}
	const summaryCtx: SummaryContext = {
		connections: options.connections,
		workflows: options.workflows,
		workflowVersions: options.workflowVersions,
		stepNames
	};

	const problemsByStep = new Map<Id, ValidationProblem[]>();
	for (const p of options.problems ?? []) {
		if (!p.stepId) continue;
		const list = problemsByStep.get(p.stepId) ?? [];
		list.push(p);
		problemsByStep.set(p.stepId, list);
	}

	// Build RunStep lookup map
	const runStepById = new Map<Id, RunStep>();
	if (options.runSteps) {
		for (const rs of options.runSteps) {
			runStepById.set(rs.stepId, rs);
		}
	}
	const lookupRunStep = (step: ExecutionStep): RunStep | undefined => {
		if (!options.runSteps) return undefined;
		return runStepById.get(step.id) ?? options.runSteps.find((rs) => rs.stepName === step.name);
	};

	// Determine taken steps in runMode
	const takenStepIds = new Set<Id>();
	if (runMode && options.runSteps) {
		for (const st of Object.values(steps)) {
			const rs = lookupRunStep(st);
			if (rs && rs.status !== 'not_run') {
				takenStepIds.add(st.id);
			}
		}
	}
	const isStepFaded = (stepId: Id) => runMode && !takenStepIds.has(stepId);
	const hasUnrecoveredFailure = Boolean(
		options.runSteps?.some((r) => {
			if (r.status !== 'failed') return false;
			const st = steps[r.stepId];
			if (!st) return true;
			const recovered = Boolean(
				(st.onError && takenStepIds.has(st.onError)) ||
				(st.errorPaths ?? []).some((ep) => ep.next && takenStepIds.has(ep.next))
			);
			return !recovered;
		})
	);

	const shiftNodes = (startIdx: number, endIdx: number, dx: number) => {
		if (dx === 0) return;
		for (let i = startIdx; i < endIdx; i++) {
			const n = nodes[i];
			n.position = { x: n.position.x + dx, y: n.position.y };
		}
	};

	const isBranchEdgeTaken = (
		fromStep: ExecutionStep,
		slot: BranchEdgeSlot,
		targetId: Id | null | undefined,
		mergeId?: Id | null,
		stopAtIds?: Set<Id>
	): boolean => {
		if (!runMode) return true;
		if (!takenStepIds.has(fromStep.id)) return false;
		const rs = lookupRunStep(fromStep);

		if (slot.kind === 'error-default' || slot.kind === 'error-path') {
			if (rs?.status !== 'failed') return false;
			if (targetId && steps[targetId]) {
				if (lookupRunStep(steps[targetId])) return takenStepIds.has(targetId);
				if (slot.kind === 'error-default') {
					return !(fromStep.errorPaths ?? []).some((ep) => ep.next && takenStepIds.has(ep.next));
				}
				return true;
			}
			return false;
		}

		if (slot.kind === 'on-wait') {
			if (rs?.status !== 'suspended' && rs?.status !== 'completed') return false;
			if (targetId && steps[targetId] && lookupRunStep(steps[targetId])) {
				return takenStepIds.has(targetId);
			}
			return true;
		}

		// Normal forward slots require the step to have finished (unless parallel-branch whose parent Parallel may still be running/waiting)
		if (slot.kind !== 'parallel-branch' && rs && rs.status !== 'completed') {
			return false;
		}
		if (
			slot.kind === 'parallel-branch' ||
			slot.kind === 'loop-body' ||
			slot.kind === 'parallel-join'
		) {
			if (!targetId) return false;
			const tStep = steps[targetId];
			if (tStep?.stepType === 'Finish') {
				if (lookupRunStep(tStep)) return takenStepIds.has(targetId);
				return rs?.status === 'completed';
			}
			if (tStep?.stepType === 'Error') {
				if (lookupRunStep(tStep)) return takenStepIds.has(targetId);
				return rs?.status === 'failed';
			}
			return takenStepIds.has(targetId);
		}

		const isCondition = fromStep.stepType === 'Condition' || fromStep.stepType === 'Conditional';
		const isRoutedSwitch =
			fromStep.stepType === 'Switch' &&
			((fromStep.cases?.some((c) => Boolean(c.next)) ?? false) || Boolean(fromStep.defaultCase));
		const hasConditionalPaths = (fromStep.conditionalPaths?.length ?? 0) > 0;

		if (isCondition || isRoutedSwitch || hasConditionalPaths) {
			const arms: { slot: BranchEdgeSlot; targetId: Id | null | undefined }[] = [];
			if (isCondition) {
				arms.push({ slot: { kind: 'onTrue' }, targetId: fromStep.onTrue });
				arms.push({ slot: { kind: 'onFalse' }, targetId: fromStep.onFalse });
			} else if (isRoutedSwitch) {
				(fromStep.cases ?? []).forEach((c, idx) => {
					arms.push({ slot: { kind: 'switch-case', caseIndex: idx }, targetId: c.next });
				});
				if (fromStep.defaultCase || (fromStep.cases ?? []).length > 0) {
					arms.push({ slot: { kind: 'defaultCase' }, targetId: fromStep.defaultCase });
				}
			} else {
				(fromStep.conditionalPaths ?? []).forEach((cp, idx) => {
					arms.push({ slot: { kind: 'conditional-path', pathIndex: idx }, targetId: cp.next });
				});
				arms.push({ slot: { kind: 'next' }, targetId: fromStep.next });
			}

			const isMergeOrStop = (tid: Id | null | undefined): tid is Id =>
				Boolean(tid && (tid === mergeId || stopAtIds?.has(tid)));

			const isTakenNonMergeArm = (tid: Id | null | undefined): boolean => {
				if (!tid || isMergeOrStop(tid)) return false;
				const ts = steps[tid];
				if (!ts || ts.stepType === 'Finish' || ts.stepType === 'Error') return false;
				return takenStepIds.has(tid);
			};

			const someNonMergeArmTaken = arms.some((a) => isTakenNonMergeArm(a.targetId));
			if (someNonMergeArmTaken) {
				return isTakenNonMergeArm(targetId);
			}

			const takenMergeTargets = arms
				.map((a) => a.targetId)
				.filter((tid): tid is Id => isMergeOrStop(tid) && takenStepIds.has(tid));
			if (takenMergeTargets.length > 0) {
				if (!targetId || !isMergeOrStop(targetId) || !takenStepIds.has(targetId)) {
					return false;
				}
				const defaultToMerge = arms.find(
					(a) =>
						a.targetId === targetId && (a.slot.kind === 'defaultCase' || a.slot.kind === 'next')
				);
				if (defaultToMerge) {
					return slot.kind === defaultToMerge.slot.kind;
				}
				const firstToMerge = arms.find((a) => a.targetId === targetId);
				return firstToMerge ? JSON.stringify(firstToMerge.slot) === JSON.stringify(slot) : false;
			}

			const anyEndArmRan = arms.some(
				(a) =>
					a.targetId &&
					steps[a.targetId] &&
					(steps[a.targetId].stepType === 'Finish' || steps[a.targetId].stepType === 'Error') &&
					lookupRunStep(steps[a.targetId]) &&
					takenStepIds.has(a.targetId)
			);
			if (anyEndArmRan) {
				return Boolean(
					targetId &&
					steps[targetId] &&
					lookupRunStep(steps[targetId]) &&
					takenStepIds.has(targetId)
				);
			}

			const tStep = targetId ? steps[targetId] : undefined;
			if (tStep && tStep.stepType !== 'Finish' && tStep.stepType !== 'Error') {
				return false;
			}

			if (isRoutedSwitch || hasConditionalPaths) {
				if (hasUnrecoveredFailure) {
					const errorArms = arms.filter(
						(a) => a.targetId && steps[a.targetId]?.stepType === 'Error'
					);
					if (errorArms.length > 0) {
						const fallbackErr = errorArms.find(
							(a) => a.slot.kind === 'defaultCase' || a.slot.kind === 'next'
						);
						const chosenErr = fallbackErr ?? errorArms[0];
						return JSON.stringify(chosenErr.slot) === JSON.stringify(slot);
					}
				}
				return slot.kind === 'defaultCase' || slot.kind === 'next';
			}

			// Condition with no taken non-merge step arm and no explicit Finish/Error RunStep
			const otherArm = arms.find((a) => a.slot.kind !== slot.kind);
			const otherStep = otherArm?.targetId ? steps[otherArm.targetId] : undefined;
			if (!targetId && !otherArm?.targetId) {
				return slot.kind === 'onFalse';
			}
			if (tStep?.stepType === 'Error' && otherStep?.stepType === 'Finish') {
				return hasUnrecoveredFailure;
			}
			if (tStep?.stepType === 'Finish' && otherStep?.stepType === 'Error') {
				return !hasUnrecoveredFailure;
			}
			if (tStep?.stepType === 'Finish' && otherStep?.stepType === 'Finish') {
				return slot.kind === 'onTrue';
			}
			if (!targetId && (otherStep?.stepType === 'Finish' || otherStep?.stepType === 'Error')) {
				return false;
			}
			return true;
		}

		// Linear next
		if (!targetId) return false;
		const tStep = steps[targetId];
		if (tStep?.stepType === 'Finish' || tStep?.stepType === 'Error') {
			if (lookupRunStep(tStep)) return takenStepIds.has(targetId);
			return rs?.status === 'completed';
		}
		return takenStepIds.has(targetId);
	};

	const collectPrimaryReachable = (step: ExecutionStep, stopAtIds: Set<Id>): Set<Id> => {
		const res = new Set<Id>();
		const q: Id[] = [];
		for (const e of getOutgoingEdges(step)) {
			if (
				e.slot.kind === 'error-default' ||
				e.slot.kind === 'error-path' ||
				e.slot.kind === 'on-wait' ||
				e.slot.kind === 'loop-body'
			) {
				continue;
			}
			q.push(e.targetId);
		}
		while (q.length > 0) {
			const cur = q.shift()!;
			if (res.has(cur) || stopAtIds.has(cur)) continue;
			const st = steps[cur];
			if (!st || st.stepType === 'Finish' || st.stepType === 'Error') continue;
			res.add(cur);
			for (const e of getOutgoingEdges(st)) {
				if (
					e.slot.kind === 'error-default' ||
					e.slot.kind === 'error-path' ||
					e.slot.kind === 'on-wait' ||
					e.slot.kind === 'loop-body'
				) {
					continue;
				}
				if (!res.has(e.targetId) && !stopAtIds.has(e.targetId)) q.push(e.targetId);
			}
		}
		return res;
	};

	// Track shared finish copy counter per finishStepId
	const finishCopyCounter = new Map<Id, number>();
	let spacerCounter = 0;
	let pillCounter = 0;
	let endCounter = 0;

	const emitSpacer = (x: number, y: number) => {
		spacerCounter += 1;
		const spacer: SpacerFlowNode = {
			id: `spacer:${spacerCounter}`,
			type: 'spacer',
			position: { x, y },
			width: CARD_WIDTH,
			height: 10,
			selectable: false,
			draggable: false,
			connectable: false,
			zIndex: 0,
			data: { width: CARD_WIDTH, height: 10 }
		};
		nodes.push(spacer);
		return { minX: x, maxX: x + CARD_WIDTH };
	};

	const cardHeightFor = (step: ExecutionStep): number => {
		const helpers = meta.foldedHelpersByHost.get(step.id) ?? [];
		if (helpers.length === 0) return CARD_HEIGHT_BASE;
		return expandedHosts.has(step.id)
			? CARD_HEIGHT_BASE + helpers.length * HELPER_ROW_EXPANDED + 16
			: CARD_HEIGHT_BASE + HELPER_ROW_COLLAPSED;
	};

	const makeStepNode = (step: ExecutionStep, centerX: number, y: number): StepFlowNode => {
		const kindMeta = getStepKindMeta(step);
		const stepProblems = problemsByStep.get(step.id) ?? [];
		const hasError = stepProblems.some((p) => p.severity === 'error');
		const hasWarn = stepProblems.some((p) => p.severity === 'warning');
		const folded = meta.foldedHelpersByHost.get(step.id) ?? [];
		const helpers: FoldedHelperInfo[] = folded.map((h) => {
			const hm = getStepKindMeta(h);
			return {
				id: h.id,
				name: h.name?.trim() || hm.label,
				label: hm.label,
				summary: formatStepSummary(h, summaryCtx),
				icon: hm.icon
			};
		});
		const rs = lookupRunStep(step);
		const height = cardHeightFor(step);
		return {
			id: step.id,
			type: 'step',
			position: { x: centerX - CARD_WIDTH / 2, y },
			width: CARD_WIDTH,
			height,
			zIndex: 2,
			data: {
				stepId: step.id,
				name: step.name?.trim() || kindMeta.label,
				kindLabel: kindMeta.label,
				summary: formatStepSummary(step, summaryCtx),
				icon: kindMeta.icon,
				breakpoint: Boolean(step.breakpoint),
				problemCount: stepProblems.length,
				problemSeverity: hasError ? 'error' : hasWarn ? 'warning' : undefined,
				helpers,
				helpersExpanded: expandedHosts.has(step.id),
				runStatus: runMode ? rs?.status : undefined,
				durationLabel: runMode && rs?.durationMs != null ? duration(rs.durationMs) : null,
				runSummary: runMode ? summarizeRunStepOutput(rs) : null,
				faded: isStepFaded(step.id)
			}
		};
	};

	const emitEndPillForStep = (
		endStep: ExecutionStep,
		centerX: number,
		y: number,
		callerFromStepId?: Id,
		callerSlot?: BranchEdgeSlot,
		inForEach = false,
		parentFaded = false
	): EndPillFlowNode => {
		const x = centerX - END_PILL_WIDTH / 2;
		const rs = lookupRunStep(endStep);
		const rawCallerTaken =
			callerFromStepId && callerSlot && steps[callerFromStepId]
				? isBranchEdgeTaken(steps[callerFromStepId], callerSlot, endStep.id)
				: callerFromStepId
					? takenStepIds.has(callerFromStepId) &&
						lookupRunStep(steps[callerFromStepId])?.status === 'completed'
					: takenStepIds.has(endStep.id);
		const callerTaken = !parentFaded && rawCallerTaken;

		if (endStep.stepType === 'Error') {
			endCounter += 1;
			const node: EndPillFlowNode = {
				id: `end:${endStep.id}#${endCounter}`,
				type: 'endPill',
				position: { x, y },
				width: END_PILL_WIDTH,
				height: END_PILL_HEIGHT,
				zIndex: 2,
				data: {
					stepId: endStep.id,
					variant: 'error',
					label: endStep.name?.trim() || 'Stops with an error',
					detail: endStep.errorCode?.trim() || null,
					runStatus: runMode && callerTaken ? (rs?.status ?? 'failed') : undefined,
					faded: runMode && !callerTaken
				}
			};
			nodes.push(node);
			return node;
		}

		// Finish pill
		const copyInfo = meta.finishCopies.get(endStep.id);
		const totalCopies = copyInfo?.totalCopies ?? 1;
		const nextIdx = (finishCopyCounter.get(endStep.id) ?? 0) + 1;
		finishCopyCounter.set(endStep.id, nextIdx);

		const outputs = Object.keys(endStep.outputs ?? {});
		const prefix = inForEach ? 'Each item returns' : 'returns';
		const detail = outputs.length > 0 ? `${prefix} ${outputs.join(', ')}` : null;
		const stepProblems = problemsByStep.get(endStep.id) ?? [];
		const reached = runMode && (callerFromStepId ? callerTaken : takenStepIds.has(endStep.id));

		const node: EndPillFlowNode = {
			id: `end:${endStep.id}#${nextIdx}`,
			type: 'endPill',
			position: { x, y },
			width: END_PILL_WIDTH,
			height: END_PILL_HEIGHT,
			zIndex: 2,
			data: {
				stepId: endStep.id,
				variant: 'finish',
				label: endStep.name?.trim() || 'Done',
				detail,
				copyIndex: nextIdx,
				totalCopies,
				callers: copyInfo?.callers,
				afterStepId: callerFromStepId,
				afterTarget:
					callerFromStepId && callerSlot
						? {
								kind: 'before-finish-copy',
								fromStepId: callerFromStepId,
								edgeSlot: callerSlot,
								finishStepId: endStep.id
							}
						: undefined,
				problemSeverity: stepProblems[0]?.severity,
				problemCode: stepProblems[0]?.code,
				runStatus: reached ? (rs?.status ?? 'completed') : undefined,
				faded: runMode && !reached
			}
		};
		nodes.push(node);
		return node;
	};

	const emitImplicitEnd = (
		centerX: number,
		y: number,
		afterStepId?: Id,
		afterTarget?: EdgeInsertTarget,
		forceFaded = false
	): EndPillFlowNode => {
		endCounter += 1;
		const x = centerX - END_PILL_WIDTH / 2;
		const afterRs =
			afterStepId && steps[afterStepId] ? lookupRunStep(steps[afterStepId]) : undefined;
		const faded =
			runMode &&
			(forceFaded ||
				!afterStepId ||
				!takenStepIds.has(afterStepId) ||
				(afterRs !== undefined && afterRs.status !== 'completed'));
		const node: EndPillFlowNode = {
			id: `end:implicit#${endCounter}`,
			type: 'endPill',
			position: { x, y },
			width: END_PILL_WIDTH,
			height: END_PILL_HEIGHT,
			zIndex: 2,
			data: {
				variant: 'implicit',
				label: 'Ends here · returns nothing',
				afterStepId,
				afterTarget,
				problemSeverity: 'warning',
				problemCode: 'W003',
				faded
			}
		};
		nodes.push(node);
		return node;
	};

	const edgeTone = (
		fromStepId?: Id,
		toStepId?: Id,
		defaultTone: FlowEdge['data'] = {}
	): NonNullable<FlowEdge['data']>['tone'] => {
		if (!runMode) return defaultTone?.tone ?? 'default';
		const fromOk = !fromStepId || takenStepIds.has(fromStepId);
		const toOk = !toStepId || takenStepIds.has(toStepId);
		return fromOk && toOk ? 'ink' : 'faded';
	};

	const pushEdge = (
		id: string,
		source: string,
		target: string,
		opts: {
			sourceHandle?: string;
			targetHandle?: string;
			insertTarget?: EdgeInsertTarget;
			tone?: NonNullable<FlowEdge['data']>['tone'];
			label?: string;
			emptyPrompt?: boolean;
		} = {}
	) => {
		edges.push({
			id,
			type: 'plus',
			source,
			target,
			sourceHandle: opts.sourceHandle,
			targetHandle: opts.targetHandle,
			data: {
				insertTarget: opts.insertTarget,
				tone: opts.tone ?? 'default',
				label: opts.label,
				emptyPrompt: opts.emptyPrompt
			}
		});
	};

	// Find common convergence step (non-Finish, non-Error) among branch starting IDs
	const findMergeStepId = (
		branchStarts: (Id | null | undefined)[],
		stopAtIds: Set<Id>
	): Id | null => {
		const valid = branchStarts.filter((id): id is Id => Boolean(id && steps[id]));
		if (valid.length < 2) return null;
		const reachableLists: Id[][] = valid.map((start) => {
			const order: Id[] = [];
			const seen = new Set<Id>();
			const q: Id[] = [start];
			while (q.length > 0) {
				const cur = q.shift()!;
				if (seen.has(cur) || stopAtIds.has(cur)) continue;
				seen.add(cur);
				const st = steps[cur];
				if (!st) continue;
				if (st.stepType !== 'Finish' && st.stepType !== 'Error') {
					order.push(cur);
				}
				for (const e of getOutgoingEdges(st)) {
					if (
						e.slot.kind === 'error-default' ||
						e.slot.kind === 'error-path' ||
						e.slot.kind === 'on-wait' ||
						e.slot.kind === 'loop-body'
					)
						continue;
					if (!seen.has(e.targetId)) q.push(e.targetId);
				}
			}
			return order;
		});
		const first = reachableLists[0];
		for (const candidate of first) {
			if (reachableLists.every((list) => list.includes(candidate))) {
				return candidate;
			}
		}
		return null;
	};

	const visitedInLayout = new Set<Id>();
	const pendingRejoins = new Map<
		Id,
		{
			nodeId: string;
			sourceHandle?: string;
			fromStepId?: Id;
			insertTarget?: EdgeInsertTarget;
			faded?: boolean;
			defaultTone?: NonNullable<FlowEdge['data']>['tone'];
		}[]
	>();

	const drainRejoins = (stepId: Id, targetNodeId: string) => {
		const idsToDrain = [stepId, ...(meta.foldedHelpersByHost.get(stepId) ?? []).map((h) => h.id)];
		for (const id of idsToDrain) {
			const list = pendingRejoins.get(id);
			if (!list || list.length === 0) continue;
			pendingRejoins.delete(id);
			for (const rejoin of list) {
				const rTone = rejoin.faded
					? 'faded'
					: runMode
						? edgeTone(rejoin.fromStepId, stepId)
						: (rejoin.defaultTone ?? 'default');
				pushEdge(`e:${rejoin.nodeId}-${targetNodeId}:rejoin`, rejoin.nodeId, targetNodeId, {
					sourceHandle: rejoin.sourceHandle,
					insertTarget: rejoin.insertTarget,
					tone: rTone
				});
			}
		}
	};

	const registerSideTails = (
		tails: TailHandle[],
		defaultTone: NonNullable<FlowEdge['data']>['tone']
	) => {
		for (const tail of tails) {
			if (!tail.targetStepId) continue;
			const resolvedHostId = meta.hostByHelperId.get(tail.targetStepId) ?? tail.targetStepId;
			if (visitedInLayout.has(resolvedHostId)) {
				const rTone = tail.faded
					? 'faded'
					: runMode
						? edgeTone(tail.fromStepId, resolvedHostId)
						: defaultTone;
				pushEdge(`e:${tail.nodeId}-${resolvedHostId}:rejoin`, tail.nodeId, resolvedHostId, {
					sourceHandle: tail.sourceHandle,
					insertTarget:
						tail.fromStepId && tail.slot
							? slotToInsertTarget(tail.fromStepId, tail.slot)
							: undefined,
					tone: rTone
				});
			} else {
				const list = pendingRejoins.get(tail.targetStepId) ?? [];
				list.push({
					nodeId: tail.nodeId,
					sourceHandle: tail.sourceHandle,
					fromStepId: tail.fromStepId,
					insertTarget:
						tail.fromStepId && tail.slot
							? slotToInsertTarget(tail.fromStepId, tail.slot)
							: undefined,
					faded: tail.faded,
					defaultTone
				});
				pendingRejoins.set(tail.targetStepId, list);
			}
		}
	};

	// Render right-hand side paths hanging from `step`
	const layoutSidePaths = (
		step: ExecutionStep,
		centerX: number,
		stepY: number,
		inForEach: boolean,
		selfLeft: number,
		selfRight: number,
		stopAtIds: Set<Id>,
		isBox = false
	): { minX: number; maxX: number; maxY: number } => {
		let minX = selfLeft;
		let maxX = selfRight;
		let sideY = stepY;
		let hasSide = false;
		const sideStartIdx = nodes.length;
		let sideLocalMinX = Infinity;
		let sideLocalMaxX = -Infinity;
		const recordSideX = (lo: number, hi: number) => {
			sideLocalMinX = Math.min(sideLocalMinX, lo);
			sideLocalMaxX = Math.max(sideLocalMaxX, hi);
		};
		const sideStopIds = new Set([...stopAtIds, ...collectPrimaryReachable(step, stopAtIds)]);

		// 1. Short Condition arm (No -> Done / Error)
		const sideArm = meta.sideArmByConditionId.get(step.id);
		if (sideArm) {
			hasSide = true;
			const armTargetId = sideArm === 'onFalse' ? step.onFalse : step.onTrue;
			const armLabel = sideArm === 'onFalse' ? 'No' : 'Yes';
			const insertTarget: EdgeInsertTarget = {
				kind: 'conditional',
				fromStepId: step.id,
				branch: sideArm
			};
			pillCounter += 1;
			const pillId = `pill:${step.id}:${sideArm}:${pillCounter}`;
			const pillX = -PILL_WIDTH / 2;
			const pillFaded = runMode && !isBranchEdgeTaken(step, { kind: sideArm }, armTargetId);
			const pillNode: PillFlowNode = {
				id: pillId,
				type: 'pill',
				position: { x: pillX, y: sideY },
				width: PILL_WIDTH,
				height: PILL_HEIGHT,
				zIndex: 2,
				data: { pillId, ownerStepId: step.id, label: armLabel, tone: 'default', faded: pillFaded }
			};
			nodes.push(pillNode);
			pushEdge(`e:${step.id}-${pillId}`, step.id, pillId, {
				sourceHandle: 'side-right',
				targetHandle: 'left',
				tone: pillFaded ? 'faded' : runMode ? 'ink' : 'default'
			});

			const endY = sideY + PILL_HEIGHT + ROW_GAP;
			if (armTargetId && steps[armTargetId]) {
				const endNode = emitEndPillForStep(
					steps[armTargetId],
					0,
					endY,
					step.id,
					{ kind: sideArm },
					inForEach
				);
				pushEdge(`e:${pillId}-${endNode.id}`, pillId, endNode.id, {
					insertTarget: {
						kind: 'before-finish-copy',
						fromStepId: step.id,
						edgeSlot: { kind: sideArm },
						finishStepId: armTargetId
					},
					tone: endNode.data.faded ? 'faded' : runMode ? 'ink' : 'default'
				});
			} else {
				const endNode = emitImplicitEnd(0, endY, step.id, insertTarget, pillFaded);
				pushEdge(`e:${pillId}-${endNode.id}`, pillId, endNode.id, {
					insertTarget,
					tone: pillFaded ? 'faded' : runMode ? 'ink' : 'default',
					emptyPrompt: true
				});
			}
			sideY = endY + END_PILL_HEIGHT + 16;
			recordSideX(-END_PILL_WIDTH / 2, END_PILL_WIDTH / 2);
		}

		// 2. Before waiting (onWait)
		if (step.onWait && steps[step.onWait]) {
			hasSide = true;
			pillCounter += 1;
			const pillId = `pill:${step.id}:onWait:${pillCounter}`;
			const waitTaken = isBranchEdgeTaken(step, { kind: 'on-wait' }, step.onWait);
			const pillFaded = runMode && !waitTaken;
			const pillNode: PillFlowNode = {
				id: pillId,
				type: 'pill',
				position: { x: -PILL_WIDTH / 2, y: sideY },
				width: PILL_WIDTH,
				height: PILL_HEIGHT,
				zIndex: 2,
				data: {
					pillId,
					ownerStepId: step.id,
					label: 'Before waiting',
					tone: 'default',
					faded: pillFaded
				}
			};
			nodes.push(pillNode);
			pushEdge(`e:${step.id}-${pillId}`, step.id, pillId, {
				sourceHandle: 'side-right',
				targetHandle: 'left',
				tone: pillFaded ? 'faded' : 'dashed'
			});
			recordSideX(-PILL_WIDTH / 2, PILL_WIDTH / 2);

			const waitBodyY = sideY + PILL_HEIGHT + 24;
			const waitOut = layoutChain(
				step.onWait,
				0,
				waitBodyY,
				sideStopIds,
				inForEach,
				{
					fromNodeId: pillId,
					fromStepId: step.id,
					insertTarget: { kind: 'on-wait', fromStepId: step.id },
					slot: { kind: 'on-wait' },
					faded: pillFaded
				},
				{ suppressImplicitEnd: true, defaultTone: 'dashed' }
			);
			registerSideTails(waitOut.tailHandles, 'dashed');
			if (waitOut.tailHandles.length > 0 && waitOut.nextY === waitBodyY) {
				sideY = sideY + PILL_HEIGHT + 16;
			} else {
				sideY = waitOut.nextY + 16;
				recordSideX(waitOut.minX, waitOut.maxX);
			}
		}

		// 3. Error paths & onError (amber side path)
		const errorTargets: {
			targetId: Id;
			label: string;
			insertTarget: EdgeInsertTarget;
			slot: BranchEdgeSlot;
		}[] = [];
		const indexedErrs = (step.errorPaths ?? []).map((ep, origIdx) => ({ ep, origIdx }));
		indexedErrs.sort((a, b) => (a.ep.priority ?? a.origIdx + 1) - (b.ep.priority ?? b.origIdx + 1));
		indexedErrs.forEach(({ ep, origIdx }, displayIdx) => {
			if (ep.next && steps[ep.next]) {
				errorTargets.push({
					targetId: ep.next,
					label: `${ep.priority || displayIdx + 1} · ${formatConditionSummary(ep.condition, stepNames)}`,
					insertTarget: { kind: 'error-path', fromStepId: step.id, pathIndex: origIdx },
					slot: { kind: 'error-path', pathIndex: origIdx }
				});
			}
		});
		if (step.onError && steps[step.onError]) {
			errorTargets.push({
				targetId: step.onError,
				label: 'If it fails',
				insertTarget: { kind: 'error-default', fromStepId: step.id },
				slot: { kind: 'error-default' }
			});
		}
		for (const errItem of errorTargets) {
			hasSide = true;
			pillCounter += 1;
			const pillId = `pill:${step.id}:err:${pillCounter}`;
			const errTaken = isBranchEdgeTaken(step, errItem.slot, errItem.targetId);
			const pillFaded = runMode && !errTaken;
			const pillNode: PillFlowNode = {
				id: pillId,
				type: 'pill',
				position: { x: -PILL_WIDTH / 2, y: sideY },
				width: PILL_WIDTH,
				height: PILL_HEIGHT,
				zIndex: 2,
				data: {
					pillId,
					ownerStepId: step.id,
					label: errItem.label,
					tone: 'warning',
					faded: pillFaded
				}
			};
			nodes.push(pillNode);
			pushEdge(`e:${step.id}-${pillId}`, step.id, pillId, {
				sourceHandle: 'side-right',
				targetHandle: 'left',
				tone: pillFaded ? 'faded' : 'error'
			});
			recordSideX(-PILL_WIDTH / 2, PILL_WIDTH / 2);

			const errTargetY = sideY + PILL_HEIGHT + 24;
			const errOut = layoutChain(
				errItem.targetId,
				0,
				errTargetY,
				sideStopIds,
				inForEach,
				{
					fromNodeId: pillId,
					fromStepId: step.id,
					insertTarget: errItem.insertTarget,
					slot: errItem.slot,
					faded: pillFaded
				},
				{ suppressImplicitEnd: true, defaultTone: 'error' }
			);
			registerSideTails(errOut.tailHandles, 'error');
			if (errOut.tailHandles.length > 0 && errOut.nextY === errTargetY) {
				sideY = sideY + PILL_HEIGHT + 16;
			} else {
				sideY = errOut.nextY + 16;
				recordSideX(errOut.minX, errOut.maxX);
			}
		}

		// 4. Pinned notes
		for (const note of meta.notesByStepId.get(step.id) ?? []) {
			hasSide = true;
			const noteNode: NoteFlowNode = {
				id: `note:${note.id}`,
				type: 'note',
				position: { x: -NOTE_WIDTH / 2, y: sideY },
				width: NOTE_WIDTH,
				height: NOTE_HEIGHT,
				zIndex: 2,
				data: { noteId: note.id, text: note.text, anchorStepId: note.anchorStepId }
			};
			nodes.push(noteNode);
			pushEdge(`e:${step.id}-${noteNode.id}`, step.id, noteNode.id, {
				sourceHandle: 'side-right',
				targetHandle: 'left',
				tone: 'dashed'
			});
			sideY += NOTE_HEIGHT + 14;
			recordSideX(-NOTE_WIDTH / 2, NOTE_WIDTH / 2);
		}

		if (hasSide) {
			if (!Number.isFinite(sideLocalMinX)) {
				sideLocalMinX = -CARD_WIDTH / 2;
				sideLocalMaxX = CARD_WIDTH / 2;
			}
			const gapFromSelf = isBox ? COLUMN_GAP : SIDE_PATH_OFFSET - CARD_WIDTH;
			const sideShiftX = Math.max(
				centerX + SIDE_PATH_OFFSET,
				selfRight + gapFromSelf - sideLocalMinX
			);
			shiftNodes(sideStartIdx, nodes.length, sideShiftX);
			const sideActualMaxX = sideShiftX + sideLocalMaxX;
			const spacerX = Math.min(2 * centerX - sideActualMaxX, selfLeft - COLUMN_GAP - CARD_WIDTH);
			const spBounds = emitSpacer(spacerX, stepY);
			minX = Math.min(minX, spBounds.minX);
			maxX = Math.max(maxX, sideActualMaxX);
		}
		return { minX, maxX, maxY: sideY };
	};

	const layoutChain = (
		firstStepId: Id | null | undefined,
		centerX: number,
		startY: number,
		stopAtIds: Set<Id>,
		inForEach: boolean,
		caller?: {
			fromNodeId: string;
			fromStepId?: Id;
			sourceHandle?: string;
			insertTarget?: EdgeInsertTarget;
			slot?: BranchEdgeSlot;
			faded?: boolean;
		},
		chainOpts?: {
			suppressImplicitEnd?: boolean;
			defaultTone?: NonNullable<FlowEdge['data']>['tone'];
		}
	): ChainLayoutOut => {
		let curId = firstStepId ?? null;
		let y = startY;
		let minX = centerX - CARD_WIDTH / 2;
		let maxX = centerX + CARD_WIDTH / 2;
		let prev = caller;
		let tailHandles: ChainLayoutOut['tailHandles'] = [];

		while (curId && steps[curId]) {
			if (stopAtIds.has(curId)) {
				tailHandles = prev
					? [
							{
								nodeId: prev.fromNodeId,
								sourceHandle: prev.sourceHandle,
								fromStepId: prev.fromStepId,
								slot: prev.slot,
								targetStepId: curId,
								faded: prev.faded
							}
						]
					: [];
				return { nextY: y, minX, maxX, tailHandles };
			}

			// Skip folded helper steps (rendered inside their host card)
			if (meta.hostByHelperId.has(curId)) {
				const hStep = steps[curId];
				curId = hStep.next ?? null;
				continue;
			}

			const step = steps[curId];

			// End steps (Finish / Error)
			if (step.stepType === 'Finish' || step.stepType === 'Error') {
				const endNode = emitEndPillForStep(
					step,
					centerX,
					y,
					prev?.fromStepId,
					prev?.slot,
					inForEach,
					Boolean(prev?.faded)
				);
				if (prev) {
					const insertTarget: EdgeInsertTarget =
						step.stepType === 'Finish' && prev.fromStepId && prev.slot
							? {
									kind: 'before-finish-copy',
									fromStepId: prev.fromStepId,
									edgeSlot: prev.slot,
									finishStepId: step.id
								}
							: (prev.insertTarget ?? { kind: 'step-next', fromStepId: prev.fromStepId ?? '' });
					pushEdge(`e:${prev.fromNodeId}-${endNode.id}`, prev.fromNodeId, endNode.id, {
						sourceHandle: prev.sourceHandle,
						insertTarget,
						tone: endNode.data.faded
							? 'faded'
							: runMode
								? 'ink'
								: (chainOpts?.defaultTone ?? 'default')
					});
				}
				return {
					nextY: y + END_PILL_HEIGHT,
					minX: Math.min(minX, centerX - END_PILL_WIDTH / 2),
					maxX: Math.max(maxX, centerX + END_PILL_WIDTH / 2),
					tailHandles: []
				};
			}

			// Guard cycles on non-end steps: connect incoming edge to already-placed node and stop
			if (visitedInLayout.has(step.id)) {
				if (prev) {
					pushEdge(`e:${prev.fromNodeId}-${step.id}`, prev.fromNodeId, step.id, {
						sourceHandle: prev.sourceHandle,
						insertTarget: prev.insertTarget,
						tone: prev.faded
							? 'faded'
							: runMode
								? edgeTone(prev.fromStepId, step.id)
								: (chainOpts?.defaultTone ?? 'default')
					});
				}
				return { nextY: y, minX, maxX, tailHandles: [] };
			}
			visitedInLayout.add(step.id);

			// Box shape: Split (For each) / While (Repeat while)
			if (step.stepType === 'Split' || step.stepType === 'While') {
				const boxStepProblems = problemsByStep.get(step.id) ?? [];
				const boxHasErr = boxStepProblems.some((p) => p.severity === 'error');
				const boxHasWarn = boxStepProblems.some((p) => p.severity === 'warning');
				const rs = lookupRunStep(step);
				const boxNodeId = step.id;

				// Emit placeholder box first so it sits behind children in nodes[] (zIndex: 0)
				const boxNode: BoxFlowNode = {
					id: boxNodeId,
					type: 'box',
					position: { x: centerX - CARD_WIDTH / 2, y },
					width: CARD_WIDTH + BOX_PAD_X * 2,
					height: 180,
					zIndex: 0,
					data: {
						stepId: step.id,
						boxKind: step.stepType,
						title: step.name?.trim() || getStepKindMeta(step).label,
						summary: formatStepSummary(step, summaryCtx),
						problemCount: boxStepProblems.length,
						problemSeverity: boxHasErr ? 'error' : boxHasWarn ? 'warning' : undefined,
						iterationStats: runMode ? rs?.iterationStats : undefined,
						runStatus: runMode ? rs?.status : undefined,
						faded: isStepFaded(step.id)
					}
				};
				nodes.push(boxNode);
				if (prev) {
					pushEdge(`e:${prev.fromNodeId}-${boxNodeId}`, prev.fromNodeId, boxNodeId, {
						sourceHandle: prev.sourceHandle,
						insertTarget: prev.insertTarget,
						tone: prev.faded
							? 'faded'
							: runMode
								? edgeTone(prev.fromStepId, step.id)
								: (chainOpts?.defaultTone ?? 'default')
					});
				}
				drainRejoins(step.id, boxNodeId);

				const innerStartY = y + BOX_HEADER_HEIGHT + BOX_PAD_TOP;
				let innerOut: ChainLayoutOut;
				if (step.loopBody && steps[step.loopBody]) {
					innerOut = layoutChain(
						step.loopBody,
						centerX,
						innerStartY,
						new Set([step.id]),
						inForEach || step.stepType === 'Split',
						{
							fromNodeId: boxNodeId,
							fromStepId: step.id,
							sourceHandle: 'body-in',
							insertTarget: { kind: 'loop-body', boxStepId: step.id },
							slot: { kind: 'loop-body' }
						}
					);
				} else {
					const emptyEnd = emitImplicitEnd(centerX, innerStartY + 40, step.id, {
						kind: 'loop-body',
						boxStepId: step.id
					});
					pushEdge(`e:${boxNodeId}-${emptyEnd.id}`, boxNodeId, emptyEnd.id, {
						sourceHandle: 'body-in',
						insertTarget: { kind: 'loop-body', boxStepId: step.id },
						emptyPrompt: true
					});
					innerOut = {
						nextY: innerStartY + 40 + END_PILL_HEIGHT,
						minX: centerX - Math.max(CARD_WIDTH, END_PILL_WIDTH) / 2,
						maxX: centerX + Math.max(CARD_WIDTH, END_PILL_WIDTH) / 2,
						tailHandles: []
					};
				}

				const boxLeft = Math.min(centerX - CARD_WIDTH / 2 - BOX_PAD_X, innerOut.minX - BOX_PAD_X);
				const boxRight = Math.max(centerX + CARD_WIDTH / 2 + BOX_PAD_X, innerOut.maxX + BOX_PAD_X);
				const boxWidth = boxRight - boxLeft;
				const boxHeight = Math.max(150, innerOut.nextY - y + BOX_PAD_BOTTOM);
				boxNode.position = { x: boxLeft, y };
				boxNode.width = boxWidth;
				boxNode.height = boxHeight;
				boxNode.style = `width:${boxWidth}px;height:${boxHeight}px;`;

				const sideOut = layoutSidePaths(
					step,
					centerX,
					y,
					inForEach,
					boxLeft,
					boxRight,
					stopAtIds,
					true
				);
				minX = Math.min(minX, boxLeft, sideOut.minX);
				maxX = Math.max(maxX, boxRight, sideOut.maxX);
				const boxBottom = Math.max(y + boxHeight, sideOut.maxY);
				y = boxBottom + ROW_GAP;

				if (!step.next) {
					if (chainOpts?.suppressImplicitEnd) {
						return { nextY: boxBottom, minX, maxX, tailHandles: [] };
					}
					const endNode = emitImplicitEnd(centerX, y, step.id, {
						kind: 'step-next',
						fromStepId: step.id
					});
					pushEdge(`e:${boxNodeId}-${endNode.id}`, boxNodeId, endNode.id, {
						sourceHandle: 'next',
						insertTarget: { kind: 'step-next', fromStepId: step.id },
						tone: isStepFaded(step.id) ? 'faded' : 'default'
					});
					return { nextY: y + END_PILL_HEIGHT, minX, maxX, tailHandles: [] };
				}

				prev = {
					fromNodeId: boxNodeId,
					fromStepId: step.id,
					sourceHandle: 'next',
					insertTarget: { kind: 'step-next', fromStepId: step.id },
					slot: { kind: 'next' },
					faded: prev?.faded
				};
				curId = step.next;
				continue;
			}

			// Regular step card
			const stepNode = makeStepNode(step, centerX, y);
			nodes.push(stepNode);
			if (prev) {
				pushEdge(`e:${prev.fromNodeId}-${stepNode.id}`, prev.fromNodeId, stepNode.id, {
					sourceHandle: prev.sourceHandle,
					insertTarget: prev.insertTarget,
					tone: prev.faded
						? 'faded'
						: runMode
							? edgeTone(prev.fromStepId, step.id)
							: (chainOpts?.defaultTone ?? 'default')
				});
			}
			drainRejoins(step.id, stepNode.id);

			const sideOut = layoutSidePaths(
				step,
				centerX,
				y,
				inForEach,
				centerX - CARD_WIDTH / 2,
				centerX + CARD_WIDTH / 2,
				stopAtIds,
				false
			);
			minX = Math.min(minX, sideOut.minX);
			maxX = Math.max(maxX, sideOut.maxX);
			const cardBottom = y + (stepNode.height ?? CARD_HEIGHT_BASE);
			const nextYBase = Math.max(cardBottom, sideOut.maxY - 12);
			const shape = meta.branchShapeByStep.get(step.id) ?? 'linear';

			// Shape 2 & 3: Columns under a bar (Condition columns, Switch routed, conditionalPaths, Parallel+JoinBar)
			if (shape === 'columns' || shape === 'parallel-join') {
				interface ColSpec {
					label: string;
					targetId: Id | null | undefined;
					insertTarget: EdgeInsertTarget;
					slot: BranchEdgeSlot;
					tone?: NonNullable<PillFlowNode['data']>['tone'];
				}
				const cols: ColSpec[] = [];

				if (step.stepType === 'Condition' || step.stepType === 'Conditional') {
					cols.push({
						label: 'Yes',
						targetId: step.onTrue,
						insertTarget: { kind: 'conditional', fromStepId: step.id, branch: 'onTrue' },
						slot: { kind: 'onTrue' }
					});
					cols.push({
						label: 'No',
						targetId: step.onFalse,
						insertTarget: { kind: 'conditional', fromStepId: step.id, branch: 'onFalse' },
						slot: { kind: 'onFalse' }
					});
				} else if (step.stepType === 'Switch') {
					(step.cases ?? []).forEach((c, idx) => {
						const hasWarning = problemsByStep
							.get(step.id)
							?.some((p) => p.code === 'W092' && !c.next);
						cols.push({
							label: c.label || String(c.value),
							targetId: c.next,
							insertTarget: { kind: 'switch-case', fromStepId: step.id, caseIndex: idx },
							slot: { kind: 'switch-case', caseIndex: idx },
							tone: hasWarning ? 'warning' : 'default'
						});
					});
					if (step.defaultCase || (step.cases ?? []).length > 0) {
						cols.push({
							label: 'Otherwise',
							targetId: step.defaultCase,
							insertTarget: { kind: 'switch-default', fromStepId: step.id },
							slot: { kind: 'defaultCase' },
							tone: 'otherwise'
						});
					}
				} else if (step.stepType === 'Parallel') {
					for (const b of step.branches ?? []) {
						cols.push({
							label: b.label || 'At the same time',
							targetId: b.entryPoint,
							insertTarget: { kind: 'parallel-branch', fromStepId: step.id, branchId: b.id },
							slot: { kind: 'parallel-branch', branchId: b.id },
							tone: 'parallel'
						});
					}
				} else if ((step.conditionalPaths ?? []).length > 0) {
					const indexed = (step.conditionalPaths ?? []).map((cp, origIdx) => ({ cp, origIdx }));
					indexed.sort(
						(a, b) => (a.cp.priority ?? a.origIdx + 1) - (b.cp.priority ?? b.origIdx + 1)
					);
					indexed.forEach(({ cp, origIdx }, displayIdx) => {
						cols.push({
							label: `${cp.priority || displayIdx + 1} · when ${formatConditionSummary(cp.condition, stepNames)}`,
							targetId: cp.next,
							insertTarget: { kind: 'conditional-path', fromStepId: step.id, pathIndex: origIdx },
							slot: { kind: 'conditional-path', pathIndex: origIdx }
						});
					});
					cols.push({
						label: 'Otherwise',
						targetId: step.next,
						insertTarget: { kind: 'step-next', fromStepId: step.id },
						slot: { kind: 'next' },
						tone: 'otherwise'
					});
				}

				const mergeId =
					step.stepType === 'Parallel'
						? (step.joinStepId ?? null)
						: findMergeStepId(
								cols.map((c) => c.targetId),
								stopAtIds
							);
				const colStopIds = new Set(stopAtIds);
				if (mergeId) colStopIds.add(mergeId);

				const pillY = nextYBase + ROW_GAP;
				const colBodyStartY = pillY + PILL_HEIGHT + ROW_GAP;

				let branchMaxY = colBodyStartY;
				const branchTails: ChainLayoutOut['tailHandles'] = [];
				const colMetas: {
					startIdx: number;
					endIdx: number;
					minX: number;
					maxX: number;
					width: number;
					colCenterX: number;
				}[] = [];

				cols.forEach((col, colIdx) => {
					const colStartIdx = nodes.length;
					pillCounter += 1;
					const pillId = `pill:${step.id}:col:${colIdx}:${pillCounter}`;
					const colTaken =
						!runMode || isBranchEdgeTaken(step, col.slot, col.targetId, mergeId, stopAtIds);
					const colFaded = runMode && !colTaken;
					const pillNode: PillFlowNode = {
						id: pillId,
						type: 'pill',
						position: { x: -PILL_WIDTH / 2, y: pillY },
						width: PILL_WIDTH,
						height: PILL_HEIGHT,
						zIndex: 2,
						data: {
							pillId,
							ownerStepId: step.id,
							label: col.label,
							tone: col.tone ?? 'default',
							faded: colFaded
						}
					};
					nodes.push(pillNode);
					pushEdge(`e:${step.id}-${pillId}`, step.id, pillId, {
						tone: runMode ? (colTaken ? 'ink' : 'faded') : (chainOpts?.defaultTone ?? 'default')
					});

					let colLocalMinX = -COLUMN_WIDTH / 2;
					let colLocalMaxX = COLUMN_WIDTH / 2;

					if (col.targetId && steps[col.targetId]) {
						const colOut = layoutChain(
							col.targetId,
							0,
							colBodyStartY,
							colStopIds,
							inForEach,
							{
								fromNodeId: pillId,
								fromStepId: step.id,
								insertTarget: col.insertTarget,
								slot: col.slot,
								faded: colFaded
							},
							chainOpts
						);
						branchMaxY = Math.max(branchMaxY, colOut.nextY);
						colLocalMinX = Math.min(colLocalMinX, colOut.minX);
						colLocalMaxX = Math.max(colLocalMaxX, colOut.maxX);
						branchTails.push(...colOut.tailHandles);
					} else if (mergeId) {
						branchTails.push({
							nodeId: pillId,
							fromStepId: step.id,
							slot: col.slot,
							targetStepId: mergeId,
							faded: colFaded,
							emptyPrompt: true
						});
					} else {
						const emptyEnd = emitImplicitEnd(0, colBodyStartY, step.id, col.insertTarget, colFaded);
						pushEdge(`e:${pillId}-${emptyEnd.id}`, pillId, emptyEnd.id, {
							insertTarget: col.insertTarget,
							tone: colFaded ? 'faded' : runMode ? 'ink' : 'default',
							emptyPrompt: true
						});
						branchMaxY = Math.max(branchMaxY, colBodyStartY + END_PILL_HEIGHT);
						colLocalMinX = Math.min(colLocalMinX, -END_PILL_WIDTH / 2);
						colLocalMaxX = Math.max(colLocalMaxX, END_PILL_WIDTH / 2);
					}

					colMetas.push({
						startIdx: colStartIdx,
						endIdx: nodes.length,
						minX: colLocalMinX,
						maxX: colLocalMaxX,
						width: colLocalMaxX - colLocalMinX,
						colCenterX: 0
					});
				});

				const totalColsSpan =
					colMetas.reduce((acc, cm) => acc + cm.width, 0) +
					Math.max(0, colMetas.length - 1) * COLUMN_GAP;
				let cursorX = centerX - totalColsSpan / 2;
				for (const cm of colMetas) {
					cm.colCenterX = cursorX - cm.minX;
					shiftNodes(cm.startIdx, cm.endIdx, cm.colCenterX);
					minX = Math.min(minX, cm.colCenterX + cm.minX);
					maxX = Math.max(maxX, cm.colCenterX + cm.maxX);
					cursorX += cm.width + COLUMN_GAP;
				}

				if (step.stepType === 'Parallel') {
					const joinY = branchMaxY + ROW_GAP;
					const firstColCenter = colMetas[0]?.colCenterX ?? centerX;
					const lastColCenter = colMetas[colMetas.length - 1]?.colCenterX ?? centerX;
					const joinLeft = Math.min(centerX - CARD_WIDTH / 2, firstColCenter - CARD_WIDTH / 2);
					const joinRight = Math.max(centerX + CARD_WIDTH / 2, lastColCenter + CARD_WIDTH / 2);
					const joinWidth = joinRight - joinLeft;
					minX = Math.min(minX, joinLeft);
					maxX = Math.max(maxX, joinRight);
					const joinId = `join:${step.id}`;
					const joinNode: JoinBarFlowNode = {
						id: joinId,
						type: 'joinBar',
						position: { x: joinLeft, y: joinY },
						width: joinWidth,
						height: JOIN_BAR_HEIGHT,
						zIndex: 2,
						data: {
							ownerStepId: step.id,
							label: cols.length === 2 ? 'Both finished' : 'All finished',
							width: joinWidth,
							faded: isStepFaded(step.id)
						}
					};
					nodes.push(joinNode);
					for (const tail of branchTails) {
						pushEdge(`e:${tail.nodeId}-${joinId}`, tail.nodeId, joinId, {
							sourceHandle: tail.sourceHandle,
							insertTarget:
								tail.fromStepId && tail.slot
									? slotToInsertTarget(tail.fromStepId, tail.slot)
									: tail.fromStepId
										? { kind: 'step-next', fromStepId: tail.fromStepId }
										: undefined,
							emptyPrompt: tail.emptyPrompt,
							tone: tail.faded
								? 'faded'
								: runMode
									? edgeTone(tail.fromStepId, mergeId ?? undefined)
									: (chainOpts?.defaultTone ?? 'default')
						});
					}
					if (mergeId && steps[mergeId]) {
						const contY = joinY + JOIN_BAR_HEIGHT + ROW_GAP;
						const contOut = layoutChain(
							mergeId,
							centerX,
							contY,
							stopAtIds,
							inForEach,
							{
								fromNodeId: joinId,
								fromStepId: step.id,
								insertTarget: { kind: 'parallel-join', fromStepId: step.id },
								slot: { kind: 'parallel-join' }
							},
							chainOpts
						);
						return {
							nextY: contOut.nextY,
							minX: Math.min(minX, contOut.minX),
							maxX: Math.max(maxX, contOut.maxX),
							tailHandles: contOut.tailHandles
						};
					}
					const endY = joinY + JOIN_BAR_HEIGHT + ROW_GAP;
					const endNode = emitImplicitEnd(centerX, endY, step.id, {
						kind: 'parallel-join',
						fromStepId: step.id
					});
					pushEdge(`e:${joinId}-${endNode.id}`, joinId, endNode.id, {
						insertTarget: { kind: 'parallel-join', fromStepId: step.id },
						tone: isStepFaded(step.id) ? 'faded' : 'default'
					});
					return {
						nextY: endY + END_PILL_HEIGHT,
						minX: Math.min(minX, centerX - END_PILL_WIDTH / 2),
						maxX: Math.max(maxX, centerX + END_PILL_WIDTH / 2),
						tailHandles: []
					};
				}

				if (mergeId && steps[mergeId]) {
					const mergeY = branchMaxY + ROW_GAP;
					const mergeOut = layoutChain(
						mergeId,
						centerX,
						mergeY,
						stopAtIds,
						inForEach,
						undefined,
						chainOpts
					);
					for (const tail of branchTails) {
						pushEdge(`e:${tail.nodeId}-${mergeId}`, tail.nodeId, mergeId, {
							sourceHandle: tail.sourceHandle,
							insertTarget:
								tail.fromStepId && tail.slot
									? slotToInsertTarget(tail.fromStepId, tail.slot)
									: tail.fromStepId
										? { kind: 'step-next', fromStepId: tail.fromStepId }
										: undefined,
							tone: tail.faded
								? 'faded'
								: runMode
									? edgeTone(tail.fromStepId, mergeId)
									: (chainOpts?.defaultTone ?? 'default')
						});
					}
					return {
						nextY: mergeOut.nextY,
						minX: Math.min(minX, mergeOut.minX),
						maxX: Math.max(maxX, mergeOut.maxX),
						tailHandles: mergeOut.tailHandles
					};
				}

				return { nextY: branchMaxY, minX, maxX, tailHandles: branchTails };
			}

			// Linear continuation (including Condition with side-path)
			let nextId: Id | null | undefined = step.next;
			let nextTarget: EdgeInsertTarget = { kind: 'step-next', fromStepId: step.id };
			let nextSlot: BranchEdgeSlot = { kind: 'next' };

			if (shape === 'side-path') {
				const sideArm = meta.sideArmByConditionId.get(step.id);
				const mainArm = sideArm === 'onFalse' ? 'onTrue' : 'onFalse';
				nextId = mainArm === 'onTrue' ? step.onTrue : step.onFalse;
				nextTarget = { kind: 'conditional', fromStepId: step.id, branch: mainArm };
				nextSlot = { kind: mainArm };
			}

			y = nextYBase + ROW_GAP;
			if (!nextId) {
				if (chainOpts?.suppressImplicitEnd) {
					return { nextY: nextYBase, minX, maxX, tailHandles: [] };
				}
				const endNode = emitImplicitEnd(centerX, y, step.id, nextTarget, Boolean(prev?.faded));
				pushEdge(`e:${stepNode.id}-${endNode.id}`, stepNode.id, endNode.id, {
					insertTarget: nextTarget,
					tone: endNode.data.faded ? 'faded' : 'default'
				});
				return {
					nextY: y + END_PILL_HEIGHT,
					minX: Math.min(minX, centerX - END_PILL_WIDTH / 2),
					maxX: Math.max(maxX, centerX + END_PILL_WIDTH / 2),
					tailHandles: []
				};
			}

			prev = {
				fromNodeId: stepNode.id,
				fromStepId: step.id,
				insertTarget: nextTarget,
				slot: nextSlot,
				faded: prev?.faded
			};
			curId = nextId;
		}

		return { nextY: y, minX, maxX, tailHandles };
	};

	// 1. Unpinned notes at top
	const unpinned = meta.unpinnedNotes;
	if (unpinned.length > 0) {
		const totalW = unpinned.length * NOTE_WIDTH + (unpinned.length - 1) * 16;
		let nx = -totalW / 2;
		for (const note of unpinned) {
			nodes.push({
				id: `note:${note.id}`,
				type: 'note',
				position: { x: nx, y: -NOTE_HEIGHT - 28 },
				width: NOTE_WIDTH,
				height: NOTE_HEIGHT,
				zIndex: 2,
				data: { noteId: note.id, text: note.text, anchorStepId: null }
			});
			nx += NOTE_WIDTH + 16;
		}
	}

	// 2. Start node at top center
	const callerNames = (options.startedFrom ?? []).map((w) => w.name);
	const startNode: StartFlowNode = {
		id: 'start',
		type: 'start',
		position: { x: -START_WIDTH / 2, y: 0 },
		width: START_WIDTH,
		height: START_HEIGHT,
		zIndex: 2,
		data: {
			label: options.start?.label || 'Starts by hand',
			sublabel: callerNames.length > 0 ? `Called by ${callerNames.join(', ')}` : null,
			sourceType: options.start?.type,
			runMode
		}
	};
	nodes.push(startNode);

	let mainOut: ChainLayoutOut;
	if (plan.entryPoint && steps[plan.entryPoint]) {
		mainOut = layoutChain(plan.entryPoint, 0, START_HEIGHT + ROW_GAP, new Set(), false, {
			fromNodeId: 'start',
			insertTarget: { kind: 'entry' }
		});
	} else {
		const emptyEnd = emitImplicitEnd(0, START_HEIGHT + ROW_GAP, undefined, { kind: 'entry' });
		pushEdge('e:start-empty', 'start', emptyEnd.id, {
			insertTarget: { kind: 'entry' },
			emptyPrompt: true
		});
		mainOut = {
			nextY: START_HEIGHT + ROW_GAP + END_PILL_HEIGHT,
			minX: -END_PILL_WIDTH / 2,
			maxX: END_PILL_WIDTH / 2,
			tailHandles: []
		};
	}

	// 3. Orphan groups ("Not connected") to the right of main graph
	let overallMinX = Math.min(-START_WIDTH / 2, mainOut.minX);
	let overallMaxX = Math.max(START_WIDTH / 2, mainOut.maxX);
	for (const n of nodes) {
		overallMinX = Math.min(overallMinX, n.position.x);
		overallMaxX = Math.max(overallMaxX, n.position.x + (n.width ?? CARD_WIDTH));
	}
	let overallMaxY = mainOut.nextY;

	let orphanY = 0;
	const orphanRegionLeft = overallMaxX + 120;
	for (const group of meta.orphanGroups) {
		const groupStartIdx = nodes.length;
		const groupBoxId = group.id;
		const groupNode: OrphanGroupFlowNode = {
			id: groupBoxId,
			type: 'orphanGroup',
			position: { x: -CARD_WIDTH / 2 - 24, y: orphanY },
			width: CARD_WIDTH + 48,
			height: 160,
			zIndex: 0,
			data: {
				groupId: group.id,
				rootStepId: group.rootStepId,
				stepIds: group.stepIds,
				label: group.label,
				width: CARD_WIDTH + 48,
				height: 160
			}
		};
		nodes.push(groupNode);

		const groupOut = layoutChain(group.rootStepId, 0, orphanY + 56, new Set(), false);
		const localLeft = Math.min(-CARD_WIDTH / 2 - 24, groupOut.minX - 24);
		const localRight = Math.max(CARD_WIDTH / 2 + 24, groupOut.maxX + 24);
		const gw = localRight - localLeft;
		const gh = Math.max(140, groupOut.nextY - orphanY + 24);
		groupNode.position = { x: localLeft, y: orphanY };
		groupNode.width = gw;
		groupNode.height = gh;
		groupNode.style = `width:${gw}px;height:${gh}px;`;
		groupNode.data.width = gw;
		groupNode.data.height = gh;

		shiftNodes(groupStartIdx, nodes.length, orphanRegionLeft - localLeft);
		overallMaxX = Math.max(overallMaxX, orphanRegionLeft + gw);
		overallMaxY = Math.max(overallMaxY, orphanY + gh);
		orphanY += gh + 32;
	}

	// Compute bounds across all nodes
	let minY = 0;
	for (const n of nodes) {
		overallMinX = Math.min(overallMinX, n.position.x);
		overallMaxX = Math.max(overallMaxX, n.position.x + (n.width ?? CARD_WIDTH));
		minY = Math.min(minY, n.position.y);
		overallMaxY = Math.max(overallMaxY, n.position.y + (n.height ?? CARD_HEIGHT_BASE));
	}

	return {
		nodes,
		edges,
		meta,
		bounds: {
			minX: overallMinX,
			maxX: overallMaxX,
			minY,
			maxY: overallMaxY
		}
	};
}
