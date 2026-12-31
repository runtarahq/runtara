// Plain-English diagnostic headlines and one-click quick-fix builders driven by
// the compiler's structured `code`, `params`, `related`, and `fix` fields (SYN-973).
import { utf8ByteOffsetToUtf16 } from './code/utf8';
import type { DiagnosticView, FlowGraphView, SourceSpanView, UiEdit } from './types';

function strParam(diag: DiagnosticView, key: string): string | null {
	const v = diag.params?.[key];
	return typeof v === 'string' && v.trim() ? v : null;
}

function numParam(diag: DiagnosticView, key: string): number | null {
	const v = diag.params?.[key];
	return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function strArrayParam(diag: DiagnosticView, key: string): string[] {
	const v = diag.params?.[key];
	return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
}

/** First `didYouMean` candidate (the compiler emits either a string array or a single string). */
function didYouMeanParam(diag: DiagnosticView): string | null {
	const single = strParam(diag, 'didYouMean');
	if (single) return single;
	const list = strArrayParam(diag, 'didYouMean');
	return list.find((s) => s.trim().length > 0) ?? null;
}

/** Human-friendly summary sentence for a diagnostic, falling back to `diag.message`. */
export function diagnosticHeadline(diag: DiagnosticView): string {
	switch (diag.code) {
		case 'E152': {
			const id = strParam(diag, 'id');
			return id ? `Two steps share the ID "${id}".` : diag.message;
		}
		case 'E137': {
			const v = strParam(diag, 'variable');
			return v ? `Workflow setting "${v}" hasn't been declared yet.` : diag.message;
		}
		case 'E022': {
			const input = strParam(diag, 'input');
			const effect = strParam(diag, 'effect');
			if (input && effect) return `Missing required input "${input}" on ${effect}.`;
			return diag.message;
		}
		case 'E025': {
			const input = strParam(diag, 'input');
			const effect = strParam(diag, 'effect');
			if (input && effect) return `"${input}" on ${effect} can't be empty (nil).`;
			return diag.message;
		}
		case 'E026': {
			const input = strParam(diag, 'input');
			const effect = strParam(diag, 'effect');
			const didYouMean = didYouMeanParam(diag);
			if (input && effect) {
				return didYouMean
					? `Unknown input "${input}" on ${effect} — did you mean "${didYouMean}"?`
					: `Unknown input "${input}" on ${effect}.`;
			}
			return diag.message;
		}
		case 'E027': {
			const option = strParam(diag, 'option');
			return option
				? `":${option}" belongs in step settings (^{:${option} ...}), not inside inputs.`
				: diag.message;
		}
		case 'E028': {
			const input = strParam(diag, 'input');
			const expected = strParam(diag, 'expected');
			const found = strParam(diag, 'found');
			if (input && expected && found) {
				return `"${input}" expects ${expected}, but received ${found}.`;
			}
			return diag.message;
		}
		case 'E029': {
			const field = strParam(diag, 'field');
			const didYouMean = didYouMeanParam(diag);
			if (field) {
				return didYouMean
					? `Unknown input field ":${field}" — did you mean ":${didYouMean}"?`
					: `Unknown workflow input field ":${field}".`;
			}
			return diag.message;
		}
		case 'E030': {
			const field = strParam(diag, 'field');
			const expected = strParam(diag, 'expected');
			const found = strParam(diag, 'found');
			if (field && expected && found) {
				return `Workflow output "${field}" expects ${expected}, but got ${found}.`;
			}
			if (field) return `Workflow output "${field}" doesn't match the declared :outputs schema.`;
			return diag.message;
		}
		case 'E031': {
			const field = strParam(diag, 'field');
			const targetType = strParam(diag, 'targetType');
			const didYouMean = didYouMeanParam(diag);
			if (field) {
				const base = targetType
					? `Field ":${field}" isn't on ${targetType}`
					: `Unknown field ":${field}"`;
				return didYouMean ? `${base} — did you mean ":${didYouMean}"?` : `${base}.`;
			}
			return diag.message;
		}
		case 'E032': {
			const binding = strParam(diag, 'binding');
			const input = strParam(diag, 'input');
			if (binding && input) {
				return `"${binding}" may be empty (nil), but "${input}" is required.`;
			}
			return diag.message;
		}
		case 'E033': {
			const value = strParam(diag, 'value');
			const didYouMean = didYouMeanParam(diag);
			if (value) {
				return didYouMean
					? `"${value}" isn't a valid option — did you mean "${didYouMean}"?`
					: `"${value}" isn't one of the allowed options.`;
			}
			return diag.message;
		}
		case 'E034': {
			const op = strParam(diag, 'op');
			const expected = strParam(diag, 'expected');
			const found = strParam(diag, 'found');
			if (op && expected && found) {
				return `\`${op}\` expects ${expected}, but received ${found}.`;
			}
			return diag.message;
		}
		case 'E035': {
			const op = strParam(diag, 'op');
			const left = strParam(diag, 'left');
			const right = strParam(diag, 'right');
			const didYouMean = didYouMeanParam(diag);
			const always = op === 'not=' ? 'true' : 'false';
			if (didYouMean) {
				return `This comparison is always ${always} — did you mean "${didYouMean}"?`;
			}
			if (left && right) {
				return `Comparing ${left} with ${right} is always ${always}.`;
			}
			return diag.message;
		}
		case 'W083': {
			const field = strParam(diag, 'field');
			const didYouMean = didYouMeanParam(diag);
			if (field) {
				return didYouMean
					? `Extra output field ":${field}" isn't declared in :outputs — did you mean ":${didYouMean}"?`
					: `Extra output field ":${field}" isn't declared in :outputs.`;
			}
			return diag.message;
		}
		case 'W088': {
			const branch = strParam(diag, 'branch');
			return branch ? `The ${branch} branch can never run.` : diag.message;
		}
		case 'W101': {
			const binding = strParam(diag, 'binding');
			const op = strParam(diag, 'op');
			return binding
				? `Loop value "${binding}" grows via ${op ?? 'accumulation'} on every pass across a pause.`
				: diag.message;
		}
		case 'W103': {
			const binding = strParam(diag, 'binding');
			const fields = strArrayParam(diag, 'fields');
			if (binding && fields.length > 0) {
				return `"${binding}" is saved whole across pauses, though only ${fields.map((f) => `:${f}`).join(', ')} is used.`;
			}
			return diag.message;
		}
		case 'W104': {
			const effects = strArrayParam(diag, 'effects');
			return effects.length > 0
				? `These parallel steps run sequentially because ${effects.join(', ')} can't overlap.`
				: 'These parallel steps run sequentially instead of overlapping.';
		}
		case 'W106': {
			const max = numParam(diag, 'maxWaveTickets') ?? 512;
			return `Parallel fan-out has no cap (or exceeds ${max}) — add ^{:parallelism N} to bound concurrency.`;
		}
		case 'W108': {
			const depth = numParam(diag, 'depth');
			const count = numParam(diag, 'bufferCount');
			return depth && count
				? `Nested list results (depth ${depth}, ${count} live buffers) can grow snapshots multiplicatively.`
				: diag.message;
		}
		case 'W109': {
			const liveSlots = numParam(diag, 'liveSlots');
			const threshold = numParam(diag, 'threshold');
			return liveSlots !== null && threshold !== null
				? `${liveSlots} values are carried across this pause (above the ${threshold}-value budget).`
				: diag.message;
		}
		case 'L031': {
			const name = strParam(diag, 'name');
			const didYouMean = didYouMeanParam(diag);
			if (name) {
				return didYouMean
					? `"${name}" isn't available here — did you mean "${didYouMean}"?`
					: `"${name}" isn't available at this step.`;
			}
			return diag.message;
		}
		case 'L005': {
			const close = strParam(diag, 'close');
			return close ? `Unclosed bracket — missing "${close}".` : diag.message;
		}
		case 'L006': {
			const key = strParam(diag, 'key');
			return key ? `Missing value after "${key}".` : diag.message;
		}
		default:
			return diag.message;
	}
}

export interface DiagnosticSourceEdit {
	span: SourceSpanView;
	replacement: string;
}

export interface DiagnosticQuickFix {
	label: string;
	/** Either apply a typed UiEdit directly, patch the source span directly, or focus a node. */
	edit?: UiEdit;
	sourceEdit?: DiagnosticSourceEdit;
	focusNodeId?: string;
}

/** Apply a UTF-8 byte-span replacement directly to `source`. Returns null if span is synthetic. */
export function applySourceSpanEdit(source: string, edit: DiagnosticSourceEdit): string | null {
	if (edit.span.start === 0 && edit.span.end === 0 && edit.replacement === '') return null;
	if (
		edit.span.start === 0 &&
		edit.span.end === 0 &&
		edit.span.startLine === 1 &&
		edit.span.startCol === 1
	) {
		return null;
	}
	const from = utf8ByteOffsetToUtf16(source, edit.span.start);
	const to = utf8ByteOffsetToUtf16(source, edit.span.end);
	if (from > to || from < 0 || to > source.length) return null;
	return source.slice(0, from) + edit.replacement + source.slice(to);
}

function formatRenameReplacement(
	diag: DiagnosticView,
	suggestion: string,
	source?: string
): string {
	if (source && (diag.span.start > 0 || diag.span.end > 0)) {
		const from = utf8ByteOffsetToUtf16(source, diag.span.start);
		const to = utf8ByteOffsetToUtf16(source, diag.span.end);
		const slice = source.slice(from, to);
		if (slice.startsWith(':') && !suggestion.startsWith(':')) {
			return `:${suggestion}`;
		}
		if (slice.startsWith('"') && slice.endsWith('"') && !suggestion.startsWith('"')) {
			return JSON.stringify(suggestion);
		}
	}
	if (
		(diag.code === 'E026' ||
			diag.code === 'E029' ||
			diag.code === 'E031' ||
			diag.code === 'W083') &&
		!suggestion.startsWith(':')
	) {
		return `:${suggestion}`;
	}
	if ((diag.code === 'E033' || diag.code === 'E035') && !suggestion.startsWith('"')) {
		return JSON.stringify(suggestion);
	}
	return suggestion;
}

function nextUniqueStepId(base: string, flowGraph: FlowGraphView | null): string {
	const used = new Set((flowGraph?.nodes ?? []).map((n) => n.id));
	const clean = base.replace(/-\d+$/, '');
	let n = 2;
	while (used.has(`${clean}-${n}`)) n += 1;
	return `${clean}-${n}`;
}

/** Build a one-click visual or source-level fix when the compiler tagged the diagnostic with `fix`. */
export function quickFixFor(
	diag: DiagnosticView,
	flowGraph: FlowGraphView | null,
	source?: string
): DiagnosticQuickFix | null {
	if (!diag.fix) return null;
	switch (diag.fix) {
		case 'rename-step': {
			const id = strParam(diag, 'id') ?? diag.nodeId;
			if (!diag.nodeId || !id) return null;
			const nextId = nextUniqueStepId(id, flowGraph);
			return {
				label: `Rename to "${nextId}"`,
				edit: { op: 'updateStepConfig', nodeId: diag.nodeId, id: nextId }
			};
		}
		case 'declare-variable': {
			const variable = strParam(diag, 'variable');
			if (!variable) return null;
			return {
				label: `Add setting "${variable}"`,
				edit: {
					op: 'upsertVariable',
					name: variable,
					variable: { type: 'string', value: '' }
				}
			};
		}
		case 'add-input': {
			if (!diag.nodeId) return null;
			const input = strParam(diag, 'input');
			return {
				label: input ? `Fill "${input}" in step` : 'Open step to fill input',
				focusNodeId: diag.nodeId
			};
		}
		case 'rename-reference': {
			const suggestion = didYouMeanParam(diag);
			if (!suggestion || (diag.span.start === 0 && diag.span.end === 0)) return null;
			const replacement = formatRenameReplacement(diag, suggestion, source);
			return {
				label: `Change to ${replacement.startsWith('"') ? replacement : `"${replacement}"`}`,
				sourceEdit: { span: diag.span, replacement }
			};
		}
		case 'move-to-metadata': {
			const option = strParam(diag, 'option');
			if (diag.nodeId) {
				return {
					label: option ? `Move ":${option}" to step settings` : 'Move option to step settings',
					focusNodeId: diag.nodeId
				};
			}
			return null;
		}
		case 'close-form': {
			const close = strParam(diag, 'close');
			if (!close || (diag.span.start === 0 && diag.span.end === 0)) return null;
			return {
				label: `Insert "${close}"`,
				sourceEdit: {
					span: {
						...diag.span,
						start: diag.span.end,
						end: diag.span.end
					},
					replacement: close
				}
			};
		}
		case 'remove-delimiter': {
			if (diag.span.start === 0 && diag.span.end === 0) return null;
			const found = strParam(diag, 'found');
			return {
				label: found ? `Remove stray "${found}"` : 'Remove stray delimiter',
				sourceEdit: { span: diag.span, replacement: '' }
			};
		}
		case 'complete-map': {
			if (diag.span.start === 0 && diag.span.end === 0) return null;
			const key = strParam(diag, 'key');
			return {
				label: key ? `Add nil value after "${key}"` : 'Add nil value',
				sourceEdit: {
					span: {
						...diag.span,
						start: diag.span.end,
						end: diag.span.end
					},
					replacement: ' nil'
				}
			};
		}
		default:
			return null;
	}
}

/** Field name a diagnostic refers to on a step (`connection`, `url`, …), when known. */
export function diagnosticFieldName(diag: DiagnosticView): string | null {
	if (diag.fieldName?.trim()) return diag.fieldName.trim();
	const input = strParam(diag, 'input');
	if (input) return input;
	const option = strParam(diag, 'option');
	if (option) return option;
	return null;
}
