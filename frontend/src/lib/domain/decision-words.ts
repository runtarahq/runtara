// A decision as people read it: facts with words for labels and figures with separators, and a
// title that is never the engine's "Unnamed". Applied as decisions arrive, so every page agrees.
import type { Decision, DecisionClosureReason, DecisionQuestion } from '#lib/api/types.js';
import { humanise } from './decisions';

const nf = new Intl.NumberFormat('en-US', { maximumFractionDigits: 6 });

/** "currentLimit" → "Current limit"; a label already in words stays as it is. */
export function factLabel(label: string): string {
	return !/\s/.test(label) && /[a-z][A-Z]|_|^[a-z]/.test(label) ? humanise(label) : label;
}

/** "250000" → "250,000"; anything that is not a plain number stays as it is. */
export function factValue(value: string): string {
	const t = value.trim();
	if (!/^-?\d+(\.\d+)?$/.test(t)) return value;
	const n = Number(t);
	return Number.isFinite(n) && Math.abs(n) >= 1000 ? nf.format(n) : value;
}

export interface FactPart {
	text: string;
	href: string | null;
}

const HTTP_URL_RE = /https?:\/\/[^\s<>"']+/gi;

function safeHttpHref(raw: string): string | null {
	try {
		const parsed = new URL(raw);
		if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
		return parsed.href;
	} catch {
		return null;
	}
}

/** Trim trailing sentence punctuation (and unmatched closing brackets) from an inline URL. */
function trimUrlTail(candidate: string): { url: string; tail: string } {
	let url = candidate;
	let tail = '';
	while (url.length > 0) {
		const last = url[url.length - 1];
		if (/[.,;:!?]/.test(last)) {
			url = url.slice(0, -1);
			tail = last + tail;
			continue;
		}
		if (last === ')') {
			const opens = (url.match(/\(/g) ?? []).length;
			const closes = (url.match(/\)/g) ?? []).length;
			if (closes > opens) {
				url = url.slice(0, -1);
				tail = last + tail;
				continue;
			}
		}
		if (last === ']') {
			const opens = (url.match(/\[/g) ?? []).length;
			const closes = (url.match(/\]/g) ?? []).length;
			if (closes > opens) {
				url = url.slice(0, -1);
				tail = last + tail;
				continue;
			}
		}
		break;
	}
	return { url, tail };
}

/** Split a fact value into plain text and safe `http:`/`https:` link segments. */
export function factParts(value: string): FactPart[] {
	if (!value) return [{ text: value, href: null }];
	const parts: FactPart[] = [];
	let cursor = 0;
	HTTP_URL_RE.lastIndex = 0;
	for (const match of value.matchAll(HTTP_URL_RE)) {
		const start = match.index ?? 0;
		const { url, tail } = trimUrlTail(match[0]);
		const href = safeHttpHref(url);
		if (!href) continue;
		if (start > cursor) parts.push({ text: value.slice(cursor, start), href: null });
		parts.push({ text: url, href });
		cursor = start + match[0].length - tail.length;
	}
	if (cursor < value.length) parts.push({ text: value.slice(cursor), href: null });
	return parts.length ? parts : [{ text: value, href: null }];
}

/** The question's title: its own, else the question key's last part in words, else the workflow. */
export function questionTitle(q: {
	question: string;
	questionKey?: string;
	key?: string;
	workflowName: string;
}): string {
	const own = q.question?.trim();
	if (own && own !== 'Unnamed') return own;
	const key = (q.questionKey ?? q.key ?? '').split('/').at(-1) ?? '';
	if (key && !/^[0-9a-f-]{20,}$/i.test(key)) return humanise(key);
	return q.workflowName;
}

export function tidyDecision(d: Decision): Decision {
	return {
		...d,
		question: questionTitle(d),
		facts: d.facts.map((f) => ({ label: factLabel(f.label), value: factValue(f.value) }))
	};
}

export function tidyQuestion(q: DecisionQuestion): DecisionQuestion {
	return {
		...q,
		question: questionTitle(q),
		facts: q.facts.map((f) => ({ ...f, label: factLabel(f.label) }))
	};
}

/**
 * What an answer was, in words: the chosen value ("Rejected") and its reason. Older answers
 * are labelled only "Answered": the value they carry says more.
 */
export function answerWords(a: NonNullable<Decision['answered']>): {
	label: string;
	note: string | null;
} {
	const v = a.value && typeof a.value === 'object' ? (a.value as Record<string, unknown>) : null;
	let label = a.label;
	if ((!label || label === 'Answered') && v) {
		const pick = v.decision ?? v.answer ?? v.choice;
		if (typeof pick === 'string' || typeof pick === 'boolean') label = humanise(pick);
	}
	const text = (x: unknown) => (typeof x === 'string' && x.trim() ? x.trim() : null);
	const note = a.note ?? (v ? (text(v.reason) ?? text(v.note) ?? text(v.comment)) : null);
	return { label: label || 'Answered', note };
}

/** Why a decision closed without an answer, as a sentence. */
export function closedWords(reason: DecisionClosureReason | null | undefined): string {
	switch (reason) {
		case 'expired':
			return 'Nobody answered in time.';
		case 'abandoned':
			return 'The run stopped waiting for an answer.';
		case 'instance_terminated':
			return 'The run ended before anyone answered.';
		default:
			return 'This question can no longer be answered.';
	}
}
