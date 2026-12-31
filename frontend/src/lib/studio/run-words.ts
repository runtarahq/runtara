// A run in the Studio's words (spec 15, "A run on the canvas"; 01, "Names, not ids"): a run is
// named by who started it and when, status is a dot and a word, and a step says what it
// returned in one line. Nothing here is invented: what a run did not record is "Nothing recorded".
import type { RunStatus, RunStep, RunSummary, StatusLabel, StepStatus } from '#lib/api/types.js';
import { clock, duration } from '#lib/domain/format.js';
import { envelopeWords, errorEnvelope } from '#lib/domain/run.js';
import { runStatusLabel } from '#lib/domain/status.js';
import type { FlowEdge, FlowGraphView, FlowNode } from './types';
import { branchWords } from './words';
import { personName } from '#lib/app/people.svelte.js';
import { effectiveTimeZone } from '#lib/app/app.svelte.js';

export const NOTHING_RECORDED = 'Nothing recorded';

const MANUAL = new Set(['', 'manual', 'by hand', 'started by hand', 'hand', 'test run', 'studio']);

/** "started by hand", "started by Lena", "started on schedule", "every hour". */
export function runWho(
	run: Pick<RunSummary, 'startedBy' | 'startedByUser'> & { runLabel?: string | null }
): string {
	const person = personName(run.startedByUser);
	if (person) return `started by ${person}`;
	const raw = (run.startedBy ?? '').trim();
	const lower = raw.toLowerCase();
	if (MANUAL.has(lower)) return 'started by hand';
	if (lower === 'schedule' || lower === 'scheduled') return 'started on schedule';
	if (/^(started|from|every|on|by|when|after)\b/i.test(raw)) {
		return raw.charAt(0).toLowerCase() + raw.slice(1);
	}
	return `started by ${raw}`;
}

/** The calendar day of an instant in a time zone, as YYYY-MM-DD. */
function dayIn(d: Date, timeZone?: string): string {
	return new Intl.DateTimeFormat('en-CA', {
		year: 'numeric',
		month: '2-digit',
		day: '2-digit',
		timeZone
	}).format(d);
}

/**
 * "today 11:21", "yesterday 09:00", "28 Nov 11:21", in the workspace's time zone (as every
 * other page shows times), unless one is given.
 */
export function runWhen(
	iso: string,
	now = Date.now(),
	timeZone: string | undefined = effectiveTimeZone()
): string {
	const at = new Date(iso);
	if (Number.isNaN(at.getTime())) return '';
	const today = new Date(now);
	const yesterday = new Date(now - 86_400_000);
	const time = clock(iso, timeZone);
	if (dayIn(at, timeZone) === dayIn(today, timeZone)) return `today ${time}`;
	if (dayIn(at, timeZone) === dayIn(yesterday, timeZone)) return `yesterday ${time}`;
	const day = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', timeZone }).format(
		at
	);
	return `${day} ${time}`;
}

function capitalise(s: string): string {
	return s.charAt(0).toUpperCase() + s.slice(1);
}

/** A run's name: "Today 11:21 · started by hand". Never its id. */
export function runName(
	run: Pick<RunSummary, 'startedBy' | 'startedAt'> & { runLabel?: string | null },
	now = Date.now()
): string {
	const when = runWhen(run.startedAt, now);
	const label = run.runLabel?.trim();
	const who = label || runWho(run);
	return when ? `${capitalise(when)} · ${who}` : capitalise(who);
}

/** A run's status as a dot and a word. Unknown statuses read as muted words, never raw codes. */
export function runStatusWords(status: string): StatusLabel {
	const known = runStatusLabel(status as RunStatus) as StatusLabel | undefined;
	if (known) return known;
	return { tone: 'muted', text: capitalise(String(status).replace(/_/g, ' ')) };
}

/** How long a run took, or nothing while it is still going. */
export function runTook(run: Pick<RunSummary, 'status' | 'durationMs'>): string {
	if (run.status === 'running' || run.status === 'suspended' || run.status === 'retrying')
		return '';
	return run.durationMs === null || run.durationMs === undefined ? '' : duration(run.durationMs);
}

const STEP_WORDS: Record<StepStatus, StatusLabel> = {
	completed: { tone: 'ok', text: 'Finished' },
	failed: { tone: 'failed', text: 'Failed' },
	running: { tone: 'running', text: 'Running' },
	suspended: { tone: 'waiting', text: 'Waiting' },
	not_run: { tone: 'muted', text: 'Not run' }
};

export function stepStatusWords(status: string): StatusLabel {
	return (
		STEP_WORDS[status as StepStatus] ?? {
			tone: 'muted',
			text: capitalise(String(status).replace(/_/g, ' '))
		}
	);
}

/** The time a card shows beside its dot: how long it took, else its status word. */
export function stepTime(step: Pick<RunStep, 'status' | 'durationMs'>): string {
	const d = step.durationMs;
	const took = d === null || d === undefined || !Number.isFinite(d) ? '' : duration(d);
	if (step.status === 'completed') return took || 'Finished';
	if (step.status === 'failed') return took ? `Failed · ${took}` : 'Failed';
	return stepStatusWords(step.status).text;
}

function isEmpty(v: unknown): boolean {
	if (v === null || v === undefined) return true;
	if (typeof v === 'string') return v.trim() === '';
	if (Array.isArray(v)) return v.length === 0;
	if (typeof v === 'object') return Object.keys(v).length === 0;
	return false;
}

/** One value, short: text as is, numbers and yes/no as written, lists counted, maps summarised. */
export function compactValue(v: unknown, max = 40): string {
	let out: string;
	if (v === null || v === undefined) out = 'empty';
	else if (typeof v === 'string') out = v;
	else if (typeof v === 'number' || typeof v === 'boolean') out = String(v);
	else if (Array.isArray(v)) out = v.length === 1 ? '1 item' : `${v.length} items`;
	else {
		const keys = Object.keys(v);
		out =
			keys.length === 0
				? 'empty'
				: `{${keys.slice(0, 3).join(', ')}${keys.length > 3 ? ', …' : ''}}`;
	}
	return out.length > max ? `${out.slice(0, max - 1)}…` : out;
}

/** "ok: true, count: 3" — the first fields of a recorded map, or the value itself. */
export function valueLine(v: unknown, max = 80): string {
	if (isEmpty(v)) return NOTHING_RECORDED;
	let out: string;
	if (v !== null && typeof v === 'object' && !Array.isArray(v)) {
		const entries = Object.entries(v as Record<string, unknown>);
		out = entries
			.slice(0, 3)
			.map(([k, val]) => `${k}: ${compactValue(val, 24)}`)
			.join(', ');
		if (entries.length > 3) out += `, +${entries.length - 3}`;
	} else {
		out = compactValue(v, max);
	}
	return out.length > max ? `${out.slice(0, max - 1)}…` : out;
}

/** A step's error in one line. Empty when there is none. */
export function errorLine(error: unknown, max = 120): string {
	if (error === null || error === undefined || error === '') return '';
	let out: string;
	if (typeof error === 'string') {
		const env = errorEnvelope(error);
		out = env ? envelopeWords(env) : error;
	} else if (typeof error === 'object' && 'message' in error) {
		const message = error.message;
		out = typeof message === 'string' ? message : safeJson(message, max);
	} else {
		out = safeJson(error, max);
	}
	out = out.replace(/\s+/g, ' ').trim();
	return out.length > max ? `${out.slice(0, max - 1)}…` : out;
}

/**
 * What a step returned. The server may keep a step's record around it
 * (`{ outputs, stepId, stepName, stepType }`): only the inner value is what it returned.
 */
/** The engine's own bookkeeping on a step's values: not what the step got or returned. */
const ENGINE_FIELDS = new Set([
	'stepId',
	'stepName',
	'stepType',
	'_error',
	'signal_id',
	'poll_interval_ms',
	'response_schema'
]);

function withoutEngineFields(v: unknown): unknown {
	if (!v || typeof v !== 'object' || Array.isArray(v)) return v;
	const rec = v as Record<string, unknown>;
	const kept = Object.entries(rec).filter(([k]) => !ENGINE_FIELDS.has(k));
	if (kept.length === Object.keys(rec).length) return v;
	return Object.fromEntries(kept);
}

export function stepOutputs(step: Pick<RunStep, 'outputs'>): unknown {
	const out = step.outputs;
	if (out && typeof out === 'object' && !Array.isArray(out)) {
		const rec = out as Record<string, unknown>;
		if ('outputs' in rec && ('stepId' in rec || 'stepType' in rec)) return rec.outputs;
	}
	return withoutEngineFields(out);
}

/** What a step got, without the engine's own fields; null when it recorded nothing real. */
export function stepInputs(step: Pick<RunStep, 'inputs'>): unknown {
	const ins = withoutEngineFields(step.inputs);
	// A condition records only that it was being evaluated.
	if (
		ins &&
		typeof ins === 'object' &&
		!Array.isArray(ins) &&
		Object.keys(ins).length === 1 &&
		(ins as Record<string, unknown>).condition === 'evaluating'
	)
		return null;
	return ins;
}

/** Extract structured log output (`{ level, message, context? }`) from a Log step. */
export function logStepView(
	step: Pick<RunStep, 'outputs'> & { stepType?: string }
): { level: string; message: string; context?: unknown } | null {
	if (step.stepType && step.stepType !== 'Log') return null;
	const out = stepOutputs(step);
	if (!out || typeof out !== 'object' || Array.isArray(out)) return null;
	const rec = out as Record<string, unknown>;
	if (typeof rec.message !== 'string' || typeof rec.level !== 'string') return null;
	return {
		level: rec.level,
		message: rec.message,
		context: rec.context !== undefined && rec.context !== null ? rec.context : undefined
	};
}

/** The line a card shows in a run: its error, or what it returned. */
export function returnedLine(
	step: Pick<RunStep, 'status' | 'outputs' | 'error'> & { stepType?: string }
): string {
	if (step.status === 'failed') return errorLine(step.error) || 'Failed';
	if (step.status === 'running') return 'Running…';
	if (step.status === 'suspended') return 'Waiting';
	if (step.status === 'not_run') return 'Not run';
	const log = logStepView(step);
	if (log) {
		const msg = log.message.length > 52 ? `${log.message.slice(0, 51)}…` : log.message;
		return `[${log.level}] ${msg}`;
	}
	const outputs = stepOutputs(step);
	if (isEmpty(outputs)) return NOTHING_RECORDED;
	return `Returned ${valueLine(outputs, 60)}`;
}

/** Rows for "What it got" / "What it returned": a map's fields, or one unnamed value. */
export function valueRows(v: unknown): { key: string; value: string }[] {
	if (isEmpty(v)) return [];
	if (v !== null && typeof v === 'object' && !Array.isArray(v)) {
		return Object.entries(v as Record<string, unknown>).map(([key, val]) => ({
			key,
			value:
				val === null || val === undefined
					? 'empty'
					: typeof val === 'object'
						? safeJson(val, 400)
						: String(val as string | number | boolean)
		}));
	}
	return [{ key: '', value: typeof v === 'string' ? v : safeJson(v, 400) }];
}

function safeJson(v: unknown, max: number): string {
	let s: string;
	try {
		s = JSON.stringify(v) ?? '';
	} catch {
		s = '';
	}
	return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

// ---------------------------------------------------------------------------
// The way the run took
// ---------------------------------------------------------------------------

/** Kinds that always record a step when they run: no record means the run did not reach them. */
const RECORDED_KINDS = new Set([
	'Agent',
	'EmbedWorkflow',
	'Delay',
	'WaitForSignal',
	'WaitForInstances',
	'SetState',
	'GetState',
	'Log',
	'Error'
]);

export type RunStepLookup = (node: FlowNode) => RunStep | undefined;

/** A boolean a branching step decided on, when its record says so plainly. */
function decided(step: RunStep | undefined): boolean | undefined {
	const out = step ? stepOutputs(step) : undefined;
	if (typeof out === 'boolean') return out;
	if (out && typeof out === 'object' && !Array.isArray(out)) {
		for (const k of ['result', 'value', 'condition', 'branch']) {
			const v = (out as Record<string, unknown>)[k];
			if (typeof v === 'boolean') return v;
		}
	}
	return undefined;
}

/**
 * Which nodes the run reached. A node with its own record is reached when that record ran;
 * a recorded kind without one was not reached; anything else (Start, values, branches, joins,
 * Done) is reached through a line the run took into it. Done needs a finished run.
 */
export interface RunReach {
	/** Node id → whether the run reached it. */
	nodes: Record<string, boolean>;
	/** Control edge id → whether the run went along it. */
	edges: Record<string, boolean>;
}

export function runReach(
	graph: FlowGraphView,
	lookup: RunStepLookup,
	runFinished: boolean
): RunReach {
	const byId = new Map(graph.nodes.map((n) => [n.id, n] as const));
	const own = new Map<string, boolean>();
	for (const n of graph.nodes) {
		const step = lookup(n);
		if (step) own.set(n.id, step.status !== 'not_run');
		else if (n.runtimeStepId && RECORDED_KINDS.has(n.kind)) own.set(n.id, false);
	}
	const incoming = new Map<string, FlowEdge[]>();
	for (const e of graph.edges) {
		const list = incoming.get(e.to) ?? [];
		list.push(e);
		incoming.set(e.to, list);
	}
	const reached: Record<string, boolean> = {};
	for (const n of graph.nodes) {
		reached[n.id] = own.get(n.id) ?? n.kind === 'Start';
	}

	const taken = (e: FlowEdge): boolean => {
		if (!reached[e.from]) return false;
		const source = byId.get(e.from);
		const sourceStep = source ? lookup(source) : undefined;
		if (e.kind === 'onError') return sourceStep?.status === 'failed';
		if (sourceStep?.status === 'failed') return false;
		if (e.kind !== 'branch') return true;
		const choice = decided(sourceStep);
		const way = branchWords(e.label);
		if (choice !== undefined && (way === 'Yes' || way === 'No')) {
			return (way === 'Yes') === choice;
		}
		// Another way out of the same branch has a record of running: this one was not taken.
		const siblings = graph.edges.filter((s) => s !== e && s.from === e.from && s.kind === 'branch');
		return !siblings.some((s) => own.get(s.to) === true);
	};

	for (let pass = 0; pass <= graph.nodes.length; pass++) {
		let changed = false;
		for (const n of graph.nodes) {
			if (reached[n.id] || own.has(n.id) || n.kind === 'Start') continue;
			if (n.kind === 'Finish' && !runFinished) continue;
			const ins = incoming.get(n.id) ?? [];
			const via =
				ins.length > 0
					? ins.some(taken)
					: Boolean(n.parentId && reached[n.parentId] && byId.has(n.parentId));
			if (via) {
				reached[n.id] = true;
				changed = true;
			}
		}
		if (!changed) break;
	}
	const edges: Record<string, boolean> = {};
	for (const e of graph.edges) {
		edges[e.id] = Boolean(reached[e.to]) && taken(e);
	}
	return { nodes: reached, edges };
}

/** The record a run kept for a node: its own step id first, then the ids it may run under. */
export function readRunStep(
	runSteps: Record<string, RunStep> | Map<string, RunStep> | null | undefined,
	node: Pick<FlowNode, 'runtimeStepId' | 'altRuntimeStepIds'>
): RunStep | undefined {
	if (!runSteps) return undefined;
	const read = (id: string): RunStep | undefined =>
		runSteps instanceof Map ? runSteps.get(id) : runSteps[id];
	if (node.runtimeStepId) {
		const primary = read(node.runtimeStepId);
		if (primary) return primary;
	}
	for (const alt of node.altRuntimeStepIds ?? []) {
		const step = read(alt);
		if (step) return step;
	}
	return undefined;
}
