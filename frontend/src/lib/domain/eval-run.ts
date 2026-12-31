import type { BlobRef, WorkflowSummary } from '#lib/api/types.js';
import { isBlobRef } from './blob-ref';
import type { SpaceTree } from './tree';

export interface EvalTokenUsage {
	promptTokens: number;
	completionTokens: number;
	cacheReadTokens: number;
	cacheWriteTokens: number;
	totalTokens: number;
}

export interface EvalFieldMismatch {
	field: string;
	expected: unknown;
	got: unknown;
}

export interface EvalCaseResult {
	index: number;
	key: string;
	document: BlobRef | null;
	documentLabel: string;
	fields: number;
	wrong: EvalFieldMismatch[];
	failure: string | null;
	usage: EvalTokenUsage | null;
	passed: boolean;
}

export interface EvalRunSummary {
	cases: number;
	fields: number;
	correct: number;
	accuracy: number;
	failed: number;
	results: EvalCaseResult[];
	totalUsage: EvalTokenUsage | null;
}

export interface EvalCaseDiff {
	key: string;
	documentLabel: string;
	status: 'improved' | 'regressed' | 'unchanged' | 'added' | 'removed';
	prevWrongCount: number | null;
	currWrongCount: number | null;
	prevFailed: boolean;
	currFailed: boolean;
	fixedFields: string[];
	regressedFields: string[];
}

export interface EvalRunDiff {
	accuracyDeltaPct: number;
	correctDelta: number;
	failedDelta: number;
	regressions: number;
	improvements: number;
	cases: EvalCaseDiff[];
	previousVersion?: number | null;
	currentVersion?: number | null;
	previousModel?: string | null;
	currentModel?: string | null;
}

function asRecord(v: unknown): Record<string, unknown> | null {
	return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
}

function asFiniteNumber(v: unknown): number | null {
	return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function parseUsage(raw: unknown): EvalTokenUsage | null {
	const rec = asRecord(raw);
	if (!rec) return null;
	const promptTokens =
		asFiniteNumber(rec.promptTokens ?? rec.prompt_tokens ?? rec.input_tokens) ?? 0;
	const completionTokens =
		asFiniteNumber(rec.completionTokens ?? rec.completion_tokens ?? rec.output_tokens) ?? 0;
	const cacheReadTokens =
		asFiniteNumber(rec.cacheReadTokens ?? rec.cache_read_tokens ?? rec.cache_read_input_tokens) ??
		0;
	const cacheWriteTokens =
		asFiniteNumber(
			rec.cacheWriteTokens ?? rec.cache_write_tokens ?? rec.cache_creation_input_tokens
		) ?? 0;
	const explicitTotal = asFiniteNumber(rec.totalTokens ?? rec.total_tokens);
	const totalTokens = explicitTotal ?? promptTokens + completionTokens;
	if (
		explicitTotal === null &&
		rec.promptTokens === undefined &&
		rec.prompt_tokens === undefined &&
		rec.input_tokens === undefined &&
		rec.completionTokens === undefined &&
		rec.completion_tokens === undefined &&
		rec.output_tokens === undefined
	) {
		return null;
	}
	return {
		promptTokens,
		completionTokens,
		cacheReadTokens,
		cacheWriteTokens,
		totalTokens
	};
}

function formatFailure(failure: unknown): string | null {
	if (failure === null || failure === undefined) return null;
	if (typeof failure === 'string') return failure.trim() || 'Case failed';
	const rec = asRecord(failure);
	if (rec) {
		const msg = rec.message ?? rec.error ?? rec.code;
		if (typeof msg === 'string' && msg.trim()) return msg.trim();
	}
	return JSON.stringify(failure);
}

function parseWrong(raw: unknown): EvalFieldMismatch[] {
	if (!Array.isArray(raw)) return [];
	const out: EvalFieldMismatch[] = [];
	for (const item of raw) {
		const rec = asRecord(item);
		if (!rec) continue;
		const field =
			typeof rec.field === 'string'
				? rec.field
				: typeof rec.field === 'number'
					? String(rec.field)
					: 'field';
		out.push({
			field,
			expected: rec.expected,
			got: rec.got
		});
	}
	return out;
}

/**
 * Parse outputs matching `document-extraction-eval.rt`:
 * `{ cases, fields, correct, accuracy, failed, results: [{ document, fields, wrong, failure, usage }] }`.
 */
export function parseEvalOutput(outputs: unknown): EvalRunSummary | null {
	const rec = asRecord(outputs);
	if (!rec) return null;
	if (!Array.isArray(rec.results)) return null;

	const casesNum = asFiniteNumber(rec.cases);
	const fieldsNum = asFiniteNumber(rec.fields);
	const correctNum = asFiniteNumber(rec.correct);
	if (casesNum === null || fieldsNum === null || correctNum === null) return null;
	if (casesNum < 0 || fieldsNum < 0 || correctNum < 0) return null;

	// Require results items to look like eval case rows (at least when non-empty).
	const parsedResults: EvalCaseResult[] = [];
	let promptSum = 0;
	let completionSum = 0;
	let cacheReadSum = 0;
	let cacheWriteSum = 0;
	let totalSum = 0;
	let anyUsage = false;

	for (let i = 0; i < rec.results.length; i++) {
		const item = asRecord(rec.results[i]);
		if (!item) return null;
		const itemFields = asFiniteNumber(item.fields);
		if (itemFields === null && !Array.isArray(item.wrong) && item.failure === undefined) {
			return null;
		}
		const doc = isBlobRef(item.document) ? item.document : null;
		const docLabel =
			doc?.filename?.trim() ||
			doc?.$runtaraBlob ||
			(typeof item.document === 'string' && item.document.trim()
				? item.document.trim()
				: `Case ${i + 1}`);
		const wrong = parseWrong(item.wrong);
		const failure = formatFailure(item.failure);
		const usage = parseUsage(item.usage);
		if (usage) {
			anyUsage = true;
			promptSum += usage.promptTokens;
			completionSum += usage.completionTokens;
			cacheReadSum += usage.cacheReadTokens;
			cacheWriteSum += usage.cacheWriteTokens;
			totalSum += usage.totalTokens;
		}
		const key = doc?.$runtaraBlob || `${docLabel}#${i}`;
		parsedResults.push({
			index: i,
			key,
			document: doc,
			documentLabel: docLabel,
			fields: itemFields ?? wrong.length,
			wrong,
			failure,
			usage,
			passed: failure === null && wrong.length === 0
		});
	}

	const rawAccuracy = asFiniteNumber(rec.accuracy);
	const accuracy = rawAccuracy !== null ? rawAccuracy : fieldsNum > 0 ? correctNum / fieldsNum : 0;
	const rawFailed = asFiniteNumber(rec.failed);
	const failed =
		rawFailed !== null ? rawFailed : parsedResults.filter((r) => r.failure !== null).length;

	return {
		cases: casesNum,
		fields: fieldsNum,
		correct: correctNum,
		accuracy,
		failed,
		results: parsedResults,
		totalUsage: anyUsage
			? {
					promptTokens: promptSum,
					completionTokens: completionSum,
					cacheReadTokens: cacheReadSum,
					cacheWriteTokens: cacheWriteSum,
					totalTokens: totalSum
				}
			: null
	};
}

export function isEvalOutput(outputs: unknown): boolean {
	return parseEvalOutput(outputs) !== null;
}

export function formatAccuracy(accuracy: number): string {
	const pct = Math.max(0, Math.min(100, accuracy * 100));
	return `${pct.toFixed(1)}%`;
}

export function extractEvalModel(inputs: unknown): string | null {
	const rec = asRecord(inputs);
	const data = asRecord(rec?.data) ?? rec;
	const model = data?.model;
	return typeof model === 'string' && model.trim() ? model.trim() : null;
}

export function compareEvalRuns(
	current: EvalRunSummary,
	previous: EvalRunSummary,
	meta?: {
		currentVersion?: number | null;
		previousVersion?: number | null;
		currentModel?: string | null;
		previousModel?: string | null;
	}
): EvalRunDiff {
	const prevByKey = new Map<string, EvalCaseResult>();
	const prevByLabel = new Map<string, EvalCaseResult>();
	for (const r of previous.results) {
		prevByKey.set(r.key, r);
		if (!prevByLabel.has(r.documentLabel)) prevByLabel.set(r.documentLabel, r);
	}

	const matchedPrevKeys = new Set<string>();
	const cases: EvalCaseDiff[] = [];
	let regressions = 0;
	let improvements = 0;

	for (const curr of current.results) {
		const prev =
			prevByKey.get(curr.key) ??
			prevByLabel.get(curr.documentLabel) ??
			previous.results[curr.index] ??
			null;
		if (prev) matchedPrevKeys.add(prev.key);

		if (!prev) {
			cases.push({
				key: curr.key,
				documentLabel: curr.documentLabel,
				status: 'added',
				prevWrongCount: null,
				currWrongCount: curr.wrong.length,
				prevFailed: false,
				currFailed: curr.failure !== null,
				fixedFields: [],
				regressedFields: curr.wrong.map((w) => w.field)
			});
			continue;
		}

		const prevWrongFields = new Set(prev.wrong.map((w) => w.field));
		const currWrongFields = new Set(curr.wrong.map((w) => w.field));
		const fixedFields = [...prevWrongFields].filter((f) => !currWrongFields.has(f));
		const regressedFields = [...currWrongFields].filter((f) => !prevWrongFields.has(f));

		const prevErrScore = (prev.failure ? 1000 : 0) + prev.wrong.length;
		const currErrScore = (curr.failure ? 1000 : 0) + curr.wrong.length;

		let status: EvalCaseDiff['status'] = 'unchanged';
		if (currErrScore < prevErrScore) {
			status = 'improved';
			improvements++;
		} else if (currErrScore > prevErrScore) {
			status = 'regressed';
			regressions++;
		}

		cases.push({
			key: curr.key,
			documentLabel: curr.documentLabel,
			status,
			prevWrongCount: prev.wrong.length,
			currWrongCount: curr.wrong.length,
			prevFailed: prev.failure !== null,
			currFailed: curr.failure !== null,
			fixedFields,
			regressedFields
		});
	}

	for (const prev of previous.results) {
		if (matchedPrevKeys.has(prev.key)) continue;
		cases.push({
			key: prev.key,
			documentLabel: prev.documentLabel,
			status: 'removed',
			prevWrongCount: prev.wrong.length,
			currWrongCount: null,
			prevFailed: prev.failure !== null,
			currFailed: false,
			fixedFields: [],
			regressedFields: []
		});
	}

	return {
		accuracyDeltaPct: (current.accuracy - previous.accuracy) * 100,
		correctDelta: current.correct - previous.correct,
		failedDelta: current.failed - previous.failed,
		regressions,
		improvements,
		cases,
		previousVersion: meta?.previousVersion ?? null,
		currentVersion: meta?.currentVersion ?? null,
		previousModel: meta?.previousModel ?? null,
		currentModel: meta?.currentModel ?? null
	};
}

const EVAL_TAG_RE = /^eval(-?suite)?$/i;
const EVAL_NAME_RE = /\beval(s|uation)?\b/i;

/**
 * Identify eval workflows in scope: tagged `eval` / `eval-suite` (by space/tag name in `SpaceTree`),
 * slugged `document-extraction-eval`, or named/slugged as an evaluation suite.
 */
export function isEvalWorkflow(
	w: Pick<WorkflowSummary, 'id' | 'name' | 'slug' | 'tags'>,
	tree?: SpaceTree | null
): boolean {
	if (w.slug === 'document-extraction-eval') return true;
	if (EVAL_NAME_RE.test(w.name) || (w.slug && EVAL_NAME_RE.test(w.slug))) return true;
	for (const tagId of w.tags ?? []) {
		if (EVAL_TAG_RE.test(tagId)) return true;
		const space = tree?.get(tagId);
		if (space && (EVAL_TAG_RE.test(space.name) || EVAL_TAG_RE.test(space.slug))) {
			return true;
		}
	}
	return false;
}
