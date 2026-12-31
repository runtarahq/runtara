// The Studio's words (spec 15, "Three sources"): what the author wrote, the step's settings
// rendered by a fixed rule, or what a run recorded. Never DSL kinds, ids, or code in copy.
import type { FlowNode, FlowNodeKind } from './types';

/** A step kind in words, as the panel heading and card kind line say it (spec 15). */
export const KIND_WORDS: Record<FlowNodeKind, string> = {
	Start: 'Start',
	Finish: 'Done',
	Binding: 'Value',
	Agent: 'App step',
	EmbedWorkflow: 'Run another workflow',
	Delay: 'Wait for a while',
	WaitForSignal: 'Wait for a signal',
	WaitForInstances: 'Wait for runs it started',
	SetState: 'Remember values',
	GetState: 'Read remembered values',
	Log: 'Write to the log',
	Error: 'Stop with an error',
	If: 'Yes / no',
	Cond: 'Paths with conditions',
	Case: 'Route by value',
	Parallel: 'At the same time',
	Split: 'For each',
	Loop: 'Repeat',
	Try: 'If it fails',
	Merge: 'Join'
};

export function kindWords(kind: string): string {
	return KIND_WORDS[kind as FlowNodeKind] ?? sentenceCase(String(kind));
}

/** "log-stock-check" / "log_stock_check" / "logStockCheck" → "Log stock check". */
export function sentenceCase(raw: string): string {
	const words = raw
		.replace(/([a-z0-9])([A-Z])/g, '$1 $2')
		.replace(/[-_.:/]+/g, ' ')
		.trim()
		.split(/\s+/)
		.filter(Boolean);
	if (words.length === 0) return '';
	const lower = words.map((w) =>
		/^[A-Z0-9]{2,}$/.test(w) ? w : (KNOWN_WORDS[w.toLowerCase()] ?? w.toLowerCase())
	);
	lower[0] = lower[0].charAt(0).toUpperCase() + lower[0].slice(1);
	return lower.join(' ');
}

/**
 * Words that keep their own spelling inside a sentence (SYN-975): "openai_api_key" reads
 * "OpenAI API key", not "Openai api key".
 */
const KNOWN_WORDS: Record<string, string> = {
	ai: 'AI',
	api: 'API',
	aws: 'AWS',
	csv: 'CSV',
	ftp: 'FTP',
	gcp: 'GCP',
	http: 'HTTP',
	https: 'HTTPS',
	id: 'ID',
	json: 'JSON',
	jwt: 'JWT',
	llm: 'LLM',
	mcp: 'MCP',
	oauth: 'OAuth',
	oauth2: 'OAuth2',
	openai: 'OpenAI',
	pdf: 'PDF',
	s3: 'S3',
	sftp: 'SFTP',
	sms: 'SMS',
	smtp: 'SMTP',
	sql: 'SQL',
	ssh: 'SSH',
	url: 'URL',
	xai: 'xAI',
	xml: 'XML'
};

/**
 * A binding name a step got only because the code needed one (`res`, `sig`, `delay-1`): not a
 * name the author chose, so the card says what the step does instead (SYN-975).
 */
export const THROWAWAY_BINDING =
	/^(?:[a-z]{1,2}|res|resp|response|result|ret|out|output|val|value|tmp|temp|sig|signal|data|delay|wait|sleep|log|step|call|reply|answer|decision)(?:[-_]?\d+)?$/i;

/**
 * A step's name: what the author wrote (its label) when it is not just the id, else the id
 * in words. A node with neither says what it does by its kind (rule 2).
 */
export function stepName(node: Pick<FlowNode, 'id' | 'label' | 'kind' | 'named'>): string {
	const label = node.label?.trim();
	if (node.named === false) return kindWords(node.kind);
	if (label && label !== node.id) return label;
	if (node.kind === 'Finish') return 'Done';
	if (node.kind === 'Start') return label || 'Start';
	const fromId =
		node.id && (node.named === true || !LEGACY_GENERATED_ID.test(node.id))
			? sentenceCase(node.id)
			: '';
	return fromId || kindWords(node.kind);
}

/**
 * Ids an older projection made up for nodes it had no name for. Read only when the projection
 * does not say whether a node is `named` (before runtara 16); never for a run's steps.
 */
const LEGACY_GENERATED_ID =
	/^(?:(?:merge|node|step)[:_-]?\d*|(?:if|cond|case|try|parallel|split|while|call|fail|bind)[:_-]\d+)$/;

/** A branch or slot pill: "true" → "Yes", "false"/"else" → "No", "default" → "Otherwise". */
export function branchWords(raw: string | undefined | null): string {
	const v = (raw ?? '').trim();
	switch (v.toLowerCase()) {
		case 'true':
		case 'then':
		case 'yes':
			return 'Yes';
		case 'false':
		case 'else':
		case 'no':
			return 'No';
		case 'default':
		case ':default':
		case 'otherwise':
			return 'Otherwise';
		case 'body':
			return 'Each item';
		case 'catch':
			return 'If it fails';
		case 'on-wait':
		case 'onwait':
			return 'Before waiting';
		default:
			return v.replace(/^:/, '');
	}
}

/** Milliseconds in human units: 1500 → "1.5 seconds", 300000 → "5 minutes". */
export function durationWords(ms: number | null | undefined): string {
	if (ms === null || ms === undefined || !Number.isFinite(ms)) return '';
	if (ms < 1000) return `${Math.round(ms)} ms`;
	const units: [number, string][] = [
		[86_400_000, 'day'],
		[3_600_000, 'hour'],
		[60_000, 'minute'],
		[1000, 'second']
	];
	for (const [size, name] of units) {
		if (ms >= size) {
			const n = Math.round((ms / size) * 10) / 10;
			return `${n} ${name}${n === 1 ? '' : 's'}`;
		}
	}
	return `${ms} ms`;
}

/** A list of field names for an end pill: "returns sku, status" (rule 2). */
export function returnsWords(fields: readonly string[]): string {
	if (fields.length === 0) return 'returns nothing';
	const shown = fields.slice(0, 3).join(', ');
	return fields.length > 3 ? `returns ${shown} +${fields.length - 3}` : `returns ${shown}`;
}
