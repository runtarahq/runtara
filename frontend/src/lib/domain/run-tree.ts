// Multi-turn loop tree builder & tool-call ↔ child-run correlation (F3).
import type { RunStep, RunSummary } from '#lib/api/types.js';
import { stepInputs, stepOutputs } from '#lib/studio/run-words.js';
import { aiStepView, isAiStep, type AiToolCallSummary } from './ai-step';
import { stepKey } from './run';

export interface StepTreeIteration {
	scopeId: string;
	index: number;
	isAiTurn: boolean;
	label: string;
	subtitle: string | null;
	status: RunStep['status'];
	startedAt: string | null;
	durationMs: number | null;
	/** Primary AI step (`turn`) when this iteration is an AI agent turn. */
	primaryStep: RunStep | null;
	primaryKey: string | null;
	/** All steps directly inside this iteration (excluding promoted primaryStep). */
	nodes: StepTreeNode[];
	/** Tool-dispatch steps (`mcp-invoke`, `mcp-search`, `tool-start`, `compact`) inside this turn. */
	toolSteps: RunStep[];
}

export interface StepTreeNode {
	key: string;
	step: RunStep;
	isLoop: boolean;
	iterations: StepTreeIteration[];
	unloadedScopeIds: string[];
}

export interface StepTree {
	hasScopes: boolean;
	rootNodes: StepTreeNode[];
}

export interface ToolCallCorrelation {
	childRun: RunSummary | null;
	dispatchStep: RunStep | null;
}

/** Parse the innermost iteration index from a scopeId like `"turns~4"` or `"turns~4.dispatch~1"`. */
export function parseScopeIterationIndex(scopeId: string | null | undefined): number | null {
	if (!scopeId) return null;
	const lastSegment = scopeId.split('.').pop() ?? '';
	const tilde = lastSegment.lastIndexOf('~');
	if (tilde === -1) return null;
	const idx = Number.parseInt(lastSegment.slice(tilde + 1), 10);
	return Number.isFinite(idx) && idx >= 0 ? idx : null;
}

function parseScopeContainerId(scopeId: string): string | null {
	const lastSegment = scopeId.split('.').pop() ?? '';
	const tilde = lastSegment.lastIndexOf('~');
	if (tilde <= 0) return null;
	return lastSegment.slice(0, tilde);
}

function parseScopeParentId(scopeId: string): string | null {
	const dot = scopeId.lastIndexOf('.');
	return dot === -1 ? null : scopeId.slice(0, dot);
}

function asRecord(v: unknown): Record<string, unknown> | null {
	return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
}

function summarizeAiTurnSubtitle(turnStep: RunStep): string | null {
	const ai = aiStepView(turnStep);
	if (!ai) return null;
	if (ai.action === 'invalid' || ai.validationErrors.length > 0) {
		return 'validation retry';
	}
	if (ai.toolCalls.length > 0) {
		const parts: string[] = [];
		for (const tc of ai.toolCalls.slice(0, 2)) {
			const args = asRecord(tc.arguments);
			if (tc.name.endsWith('_invoke') && typeof args?.tool_name === 'string') {
				const subArgs = asRecord(args.args);
				const hint =
					typeof subArgs?.slug === 'string'
						? subArgs.slug
						: typeof subArgs?.name === 'string'
							? subArgs.name
							: typeof subArgs?.workflow_id === 'string'
								? subArgs.workflow_id
								: null;
				parts.push(hint ? `${args.tool_name} · ${hint}` : args.tool_name);
			} else if (tc.name.endsWith('_search') && typeof args?.query === 'string') {
				parts.push(`${tc.name} · ${args.query}`);
			} else {
				const hint =
					typeof args?.slug === 'string'
						? args.slug
						: typeof args?.name === 'string'
							? args.name
							: null;
				parts.push(hint ? `${tc.name} · ${hint}` : tc.name);
			}
		}
		if (ai.toolCalls.length > 2) {
			parts.push(`+${ai.toolCalls.length - 2}`);
		}
		return parts.join(', ');
	}
	if (ai.action === 'complete' || ai.stopReason === 'end') {
		return 'complete';
	}
	if (ai.stopReasonInfo) {
		return ai.stopReasonInfo.raw;
	}
	return null;
}

const TOOL_STEP_IDS = new Set(['mcp-invoke', 'mcp-search', 'tool-start', 'tool-cancel', 'compact']);

function isToolDispatchStep(s: RunStep): boolean {
	if (TOOL_STEP_IDS.has(s.stepId)) return true;
	if (s.effect && (/^mcp\//i.test(s.effect) || s.effect === 'control/start')) return true;
	return false;
}

function iterationStatus(steps: RunStep[], primary: RunStep | null): RunStep['status'] {
	if (primary) {
		const ai = aiStepView(primary);
		if (ai && (ai.action === 'invalid' || ai.validationErrors.length > 0)) {
			return primary.status === 'failed' ? 'failed' : 'suspended';
		}
		return primary.status;
	}
	if (steps.some((s) => s.status === 'failed')) return 'failed';
	if (steps.some((s) => s.status === 'running')) return 'running';
	if (steps.some((s) => s.status === 'suspended')) return 'suspended';
	if (steps.every((s) => s.status === 'completed')) return 'completed';
	return steps[0]?.status ?? 'not_run';
}

export function buildStepTree(steps: RunStep[]): StepTree {
	const hasScopes = steps.some((s) => Boolean(s.scopeId));
	if (!hasScopes) {
		return {
			hasScopes: false,
			rootNodes: steps.map((step) => ({
				key: stepKey(step),
				step,
				isLoop: false,
				iterations: [],
				unloadedScopeIds: []
			}))
		};
	}

	// Map each childScopeId to its owning container stepKey.
	const scopeToContainerKey = new Map<string, string>();
	const containerLookup = new Map<string, RunStep>();
	for (const s of steps) {
		const k = stepKey(s);
		if (s.childScopeIds?.length) {
			for (const cid of s.childScopeIds) {
				scopeToContainerKey.set(cid, k);
			}
		}
		containerLookup.set(`${s.scopeId ?? ''}::${s.stepId}`, s);
	}

	function ownerContainerKey(s: RunStep): string | null {
		if (!s.scopeId) return null;
		const explicit = scopeToContainerKey.get(s.scopeId);
		if (explicit) return explicit;
		const parentScope = s.parentScopeId ?? parseScopeParentId(s.scopeId) ?? '';
		const containerId = parseScopeContainerId(s.scopeId);
		if (!containerId) return null;
		const container = containerLookup.get(`${parentScope}::${containerId}`);
		return container ? stepKey(container) : null;
	}

	// Group steps by (containerKey -> scopeId -> RunStep[])
	const rootSteps: RunStep[] = [];
	const childrenByContainerAndScope = new Map<string, Map<string, RunStep[]>>();

	for (const s of steps) {
		if (!s.scopeId) {
			rootSteps.push(s);
			continue;
		}
		const ownerKey = ownerContainerKey(s);
		if (!ownerKey) {
			rootSteps.push(s);
			continue;
		}
		let byScope = childrenByContainerAndScope.get(ownerKey);
		if (!byScope) {
			byScope = new Map();
			childrenByContainerAndScope.set(ownerKey, byScope);
		}
		const list = byScope.get(s.scopeId) ?? [];
		list.push(s);
		byScope.set(s.scopeId, list);
	}

	function collectToolSteps(nodes: StepTreeNode[]): RunStep[] {
		const out: RunStep[] = [];
		for (const node of nodes) {
			if (isToolDispatchStep(node.step)) {
				out.push(node.step);
			}
			for (const iter of node.iterations) {
				if (iter.toolSteps.length > 0) {
					out.push(...iter.toolSteps);
				} else {
					for (const child of iter.nodes) {
						if (isToolDispatchStep(child.step)) {
							out.push(child.step);
						}
					}
				}
			}
		}
		return out;
	}

	function buildNode(step: RunStep): StepTreeNode {
		const k = stepKey(step);
		const byScope = childrenByContainerAndScope.get(k);
		const declaredScopes = step.childScopeIds ?? [];
		const isLoop =
			(byScope !== undefined && byScope.size > 0) ||
			declaredScopes.length > 0 ||
			step.stepType === 'While' ||
			step.stepType === 'Split';

		if (!isLoop) {
			return {
				key: k,
				step,
				isLoop: false,
				iterations: [],
				unloadedScopeIds: []
			};
		}

		// Preserve declared order first, then any extra observed scopes sorted by iterationIndex.
		const scopeIds: string[] = [];
		const seenScopes = new Set<string>();
		for (const cid of declaredScopes) {
			if (!seenScopes.has(cid)) {
				seenScopes.add(cid);
				scopeIds.push(cid);
			}
		}
		if (byScope) {
			const extra = [...byScope.keys()]
				.filter((cid) => !seenScopes.has(cid))
				.sort((a, b) => {
					const ia = parseScopeIterationIndex(a) ?? Number.MAX_SAFE_INTEGER;
					const ib = parseScopeIterationIndex(b) ?? Number.MAX_SAFE_INTEGER;
					return ia - ib || a.localeCompare(b);
				});
			scopeIds.push(...extra);
		}

		const iterations: StepTreeIteration[] = [];
		const unloadedScopeIds: string[] = [];

		for (const cid of scopeIds) {
			const iterSteps = byScope?.get(cid);
			if (!iterSteps || iterSteps.length === 0) {
				unloadedScopeIds.push(cid);
				continue;
			}
			const sorted = [...iterSteps].sort((a, b) => a.number - b.number);
			const aiTurnStep =
				sorted.find((s) => s.stepId === 'turn' && isAiStep(s)) ??
				sorted.find((s) => isAiStep(s)) ??
				null;
			const isAiTurn = aiTurnStep !== null;
			const index = sorted[0]?.iterationIndex ?? parseScopeIterationIndex(cid) ?? iterations.length;

			const innerSteps = aiTurnStep ? sorted.filter((s) => s !== aiTurnStep) : sorted;
			const nodes = innerSteps.map(buildNode);
			const toolSteps = collectToolSteps(nodes);

			iterations.push({
				scopeId: cid,
				index,
				isAiTurn,
				label: isAiTurn ? `Turn ${index + 1}` : `Iteration ${index + 1}`,
				subtitle: aiTurnStep ? summarizeAiTurnSubtitle(aiTurnStep) : null,
				status: iterationStatus(sorted, aiTurnStep),
				startedAt: aiTurnStep?.startedAt ?? sorted[0]?.startedAt ?? null,
				durationMs: aiTurnStep?.durationMs ?? null,
				primaryStep: aiTurnStep,
				primaryKey: aiTurnStep ? stepKey(aiTurnStep) : null,
				nodes,
				toolSteps
			});
		}

		return {
			key: k,
			step,
			isLoop: true,
			iterations,
			unloadedScopeIds
		};
	}

	return {
		hasScopes: true,
		rootNodes: rootSteps.map(buildNode)
	};
}

/** Label shown on a nested tool step inside a turn (e.g. `write_source · 42 ms`). */
export function toolDispatchLabel(step: RunStep): string | null {
	const ins = asRecord(stepInputs(step));
	const outs = asRecord(stepOutputs(step));
	const toolName =
		typeof ins?.tool_name === 'string'
			? ins.tool_name
			: typeof outs?.tool_name === 'string'
				? outs.tool_name
				: typeof ins?.query === 'string'
					? `"${ins.query}"`
					: typeof ins?.workflowId === 'string'
						? ins.workflowId
						: null;
	return toolName;
}

/** Correlate each tool call on an AI turn step with its child run and nested dispatch step. */
export function correlateToolCalls(
	step: RunStep,
	toolCalls: AiToolCallSummary[],
	allSteps: RunStep[],
	children: RunSummary[]
): ToolCallCorrelation[] {
	const turnIndex = step.iterationIndex ?? parseScopeIterationIndex(step.scopeId) ?? 0;

	const childByLabel = new Map<string, RunSummary>();
	for (const c of children) {
		if (c.runLabel) childByLabel.set(c.runLabel, c);
	}

	// Find dispatch steps belonging to this turn's scope.
	const scopePrefix = step.scopeId ? `${step.scopeId}.` : null;
	const turnDispatches = allSteps.filter((s) => {
		if (!isToolDispatchStep(s)) return false;
		if (scopePrefix) return s.scopeId?.startsWith(scopePrefix) ?? false;
		return !s.scopeId;
	});

	const usedDispatches = new Set<string>();

	return toolCalls.map((tc) => {
		let childRun: RunSummary | null = null;
		if (tc.toolCallId) {
			const exactKey = `turn-${turnIndex}-${tc.toolCallId}`;
			childRun = childByLabel.get(exactKey) ?? null;
			if (!childRun) {
				const suffix = `-${tc.toolCallId}`;
				childRun = children.find((c) => c.runLabel?.endsWith(suffix)) ?? null;
			}
		}

		const args = asRecord(tc.arguments);
		const invokedName = typeof args?.tool_name === 'string' ? args.tool_name : null;

		let dispatchStep: RunStep | null = null;
		for (const ds of turnDispatches) {
			const dk = stepKey(ds);
			if (usedDispatches.has(dk)) continue;
			const dsIns = asRecord(stepInputs(ds));
			if (invokedName && dsIns?.tool_name === invokedName) {
				dispatchStep = ds;
				usedDispatches.add(dk);
				break;
			}
			if (tc.name.endsWith('_search') && ds.stepId === 'mcp-search') {
				dispatchStep = ds;
				usedDispatches.add(dk);
				break;
			}
			if (
				childRun &&
				ds.stepId === 'tool-start' &&
				(asRecord(stepOutputs(ds))?.instanceId === childRun.id ||
					dsIns?.runLabel === childRun.runLabel)
			) {
				dispatchStep = ds;
				usedDispatches.add(dk);
				break;
			}
		}

		return { childRun, dispatchStep };
	});
}

/** Child runs currently waiting on a human decision. */
export function pendingChildDecisions(children: RunSummary[]): RunSummary[] {
	return children.filter((c) => c.status === 'suspended' && Boolean(c.decisionId));
}
