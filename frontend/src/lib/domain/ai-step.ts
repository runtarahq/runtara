// Structured view of an AI step (#577): model, token & cache usage, stop reason,
// rich prompt/message parts, tool calls & results, validation errors, and run-level rollup.
import type { BlobRef, RunDetail, RunStep, Tone } from '#lib/api/types.js';
import { stepInputs, stepOutputs } from '#lib/studio/run-words.js';
import { collectBlobRefs, isBlobRef } from './blob-ref';
import { humanise } from './decisions';

export interface AiTokenUsage {
	promptTokens: number | null;
	completionTokens: number | null;
	totalTokens: number | null;
	cacheReadTokens: number | null;
	cacheWriteTokens: number | null;
}

export type AiMessagePart =
	| { kind: 'text'; text: string }
	| { kind: 'thinking'; text: string }
	| { kind: 'blob'; blob: BlobRef }
	| { kind: 'tool_use'; id: string | null; name: string; input: unknown }
	| { kind: 'tool_result'; toolCallId: string | null; content: unknown; isError: boolean };

export interface AiPromptMessage {
	role: string;
	content: string;
	parts?: AiMessagePart[];
}

export interface AiToolCallSummary {
	toolCallId: string | null;
	name: string;
	arguments: unknown;
}

export interface AiToolResultSummary {
	toolCallId: string | null;
	content: unknown;
	isError: boolean;
}

export interface AiStopReasonInfo {
	raw: string;
	label: string;
	tone: Tone;
}

export interface AiStepSummary {
	capabilityLabel: string | null;
	model: string | null;
	usage: AiTokenUsage | null;
	stopReason: string | null;
	stopReasonInfo: AiStopReasonInfo | null;
	action: string | null;
	validationErrors: string[];
	reasoning: string | null;
	cacheEnabled: boolean | null;
	streamed: boolean;
	followUp: string | null;
	thinking: string | null;
	documents: BlobRef[];
	systemPrompt: string | null;
	prompt: string | null;
	messages: AiPromptMessage[];
	outputText: string | null;
	structuredOutput: unknown;
	hasStructuredOutput: boolean;
	toolCalls: AiToolCallSummary[];
	pendingToolResults: AiToolResultSummary[];
}

export interface AiRunSummary {
	turns: number;
	toolCallCount: number;
	retriedCount: number;
	usage: AiTokenUsage | null;
	cacheHitPct: number | null;
	tokenBudget: number | null;
	stopReason: string | null;
	stopReasonInfo: AiStopReasonInfo | null;
	validationErrors: string[];
	memorySaved: boolean | null;
	hasAgentOutput: boolean;
	response: unknown;
}

const nf = new Intl.NumberFormat('en-US');

function asRecord(v: unknown): Record<string, unknown> | null {
	return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
}

function asNonEmptyString(v: unknown): string | null {
	return typeof v === 'string' && v.trim().length > 0 ? v : null;
}

function asFiniteNumber(v: unknown): number | null {
	return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function asStringArray(v: unknown): string[] {
	if (!Array.isArray(v)) return [];
	return v.filter((item): item is string => typeof item === 'string' && item.trim().length > 0);
}

export function extractAiUsage(raw: unknown): AiTokenUsage | null {
	const rec = asRecord(raw);
	if (!rec) return null;
	const promptTokens = asFiniteNumber(rec.promptTokens ?? rec.prompt_tokens ?? rec.input_tokens);
	const completionTokens = asFiniteNumber(
		rec.completionTokens ?? rec.completion_tokens ?? rec.output_tokens
	);
	const cacheReadTokens = asFiniteNumber(
		rec.cacheReadTokens ?? rec.cache_read_tokens ?? rec.cache_read_input_tokens
	);
	const cacheWriteTokens = asFiniteNumber(
		rec.cacheWriteTokens ?? rec.cache_write_tokens ?? rec.cache_creation_input_tokens
	);
	const totalTokens =
		asFiniteNumber(rec.totalTokens ?? rec.total_tokens) ??
		(promptTokens !== null && completionTokens !== null ? promptTokens + completionTokens : null);
	if (
		promptTokens === null &&
		completionTokens === null &&
		totalTokens === null &&
		cacheReadTokens === null &&
		cacheWriteTokens === null
	) {
		return null;
	}
	return { promptTokens, completionTokens, totalTokens, cacheReadTokens, cacheWriteTokens };
}

export function mergeAiUsage(list: Array<AiTokenUsage | null | undefined>): AiTokenUsage | null {
	let any = false;
	let prompt = 0;
	let hasPrompt = false;
	let completion = 0;
	let hasCompletion = false;
	let total = 0;
	let hasTotal = false;
	let cacheRead = 0;
	let hasCacheRead = false;
	let cacheWrite = 0;
	let hasCacheWrite = false;

	for (const u of list) {
		if (!u) continue;
		any = true;
		if (u.promptTokens !== null) {
			prompt += u.promptTokens;
			hasPrompt = true;
		}
		if (u.completionTokens !== null) {
			completion += u.completionTokens;
			hasCompletion = true;
		}
		if (u.totalTokens !== null) {
			total += u.totalTokens;
			hasTotal = true;
		}
		if (u.cacheReadTokens !== null) {
			cacheRead += u.cacheReadTokens;
			hasCacheRead = true;
		}
		if (u.cacheWriteTokens !== null) {
			cacheWrite += u.cacheWriteTokens;
			hasCacheWrite = true;
		}
	}
	if (!any) return null;
	return {
		promptTokens: hasPrompt ? prompt : null,
		completionTokens: hasCompletion ? completion : null,
		totalTokens: hasTotal ? total : hasPrompt && hasCompletion ? prompt + completion : null,
		cacheReadTokens: hasCacheRead ? cacheRead : null,
		cacheWriteTokens: hasCacheWrite ? cacheWrite : null
	};
}

export function cacheHitPercentage(usage: AiTokenUsage | null): number | null {
	if (!usage || usage.cacheReadTokens === null || usage.cacheReadTokens <= 0) return null;
	const prompt = usage.promptTokens ?? 0;
	if (prompt <= 0) return null;
	const denom = usage.cacheReadTokens <= prompt ? prompt : prompt + usage.cacheReadTokens;
	return Math.min(100, Math.round((usage.cacheReadTokens / denom) * 100));
}

export function stopReasonInfo(stopReason: string | null): AiStopReasonInfo | null {
	if (!stopReason) return null;
	const raw = stopReason.trim();
	if (!raw) return null;
	switch (raw.toLowerCase()) {
		case 'end':
		case 'stop':
			return { raw, label: 'Ended normally', tone: 'ok' };
		case 'tool_use':
		case 'tool_calls':
			return { raw, label: 'Requested tools', tone: 'ok' };
		case 'max_tokens':
		case 'length':
			return { raw, label: 'Hit token limit', tone: 'waiting' };
		case 'stop_sequence':
			return { raw, label: 'Hit stop sequence', tone: 'waiting' };
		case 'budget':
			return { raw, label: 'Hit token budget', tone: 'waiting' };
		case 'max_iterations':
			return { raw, label: 'Hit turn limit', tone: 'waiting' };
		case 'refusal':
		case 'content_filter':
			return { raw, label: 'Model refused', tone: 'failed' };
		case 'invalid':
			return { raw, label: 'Schema validation failed', tone: 'failed' };
		default:
			return { raw, label: humanise(raw), tone: 'muted' };
	}
}

function parseMessageParts(content: unknown): { text: string; parts: AiMessagePart[] } {
	if (typeof content === 'string') {
		return { text: content, parts: content ? [{ kind: 'text', text: content }] : [] };
	}
	if (isBlobRef(content)) {
		return {
			text: content.filename || content.$runtaraBlob,
			parts: [{ kind: 'blob', blob: content }]
		};
	}
	if (Array.isArray(content)) {
		const parts: AiMessagePart[] = [];
		const textLines: string[] = [];
		for (const item of content) {
			if (typeof item === 'string') {
				if (item) {
					parts.push({ kind: 'text', text: item });
					textLines.push(item);
				}
				continue;
			}
			if (isBlobRef(item)) {
				parts.push({ kind: 'blob', blob: item });
				textLines.push(item.filename || item.$runtaraBlob);
				continue;
			}
			const rec = asRecord(item);
			if (!rec) continue;
			const type = asNonEmptyString(rec.type)?.toLowerCase();
			if (type === 'thinking' || type === 'reasoning') {
				const text =
					asNonEmptyString(rec.thinking ?? rec.reasoning ?? rec.text ?? rec.content) ?? '';
				if (text) parts.push({ kind: 'thinking', text });
				continue;
			}
			if (type === 'tool_use' || rec.function) {
				const fn = asRecord(rec.function);
				const name = asNonEmptyString(rec.name ?? fn?.name) ?? 'tool';
				const id = asNonEmptyString(rec.id ?? rec.tool_use_id ?? rec.tool_call_id);
				const input = rec.input ?? rec.arguments ?? fn?.arguments ?? null;
				parts.push({ kind: 'tool_use', id, name, input });
				textLines.push(`[tool_use: ${name}]`);
				continue;
			}
			if (type === 'tool_result') {
				const toolCallId = asNonEmptyString(rec.tool_call_id ?? rec.toolCallId ?? rec.tool_use_id);
				const isError = rec.is_error === true || rec.isError === true;
				parts.push({ kind: 'tool_result', toolCallId, content: rec.content ?? null, isError });
				textLines.push(`[tool_result${isError ? ': error' : ''}]`);
				continue;
			}
			const maybeBlob = rec.blob ?? rec.document ?? rec.file;
			if (isBlobRef(maybeBlob)) {
				parts.push({ kind: 'blob', blob: maybeBlob });
				textLines.push(maybeBlob.filename || maybeBlob.$runtaraBlob);
				continue;
			}
			if (typeof rec.text === 'string') {
				parts.push({ kind: 'text', text: rec.text });
				textLines.push(rec.text);
				continue;
			}
			if (typeof rec.content === 'string') {
				parts.push({ kind: 'text', text: rec.content });
				textLines.push(rec.content);
				continue;
			}
			if (type) {
				parts.push({ kind: 'text', text: `[${type}]` });
				textLines.push(`[${type}]`);
				continue;
			}
			const serialized = JSON.stringify(rec);
			parts.push({ kind: 'text', text: serialized });
			textLines.push(serialized);
		}
		return { text: textLines.filter(Boolean).join('\n'), parts };
	}
	if (content === null || content === undefined) return { text: '', parts: [] };
	const serialized = JSON.stringify(content);
	return { text: serialized, parts: [{ kind: 'text', text: serialized }] };
}

function extractMessages(raw: unknown): AiPromptMessage[] {
	if (!Array.isArray(raw)) return [];
	const out: AiPromptMessage[] = [];
	for (const entry of raw) {
		const rec = asRecord(entry);
		if (!rec) continue;
		const role = asNonEmptyString(rec.role) ?? 'message';
		const { text, parts } = parseMessageParts(rec.content);
		const hasRichParts = parts.some((p) => p.kind !== 'text');
		if (text || parts.length > 0) {
			out.push(hasRichParts ? { role, content: text, parts } : { role, content: text });
		}
	}
	return out;
}

function extractChoiceText(choice: unknown): string | null {
	if (typeof choice === 'string') return asNonEmptyString(choice);
	if (Array.isArray(choice)) {
		const texts: string[] = [];
		for (const item of choice) {
			const t = extractChoiceText(item);
			if (t) texts.push(t);
		}
		return texts.length ? texts.join('\n') : null;
	}
	const rec = asRecord(choice);
	if (!rec) return null;
	const direct = asNonEmptyString(rec.text ?? rec.content);
	if (direct) return direct;
	if ('Text' in rec) return extractChoiceText(rec.Text);
	if ('head' in rec) {
		const parts: string[] = [];
		const head = extractChoiceText(rec.head);
		if (head) parts.push(head);
		if (Array.isArray(rec.tail)) {
			for (const item of rec.tail) {
				const t = extractChoiceText(item);
				if (t) parts.push(t);
			}
		}
		return parts.length ? parts.join('\n') : null;
	}
	return null;
}

function extractToolCalls(raw: unknown): AiToolCallSummary[] {
	if (!Array.isArray(raw)) return [];
	const out: AiToolCallSummary[] = [];
	for (const entry of raw) {
		const rec = asRecord(entry);
		if (!rec) continue;
		const fn = asRecord(rec.function);
		const toolCallId = asNonEmptyString(rec.tool_call_id ?? rec.toolCallId ?? rec.id);
		const name = asNonEmptyString(rec.name ?? fn?.name) ?? 'tool';
		const args = rec.arguments ?? rec.args ?? rec.input ?? fn?.arguments ?? null;
		out.push({ toolCallId, name, arguments: args });
	}
	return out;
}

function extractToolResults(raw: unknown): AiToolResultSummary[] {
	if (!Array.isArray(raw)) return [];
	const out: AiToolResultSummary[] = [];
	for (const entry of raw) {
		const rec = asRecord(entry);
		if (!rec) continue;
		const toolCallId = asNonEmptyString(rec.tool_call_id ?? rec.toolCallId ?? rec.id);
		const isError = rec.is_error === true || rec.isError === true;
		out.push({ toolCallId, content: rec.content ?? null, isError });
	}
	return out;
}

/** Whether a run step represents an AI Tools capability call. */
export function isAiStep(
	step: Pick<RunStep, 'effect' | 'kindLabel' | 'inputs' | 'outputs'>
): boolean {
	if (step.effect && /^ai-tools\//i.test(step.effect)) return true;
	const kind = step.kindLabel.trim().toLowerCase();
	if (kind !== 'ai tools' && kind !== 'ai') return false;
	const ins = asRecord(stepInputs(step));
	const outs = asRecord(stepOutputs(step));
	return Boolean(
		ins?.prompt !== undefined ||
		ins?.user_prompt !== undefined ||
		ins?.userPrompt !== undefined ||
		ins?.messages !== undefined ||
		ins?.chat_history !== undefined ||
		ins?.chatHistory !== undefined ||
		ins?.system_prompt !== undefined ||
		ins?.systemPrompt !== undefined ||
		outs?.model !== undefined ||
		outs?.usage !== undefined ||
		outs?.structured_output !== undefined ||
		outs?.structuredOutput !== undefined ||
		outs?.choice !== undefined ||
		outs?.stop_reason !== undefined ||
		outs?.stopReason !== undefined
	);
}

/** Extract structured AI step details, or `null` for non-AI steps. */
export function aiStepView(
	step: Pick<RunStep, 'effect' | 'kindLabel' | 'inputs' | 'outputs'>
): AiStepSummary | null {
	if (!isAiStep(step)) return null;
	const ins = asRecord(stepInputs(step));
	const outs = asRecord(stepOutputs(step));

	const capabilityPart = step.effect?.split('/').slice(1).join('/') ?? '';
	const capabilityLabel = capabilityPart ? humanise(capabilityPart) : null;

	const model = asNonEmptyString(outs?.model) ?? asNonEmptyString(ins?.model);
	const usage = extractAiUsage(outs?.usage);
	const stopReason = asNonEmptyString(outs?.stop_reason ?? outs?.stopReason);
	const action = asNonEmptyString(outs?.action);
	const validationErrors = asStringArray(outs?.validation_errors ?? outs?.validationErrors);
	const reasoning = asNonEmptyString(ins?.reasoning);
	const cacheEnabled = typeof ins?.cache === 'boolean' ? ins.cache : null;
	const streamed = ins?.stream === true;
	const followUp = asNonEmptyString(ins?.follow_up ?? ins?.followUp);
	const thinking = asNonEmptyString(
		outs?.thinking ?? outs?.reasoning_content ?? outs?.reasoningContent
	);

	const systemPrompt = asNonEmptyString(
		ins?.system_prompt ?? ins?.systemPrompt ?? ins?.system ?? ins?.instructions
	);
	const prompt = asNonEmptyString(ins?.prompt ?? ins?.user_prompt ?? ins?.userPrompt ?? ins?.text);
	const messages = extractMessages(ins?.messages ?? ins?.chat_history ?? ins?.chatHistory);
	const documents = collectBlobRefs(ins?.documents ?? null);

	const rawStructured = outs?.structured_output ?? outs?.structuredOutput;
	const objectResponse =
		outs?.response !== undefined && outs?.response !== null && typeof outs.response === 'object'
			? outs.response
			: null;
	const hasStructuredOutput =
		(rawStructured !== undefined && rawStructured !== null) || objectResponse !== null;
	const structuredOutput =
		rawStructured !== undefined && rawStructured !== null ? rawStructured : objectResponse;

	const outputText =
		asNonEmptyString(outs?.text) ??
		extractChoiceText(outs?.choice) ??
		asNonEmptyString(outs?.response);

	const toolCalls = extractToolCalls(outs?.tool_calls ?? outs?.toolCalls);
	const pendingToolResults = extractToolResults(
		ins?.pending_tool_results ?? ins?.pendingToolResults
	);

	return {
		capabilityLabel,
		model,
		usage,
		stopReason,
		stopReasonInfo: stopReasonInfo(stopReason),
		action,
		validationErrors,
		reasoning,
		cacheEnabled,
		streamed,
		followUp,
		thinking,
		documents,
		systemPrompt,
		prompt,
		messages,
		outputText,
		structuredOutput,
		hasStructuredOutput,
		toolCalls,
		pendingToolResults
	};
}

/** Format token counts concisely: `"1,240 tokens (890 in · 350 out)"`, including cache counts when > 0. */
export function formatAiTokens(usage: AiTokenUsage): string {
	const total = usage.totalTokens;
	const parts: string[] = [];
	if (usage.cacheReadTokens !== null && usage.cacheReadTokens > 0) {
		parts.push(`${nf.format(usage.cacheReadTokens)} cached`);
	}
	if (usage.promptTokens !== null) parts.push(`${nf.format(usage.promptTokens)} in`);
	if (usage.completionTokens !== null) parts.push(`${nf.format(usage.completionTokens)} out`);
	if (usage.cacheWriteTokens !== null && usage.cacheWriteTokens > 0) {
		parts.push(`${nf.format(usage.cacheWriteTokens)} cache write`);
	}
	if (total !== null) {
		const unit = total === 1 ? 'token' : 'tokens';
		return parts.length
			? `${nf.format(total)} ${unit} (${parts.join(' · ')})`
			: `${nf.format(total)} ${unit}`;
	}
	return parts.join(' · ');
}

/** Format prompt/output tokens without repeating cached tokens (for layouts with a separate Cached row). */
export function formatAiTokensSplit(usage: AiTokenUsage): string {
	const parts: string[] = [];
	if (usage.promptTokens !== null) parts.push(`${nf.format(usage.promptTokens)} in`);
	if (usage.completionTokens !== null) parts.push(`${nf.format(usage.completionTokens)} out`);
	if (usage.totalTokens !== null) {
		return parts.length
			? `${nf.format(usage.totalTokens)} total (${parts.join(' · ')})`
			: `${nf.format(usage.totalTokens)} total`;
	}
	return parts.join(' · ');
}

function isAgentOutputsRecord(rec: Record<string, unknown> | null): boolean {
	if (!rec) return false;
	return (
		'stopReason' in rec ||
		'stop_reason' in rec ||
		('iterations' in rec && 'toolCalls' in rec) ||
		('response' in rec && ('usage' in rec || 'memorySaved' in rec))
	);
}

/** Compute a run-level AI summary across the run outputs and executed AI steps, or `null` if non-AI. */
export function aiRunSummary(
	run: Pick<RunDetail, 'inputs' | 'outputs'>,
	steps: RunStep[]
): AiRunSummary | null {
	const outs = asRecord(run.outputs);
	const hasAgentOutput = isAgentOutputsRecord(outs);

	const aiViews: Array<{ step: RunStep; view: AiStepSummary }> = [];
	for (const s of steps) {
		if (s.status === 'not_run') continue;
		const view = aiStepView(s);
		if (view) aiViews.push({ step: s, view });
	}

	if (!hasAgentOutput && aiViews.length === 0) return null;

	const ins = asRecord(run.inputs);
	const inputData = asRecord(ins?.data) ?? ins;
	const tokenBudget = asFiniteNumber(inputData?.tokenBudget ?? inputData?.token_budget);

	const stepUsage = mergeAiUsage(aiViews.map((x) => x.view.usage));
	const outUsage = extractAiUsage(outs?.usage);
	const usage =
		outUsage && (!stepUsage || (outUsage.totalTokens ?? 0) >= (stepUsage.totalTokens ?? 0))
			? outUsage
			: (stepUsage ?? outUsage);

	const turnsLoop = steps.find(
		(s) => !s.scopeId && (s.stepId === 'turns' || s.stepType === 'While') && s.iterationStats
	);
	const turns =
		asFiniteNumber(outs?.iterations) ??
		(turnsLoop?.iterationStats?.total && turnsLoop.iterationStats.total > 0
			? turnsLoop.iterationStats.total
			: aiViews.length);

	const toolCallCount = Array.isArray(outs?.toolCalls)
		? outs.toolCalls.length
		: aiViews.reduce((sum, x) => sum + x.view.toolCalls.length, 0);

	const retriedCount = aiViews.reduce((sum, x) => {
		const isRepair = x.view.action === 'invalid' || Boolean(x.view.followUp);
		const stepRetries = Math.max(0, x.step.attempts.length - 1);
		return sum + (isRepair ? 1 : 0) + stepRetries;
	}, 0);

	const lastView = aiViews[aiViews.length - 1]?.view ?? null;
	const stopReason =
		asNonEmptyString(outs?.stopReason ?? outs?.stop_reason) ?? lastView?.stopReason ?? null;

	const outValidationErrors = asStringArray(outs?.validationErrors ?? outs?.validation_errors);
	const validationErrors =
		outValidationErrors.length > 0 ? outValidationErrors : (lastView?.validationErrors ?? []);

	const memorySaved = typeof outs?.memorySaved === 'boolean' ? outs.memorySaved : null;
	const response = outs && 'response' in outs ? outs.response : null;

	return {
		turns,
		toolCallCount,
		retriedCount,
		usage,
		cacheHitPct: cacheHitPercentage(usage),
		tokenBudget: tokenBudget !== null && tokenBudget > 0 ? tokenBudget : null,
		stopReason,
		stopReasonInfo: stopReasonInfo(stopReason),
		validationErrors,
		memorySaved,
		hasAgentOutput,
		response
	};
}
