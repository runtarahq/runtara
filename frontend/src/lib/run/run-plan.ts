// What Run now needs to know before it starts a workflow: the inputs its live version takes,
// and whether a start must (or may) carry a label (16, "Where a label comes from").
import { core } from '#lib/api/client.js';
import type { SchemaField, WorkflowDetail } from '#lib/api/types.js';
import { testRunLabel, type TestRunLabel } from '#lib/studio/inspector/records-words.js';
import type { LabelConcurrency, WorkflowConfigSummary } from '#lib/studio/types.js';

export interface RunPlan {
	/** The version these inputs belong to, and the one Run now starts. */
	version: number | undefined;
	/** The live version's inputs, by name. */
	inputs: Record<string, SchemaField>;
	label: TestRunLabel;
	/**
	 * True when the live version's build failed: the server refuses to run it until it is fixed.
	 * A version not built yet is not refused: the server builds it when it starts.
	 */
	buildFailed?: boolean;
}

function asRecord(v: unknown): Record<string, unknown> {
	return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
}

/** The plan as one version of the workflow states it. */
export function runPlanOf(detail: WorkflowDetail): RunPlan {
	let graph: unknown = detail.executionGraph;
	if (typeof graph === 'string') {
		try {
			graph = JSON.parse(graph);
		} catch {
			graph = {};
		}
	}
	const g = asRecord(graph);
	const concurrency = typeof g.labelConcurrency === 'string' ? g.labelConcurrency : undefined;
	const config: WorkflowConfigSummary = {
		rateLimitBudgetMs: 0,
		labelConcurrency: concurrency as LabelConcurrency | undefined,
		labelRequired: g.labelRequired === true,
		carryStateForward: g.carryStateForward === true,
		keepLatestPerLabel: g.keepLatestPerLabel === true
	};
	return {
		version: detail.version ?? (detail.currentVersionNumber || undefined),
		inputs: asRecord(detail.inputSchema ?? g.inputSchema) as Record<string, SchemaField>,
		label: testRunLabel(config)
	};
}

/** Whether Run now has anything to ask before it starts. */
export function asksFirst(plan: RunPlan): boolean {
	return Object.keys(plan.inputs).length > 0 || plan.label.asks;
}

/** True when the server refused to run a version that has never been saved/compiled yet. */
export function isUnbuiltWorkflowError(message: string, code?: string | null): boolean {
	if (code === 'workflow_not_runnable' || code === 'not_compiled') return true;
	return /no compiled|not compiled|not built|has no (compiled|image|lisp source)|not been compiled|cannot run/i.test(
		message
	);
}

/** The plan of the version Run now starts: the live one, which may be older than the latest. */
export async function loadRunPlan(workflowId: string): Promise<RunPlan> {
	const [latest, versions] = await Promise.all([
		core.workflowDetail(workflowId),
		core.workflowVersions(workflowId).catch(() => null)
	]);
	const live = latest.currentVersionNumber;
	const detail =
		live && live !== latest.lastVersionNumber
			? await core.workflowDetail(workflowId, live)
			: latest;
	const plan = runPlanOf(detail);
	if (versions?.data?.length) {
		const target =
			versions.data.find((v) => v.versionNumber === plan.version) ??
			versions.data.find((v) => v.isActive);
		if (target && buildFailed(target)) {
			plan.buildFailed = true;
		}
	}
	return plan;
}

/** A version the server will refuse to start: its build failed (runtara refuses only then). */
function buildFailed(v: { compilationStatus?: string | null }): boolean {
	return v.compilationStatus === 'failed';
}

/**
 * Whether Run now can start the live version (SYN-978): `false` only when its build failed, the
 * one case the server refuses a launch. A version not built yet runs: the server builds it on
 * start. `null` when it cannot be told.
 */
export async function liveVersionRunnable(
	workflowId: string,
	liveVersion: number | null | undefined
): Promise<boolean | null> {
	const versions = await core.workflowVersions(workflowId).catch(() => null);
	const list = versions?.data ?? [];
	const target =
		(liveVersion != null ? list.find((v) => v.versionNumber === liveVersion) : undefined) ??
		list.find((v) => v.isActive);
	if (!target) return null;
	return !buildFailed(target);
}
