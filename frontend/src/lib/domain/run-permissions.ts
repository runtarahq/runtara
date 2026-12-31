// Effective run permissions formatting and permission-refusal classification (docs/run-permissions.md).
import type {
	RunConnectionsPermission,
	RunPermissions,
	RunPermissionScopePart,
	RunPermissionScopeRule,
	RunPublicHttpPermission,
	RunSignalPermission,
	RunStartPermission
} from '#lib/api/types.js';
import { errorEnvelope } from './run.js';

export type RunPermissionDomain =
	'start' | 'connections' | 'publicHttp' | 'signal' | 'control' | 'reads';

export interface RunPermissionRow {
	key: RunPermissionDomain;
	label: string;
	summary: string;
	narrowed: boolean;
	details?: string[];
}

export interface RunPermissionFormatOptions {
	/** Resolve a space ID to its workspace display name. */
	spaceName?: (id: string) => string | undefined;
	/** Resolve a connection ID to its display title. */
	connectionName?: (id: string) => string | undefined;
}

export type PermissionRefusalKind = 'connection' | 'public_http' | 'control';

export interface PermissionRefusal {
	kind: PermissionRefusalKind;
	/** Short badge label shown on step rows and error banners. */
	label: string;
	/** Specific heading explaining which permission boundary refused the call. */
	headline: string;
	/** Stable refusal code from the engine/agent (e.g. CONNECTION_DENIED). */
	code: string;
	/** Human-readable refusal detail returned by the engine. */
	detail: string;
}

export function unwrapScopeRules(
	value: RunStartPermission | RunConnectionsPermission | undefined
): RunPermissionScopeRule[] | null {
	if (value === undefined || value === 'any' || value === 'declared') return null;
	if (typeof value === 'object' && 'all' in value && Array.isArray(value.all)) {
		return value.all.length === 0 ? null : value.all;
	}
	return [value as RunPermissionScopeRule];
}

export function referencedConnectionIds(permissions: RunPermissions | null | undefined): string[] {
	const rules = unwrapScopeRules(permissions?.connections);
	if (!rules) return [];
	const ids: string[] = [];
	for (const rule of rules) {
		for (const id of rule.allow?.ids ?? []) if (!ids.includes(id)) ids.push(id);
		for (const id of rule.deny?.ids ?? []) if (!ids.includes(id)) ids.push(id);
	}
	return ids;
}

/** True when any domain on `permissions` narrows away from unrestricted workspace authority. */
export function isNarrowedPermissions(permissions: RunPermissions | null | undefined): boolean {
	if (!permissions) return false;
	if (unwrapScopeRules(permissions.start) !== null) return true;
	if (
		permissions.connections === 'declared' ||
		unwrapScopeRules(permissions.connections) !== null
	) {
		return true;
	}
	if (permissions.publicHttp !== undefined && permissions.publicHttp !== 'any') return true;
	if (permissions.signal !== undefined && permissions.signal !== 'any') return true;
	if (permissions.control !== undefined && permissions.control !== 'children') return true;
	if (permissions.reads !== undefined && permissions.reads !== 'tenant') return true;
	return false;
}

function hasPartEntries(part: RunPermissionScopePart | undefined): boolean {
	if (!part) return false;
	return Boolean(
		(part.spaces && part.spaces.length > 0) ||
		(part.tags && part.tags.length > 0) ||
		(part.ids && part.ids.length > 0)
	);
}

function formatList(items: string[], singular: string, plural: string): string {
	return `${items.length === 1 ? singular : plural} ${items.join(', ')}`;
}

function formatScopePart(
	part: RunPermissionScopePart,
	idNoun: [string, string],
	options?: RunPermissionFormatOptions
): string {
	const segments: string[] = [];
	if (part.spaces?.length) {
		const names = part.spaces.map((id) => options?.spaceName?.(id) ?? id);
		segments.push(formatList(names, 'space', 'spaces'));
	}
	if (part.tags?.length) {
		segments.push(formatList(part.tags, 'tag', 'tags'));
	}
	if (part.ids?.length) {
		const names =
			idNoun[0] === 'connection'
				? part.ids.map((id) => options?.connectionName?.(id) ?? id)
				: part.ids;
		segments.push(formatList(names, idNoun[0], idNoun[1]));
	}
	return segments.join(', ');
}

function formatScopeRule(
	rule: RunPermissionScopeRule,
	idNoun: [string, string],
	options?: RunPermissionFormatOptions
): string {
	const allowText = hasPartEntries(rule.allow) ? formatScopePart(rule.allow!, idNoun, options) : '';
	const denyText = hasPartEntries(rule.deny) ? formatScopePart(rule.deny!, idNoun, options) : '';

	// Omitted or empty `allow` admits nothing, even when `deny` is non-empty (`ScopeRule::admits_with`).
	if (!allowText) return 'None';
	if (denyText) return `Only ${allowText}; except ${denyText}`;
	return `Only ${allowText}`;
}

function formatRuleChain(
	rules: RunPermissionScopeRule[],
	idNoun: [string, string],
	options?: RunPermissionFormatOptions
): { summary: string; details?: string[] } {
	if (rules.length === 1) {
		return { summary: formatScopeRule(rules[0], idNoun, options) };
	}
	return {
		summary: `Must match all ${rules.length} rules`,
		details: rules.map((r) => formatScopeRule(r, idNoun, options))
	};
}

function formatPublicHttp(value: RunPublicHttpPermission | undefined): {
	summary: string;
	narrowed: boolean;
} {
	if (value === undefined || value === 'any') {
		return { summary: 'Any public host', narrowed: false };
	}
	if (value === 'none') {
		return { summary: 'Blocked', narrowed: true };
	}
	const hosts = value.allowHosts ?? [];
	if (hosts.length === 0) {
		return { summary: 'Blocked', narrowed: true };
	}
	return { summary: `Only ${hosts.join(', ')}`, narrowed: true };
}

function formatSignal(value: RunSignalPermission | undefined): {
	summary: string;
	narrowed: boolean;
} {
	if (value === undefined || value === 'any') {
		return { summary: 'Lineage and any action key', narrowed: false };
	}
	if (value === 'lineage') {
		return { summary: "This run's lineage only", narrowed: true };
	}
	if (value === 'none') {
		return { summary: 'Blocked', narrowed: true };
	}
	const lineage = Boolean(value.lineage);
	const keys = value.actionKeys ?? [];
	if (!lineage && keys.length === 0) {
		return { summary: 'Blocked', narrowed: true };
	}
	if (lineage && keys.length === 0) {
		return { summary: "This run's lineage only", narrowed: true };
	}
	const keyWords = formatList(keys, 'action key', 'action keys');
	if (!lineage) {
		return { summary: `Only ${keyWords}`, narrowed: true };
	}
	return { summary: `Lineage and ${keyWords}`, narrowed: true };
}

/** Plain-language summary rows for every domain of a run's effective permission set. */
export function describeRunPermissions(
	permissions: RunPermissions,
	options?: RunPermissionFormatOptions
): RunPermissionRow[] {
	const startRules = unwrapScopeRules(permissions.start);
	const start = startRules
		? { ...formatRuleChain(startRules, ['workflow', 'workflows'], options), narrowed: true }
		: { summary: 'Any workflow in workspace', narrowed: false };

	const connectionRules = unwrapScopeRules(permissions.connections);
	const connections =
		permissions.connections === 'declared'
			? { summary: 'Only connections declared in this workflow', narrowed: true }
			: connectionRules
				? {
						...formatRuleChain(connectionRules, ['connection', 'connections'], options),
						narrowed: true
					}
				: { summary: 'Any connection in workspace', narrowed: false };

	const publicHttp = formatPublicHttp(permissions.publicHttp);
	const signal = formatSignal(permissions.signal);
	const control =
		permissions.control === 'none'
			? { summary: 'Blocked', narrowed: true }
			: { summary: 'Direct children', narrowed: false };
	const reads =
		permissions.reads === 'lineage'
			? { summary: "This run's lineage only", narrowed: true }
			: { summary: 'Whole workspace', narrowed: false };

	return [
		{ key: 'start', label: 'Child workflows', ...start },
		{ key: 'connections', label: 'Connections', ...connections },
		{ key: 'publicHttp', label: 'Public HTTP', ...publicHttp },
		{ key: 'signal', label: 'Signals', ...signal },
		{ key: 'control', label: 'Child control', ...control },
		{ key: 'reads', label: 'Reads', ...reads }
	];
}

/** Compact one-line summary of narrowed domains for tight spaces (e.g. canvas run panel). */
export function compactPermissionsSummary(
	permissions: RunPermissions | null | undefined,
	options?: RunPermissionFormatOptions
): string[] {
	if (!permissions || !isNarrowedPermissions(permissions)) return [];
	return describeRunPermissions(permissions, options)
		.filter((r) => r.narrowed)
		.map((r) => `${r.label}: ${r.summary}`);
}

interface ExtractedError {
	code: string | null;
	message: string;
}

function extractError(input: unknown): ExtractedError | null {
	if (input === null || input === undefined) return null;
	if (typeof input === 'string') {
		const trimmed = input.trim();
		if (!trimmed) return null;
		const env = errorEnvelope(trimmed);
		if (env && (env.code || env.message)) {
			return {
				code: env.code,
				message: env.message ?? trimmed
			};
		}
		// Match leading `CODE: message` form (e.g. `CONNECTION_DENIED: ...`, `control-denied: ...`).
		const prefix = trimmed.match(
			/^(?:Failed at step \d+:\s*)?([A-Z][A-Z0-9_]*|control-denied):\s*(.+)$/s
		);
		if (prefix) {
			return { code: prefix[1], message: prefix[2].trim() };
		}
		return { code: null, message: trimmed };
	}
	if (typeof input === 'object' && !Array.isArray(input)) {
		const rec = input as Record<string, unknown>;
		const code = typeof rec.code === 'string' && rec.code.trim() ? rec.code.trim() : null;
		const message =
			typeof rec.message === 'string' && rec.message.trim() ? rec.message.trim() : null;
		if (code || message) {
			return { code, message: message ?? code ?? '' };
		}
		if ('error' in rec) {
			return extractError(rec.error);
		}
	}
	return null;
}

function controlHeadline(message: string): string {
	const lower = message.toLowerCase();
	if (lower.includes('start') || lower.includes('workflow')) {
		return 'Workflow start blocked by run permissions';
	}
	if (lower.includes('signal')) {
		return 'Signal blocked by run permissions';
	}
	if (lower.includes('read') || lower.includes('list') || lower.includes('query')) {
		return 'Control read blocked by run permissions';
	}
	return 'Control action blocked by run permissions';
}

function classifyExtracted(extracted: ExtractedError | null): PermissionRefusal | null {
	if (!extracted) return null;
	const code = extracted.code;
	const message = extracted.message;

	if (code) {
		const upper = code.toUpperCase();
		if (upper === 'CONNECTION_DENIED' || upper.endsWith('_CONNECTION_DENIED')) {
			return {
				kind: 'connection',
				label: 'Blocked by run permissions',
				headline: 'Connection blocked by run permissions',
				code,
				detail: message
			};
		}
		if (upper === 'HTTP_DESTINATION_DENIED' || upper.endsWith('_DESTINATION_DENIED')) {
			return {
				kind: 'public_http',
				label: 'Blocked by run permissions',
				headline: 'Public HTTP blocked by run permissions',
				code,
				detail: message
			};
		}
		if (upper === 'CONTROL_DENIED' || code === 'control-denied') {
			return {
				kind: 'control',
				label: 'Blocked by run permissions',
				headline: controlHeadline(message),
				code,
				detail: message
			};
		}
		// Never treat non-refusal structured codes (MISSING_CONNECTION, NOT_FOUND, UPSTREAM_ERROR, etc.)
		// as permission refusals.
		return null;
	}

	// Plain-text fallback only for the engine's explicit run-permission refusal phrasing.
	if (/^run permissions do not allow\b/i.test(message)) {
		const lower = message.toLowerCase();
		if (lower.includes('unauthenticated http') || lower.includes('public http')) {
			return {
				kind: 'public_http',
				label: 'Blocked by run permissions',
				headline: 'Public HTTP blocked by run permissions',
				code: 'HTTP_DESTINATION_DENIED',
				detail: message
			};
		}
		if (lower.includes('connection')) {
			return {
				kind: 'connection',
				label: 'Blocked by run permissions',
				headline: 'Connection blocked by run permissions',
				code: 'CONNECTION_DENIED',
				detail: message
			};
		}
		return {
			kind: 'control',
			label: 'Blocked by run permissions',
			headline: controlHeadline(message),
			code: 'CONTROL_DENIED',
			detail: message
		};
	}

	return null;
}

/**
 * Classifies a step or run error as a run-permission refusal, returning `null` for ordinary
 * upstream failures, missing connections, timeouts, or user errors.
 */
export function permissionRefusal(
	error: unknown,
	fallback?: string | null
): PermissionRefusal | null {
	return classifyExtracted(extractError(error)) ?? classifyExtracted(extractError(fallback));
}
