// Changing a connection in place (connection-credentials brief): its id stays, so every workflow
// bound to it keeps working with the new key. The form starts from the connection's edit
// projection; a secret is never shown, only whether it is set, and is sent sealed.
//
// The update is one request sent twice: first for seal's offer (POST /connections/{id}/offer),
// then, with the sealed secrets added, as the save (PUT /connections/{id}). Both derive their
// policy from the request, so it must not change between them.
import { ApiRequestError, core } from '#lib/api/client.js';
import type {
	ConnectionDetail,
	ConnectionEditProjection,
	ConnectionFormField,
	ConnectionType,
	FormSection,
	RateLimitConfigDto,
	SealOffer,
	UpdateConnectionRequest
} from '#lib/api/types.js';
import { evalCondition, primitiveStr } from './form-conditions';
import { sealSecrets } from './seal';

/** How a field takes part in an edit. */
export type EditKind =
	/** A secret: never shown; "Set · Replace", sent sealed under `write`. */
	| 'secret'
	/** A value that can be read and changed, sent under `set`. */
	| 'value'
	/** Read only: shown, never sent. */
	| 'shown';

export type EditControl =
	| 'text'
	| 'number'
	| 'checkbox'
	| 'select'
	| 'multi_select'
	| 'radio'
	| 'date'
	| 'datetime'
	| 'date_range'
	| 'number_range'
	| 'tags'
	| 'lookup'
	| 'file'
	| 'textarea'
	| 'password'
	| 'object';

export type EditDraftValue = string | boolean | string[] | Record<string, string>;

export const DEFAULT_RATE_LIMIT_CONFIG: RateLimitConfigDto = {
	requestsPerSecond: 10,
	burstSize: 20,
	retryOnLimit: true,
	maxRetries: 3,
	maxWaitMs: 30000
};

export function rateLimitsEqual(
	a: RateLimitConfigDto | null | undefined,
	b: RateLimitConfigDto | null | undefined
): boolean {
	if (!a && !b) return true;
	if (!a || !b) return false;
	return (
		a.requestsPerSecond === b.requestsPerSecond &&
		a.burstSize === b.burstSize &&
		a.retryOnLimit === b.retryOnLimit &&
		a.maxRetries === b.maxRetries &&
		a.maxWaitMs === b.maxWaitMs
	);
}

/** Formats an ISO/RFC3339 timestamp for `<input type="datetime-local">` (`YYYY-MM-DDTHH:mm`). */
export function toDatetimeLocal(raw: string | null | undefined): string {
	const trimmed = raw?.trim();
	if (!trimmed) return '';
	if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/.test(trimmed)) return trimmed;
	const d = new Date(trimmed);
	if (Number.isNaN(d.getTime())) return '';
	const pad = (n: number) => String(n).padStart(2, '0');
	return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** Converts a `<input type="datetime-local">` / `<input type="date">` / ISO string to RFC 3339, or `undefined` when blank. */
export function toRfc3339(raw: string | null | undefined): string | undefined {
	const trimmed = raw?.trim();
	if (!trimmed) return undefined;
	const normalized = /^\d{4}-\d{2}-\d{2}$/.test(trimmed) ? `${trimmed}T00:00:00Z` : trimmed;
	const d = new Date(normalized);
	if (Number.isNaN(d.getTime())) return undefined;
	return d.toISOString();
}

export interface EditField {
	name: string;
	field: ConnectionFormField;
	kind: EditKind;
	control: EditControl;
	options: { value: string; label: string }[];
	/** Sealed in the browser before it is sent (the type's `sealedFields`). */
	sealed: boolean;
	/** Trimmed before it is sealed (the type's `trimmedFields`). */
	trimmed: boolean;
	/** A map whose entry values are individually sealed (e.g. MCP `extra_headers`). */
	secretMap?: boolean;
}

function optionsOf(f: ConnectionFormField): { value: string; label: string }[] {
	if (f.control?.options?.length)
		return f.control.options.map((o) => ({ value: primitiveStr(o.value), label: o.label }));
	return (f.enumValues ?? []).map((v) => ({ value: primitiveStr(v), label: primitiveStr(v) }));
}

function controlOf(
	field: ConnectionFormField,
	kind: EditKind,
	options: { value: string; label: string }[]
): EditControl {
	const declared = field.control?.kind;
	if (kind === 'secret') {
		return declared === 'secret_textarea' ? 'textarea' : 'password';
	}
	switch (declared) {
		case 'secret_textarea':
		case 'textarea':
			return 'textarea';
		case 'password':
			return 'password';
		case 'number':
			return 'number';
		case 'toggle':
			return 'checkbox';
		case 'select':
			return 'select';
		case 'multi_select':
			return 'multi_select';
		case 'radio':
			return 'radio';
		case 'date':
			return 'date';
		case 'datetime':
			return 'datetime';
		case 'date_range':
			return 'date_range';
		case 'number_range':
			return 'number_range';
		case 'tags':
			return 'tags';
		case 'key_value':
			return 'object';
		case 'lookup':
			return 'lookup';
		case 'file':
			return 'file';
		case 'text':
			return options.length ? 'select' : 'text';
		default:
			if (options.length) return 'select';
			if (field.type === 'boolean') return 'checkbox';
			if (field.type === 'object') return 'object';
			if (field.type === 'array') return 'textarea';
			if (field.type === 'number' || field.type === 'integer') return 'number';
			if (field.format === 'date') return 'date';
			if (field.format === 'datetime') return 'datetime';
			return 'text';
	}
}

/** The type's fields, in its order, each with how an edit treats it. */
export function editFields(type: ConnectionType): EditField[] {
	const all = Object.entries(type.formDefinition.fields ?? {}).sort(
		([, a], [, b]) => (a.order ?? Number.MAX_SAFE_INTEGER) - (b.order ?? Number.MAX_SAFE_INTEGER)
	);
	const sealed = new Set(type.sealedFields ?? all.filter(([, f]) => f.secret).map(([n]) => n));
	const trimmed = new Set(type.trimmedFields ?? []);
	return all.map(([name, field]) => {
		const kind: EditKind =
			sealed.has(name) || field.secret || field.access === 'write'
				? 'secret'
				: field.access === 'read'
					? 'shown'
					: 'value';
		const options = optionsOf(field);
		const control = controlOf(field, kind, options);
		const secretMap = type.integrationId === 'mcp' && name === 'extra_headers';
		return {
			name,
			field,
			kind,
			control,
			options,
			sealed: sealed.has(name),
			trimmed: trimmed.has(name),
			...(secretMap ? { secretMap: true } : {})
		};
	});
}

function asObjectMap(v: unknown): Record<string, string> {
	const out: Record<string, string> = {};
	if (!v || typeof v !== 'object' || Array.isArray(v)) return out;
	for (const [k, val] of Object.entries(v as Record<string, unknown>)) {
		if (k.trim()) out[k] = primitiveStr(val);
	}
	return out;
}

function normalizeObjectMap(v: unknown, trimValues: boolean): Record<string, string> {
	const out: Record<string, string> = {};
	if (!v || typeof v !== 'object' || Array.isArray(v)) return out;
	for (const [rawK, rawV] of Object.entries(v as Record<string, unknown>)) {
		const k = rawK.trim();
		if (!k) continue;
		const text = primitiveStr(rawV);
		out[k] = trimValues ? text.trim() : text;
	}
	return out;
}

function mapsEqual(a: Record<string, string>, b: Record<string, string>): boolean {
	const aKeys = Object.keys(a);
	const bKeys = Object.keys(b);
	if (aKeys.length !== bKeys.length) return false;
	return aKeys.every((k) => Object.prototype.hasOwnProperty.call(b, k) && a[k] === b[k]);
}

function isSecretMapField(f: EditField, integrationId?: string | null): boolean {
	return Boolean(f.secretMap || (integrationId === 'mcp' && f.name === 'extra_headers'));
}

/** A stored value as the form shows it: lists, ranges, yes/no as a boolean, maps as records. */
function draftOf(f: EditField, v: unknown): EditDraftValue {
	if (f.control === 'checkbox') return v === true;
	if (f.control === 'object') return normalizeObjectMap(v, false);
	if (f.control === 'multi_select' || f.control === 'tags') {
		if (Array.isArray(v)) return v.map(primitiveStr).filter(Boolean);
		const text = primitiveStr(v).trim();
		return text ? text.split(/\s*,\s*/).filter(Boolean) : [];
	}
	if (f.control === 'date_range' || f.control === 'number_range') {
		return Array.isArray(v) ? [primitiveStr(v[0]), primitiveStr(v[1])] : ['', ''];
	}
	if (f.control === 'datetime') {
		const raw = primitiveStr(v);
		return toDatetimeLocal(raw) || raw;
	}
	if (f.control === 'file' && v && typeof v === 'object' && !Array.isArray(v)) {
		return JSON.stringify(v, null, 2);
	}
	if (Array.isArray(v)) return v.map(primitiveStr).filter(Boolean).join('\n');
	return primitiveStr(v);
}

/** The form's starting values: what the connection holds now, for fields that are not secrets. */
export function initialValues(
	fields: EditField[],
	projection: ConnectionEditProjection
): Record<string, EditDraftValue> {
	const out: Record<string, EditDraftValue> = {};
	for (const f of fields) {
		if (f.kind === 'secret') continue;
		out[f.name] = draftOf(f, projection.values?.[f.name]);
	}
	return out;
}

/** A typed draft as the connection stores it: numbers as numbers, lists as lists. */
function typedOf(f: EditField, draft: EditDraftValue | undefined): unknown {
	if (f.control === 'checkbox') return draft === true;
	if (f.control === 'multi_select' || f.control === 'tags') {
		return Array.isArray(draft)
			? draft
					.map(primitiveStr)
					.map((s) => s.trim())
					.filter(Boolean)
			: [];
	}
	if (f.control === 'date_range') {
		const [a, b] = Array.isArray(draft)
			? [primitiveStr(draft[0]).trim(), primitiveStr(draft[1]).trim()]
			: ['', ''];
		return !a && !b ? [] : [a, b];
	}
	if (f.control === 'number_range') {
		const [a, b] = Array.isArray(draft)
			? [primitiveStr(draft[0]).trim(), primitiveStr(draft[1]).trim()]
			: ['', ''];
		if (!a && !b) return [];
		return [a, b].map((s) => {
			const n = Number(s);
			return s && !Number.isNaN(n) ? n : s;
		});
	}
	const raw = typeof draft === 'string' ? draft : '';
	if (f.control === 'file') {
		const t = raw.trim();
		if (f.field.type === 'file' && t.startsWith('{')) {
			try {
				const parsed: unknown = JSON.parse(t);
				if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) return parsed;
			} catch {
				// Fall through to trimmed string.
			}
		}
		return t;
	}
	if (f.field.type === 'array')
		return raw
			.split(/\r?\n/)
			.map((l) => l.trim())
			.filter(Boolean);
	if (f.field.type === 'boolean') return raw === 'true';
	if (f.field.type === 'number' || f.field.type === 'integer') {
		const t = raw.trim();
		const n = Number(t);
		return t && !Number.isNaN(n) ? n : t;
	}
	return raw.trim();
}

/** One line of a connection's settings as its page shows them: never a secret's value. */
export interface SettingLine {
	name: string;
	label: string;
	value: string;
	secret: boolean;
}

/**
 * What a connection is set to, for its page (SYN-981): the visible fields that are not secrets,
 * with their values (an option's label, Yes/No for a switch), then each secret as only whether
 * it is set. Empty values are left out.
 */
export function settingsOf(
	fields: EditField[],
	projection: ConnectionEditProjection,
	sections?: FormSection[]
): SettingLine[] {
	const values = initialValues(fields, projection);
	const out: SettingLine[] = [];
	for (const f of visibleFields(fields, values, sections)) {
		const label = f.field.label?.trim() || f.name;
		if (f.kind === 'secret') {
			const set = projection.secretState?.[f.name]?.configured === true;
			out.push({ name: f.name, label, value: set ? 'Set' : 'Not set', secret: true });
			continue;
		}
		const v = values[f.name];
		if (f.control === 'checkbox') {
			out.push({ name: f.name, label, value: v === true ? 'Yes' : 'No', secret: false });
			continue;
		}
		if (f.control === 'password') {
			const text = typeof v === 'string' ? v.trim() : '';
			if (!text) continue;
			out.push({ name: f.name, label, value: 'Set', secret: true });
			continue;
		}
		if (f.control === 'object') {
			const entries = Object.entries(asObjectMap(v)).filter(([k]) => k.trim().length > 0);
			if (!entries.length) continue;
			if (f.secretMap) {
				out.push({
					name: f.name,
					label,
					value: entries.map(([k]) => `${k.trim()}: Set`).join('\n'),
					secret: true
				});
			} else {
				out.push({
					name: f.name,
					label,
					value: entries.map(([k, val]) => `${k.trim()}: ${val}`).join('\n'),
					secret: false
				});
			}
			continue;
		}
		if (f.control === 'multi_select' || f.control === 'tags') {
			const items = Array.isArray(v) ? v.map(primitiveStr).filter(Boolean) : [];
			if (!items.length) continue;
			const labels = items.map((item) => f.options.find((o) => o.value === item)?.label ?? item);
			out.push({ name: f.name, label, value: labels.join(', '), secret: false });
			continue;
		}
		if (f.control === 'date_range' || f.control === 'number_range') {
			const [a, b] = Array.isArray(v)
				? [primitiveStr(v[0]).trim(), primitiveStr(v[1]).trim()]
				: ['', ''];
			if (!a && !b) continue;
			out.push({
				name: f.name,
				label,
				value: a && b ? `${a} – ${b}` : a || b,
				secret: false
			});
			continue;
		}
		const text = typeof v === 'string' ? v.trim() : '';
		if (!text) continue;
		const option = f.options.find((o) => o.value === text);
		out.push({
			name: f.name,
			label,
			value: option ? option.label : text.replace(/\n/g, ', '),
			secret: false
		});
	}
	return out;
}

function sectionLookup(sections: FormSection[] | undefined): Map<string, FormSection> {
	const map = new Map<string, FormSection>();
	for (const s of sections ?? []) map.set(s.id, s);
	return map;
}

export function visibleFields(
	fields: EditField[],
	values: Record<string, EditDraftValue>,
	sections?: FormSection[]
): EditField[] {
	const byId = sectionLookup(sections);
	return fields.filter((f) => {
		if (f.field.section) {
			const sec = byId.get(f.field.section);
			if (sec && !evalCondition(sec.conditions?.visible, values)) return false;
		}
		return evalCondition(f.field.conditions?.visible, values);
	});
}

export function isFieldEnabled(
	f: Pick<EditField, 'field'>,
	values: Record<string, unknown>,
	sections?: FormSection[]
): boolean {
	if (f.field.section && sections?.length) {
		const sec = sections.find((s) => s.id === f.field.section);
		if (sec && !evalCondition(sec.conditions?.enabled, values)) return false;
	}
	return evalCondition(f.field.conditions?.enabled, values);
}

export interface EditDraft {
	version: string;
	title: string;
	originalTitle: string;
	integrationId?: string | null;
	sections?: FormSection[];
	fields: EditField[];
	/** Values of the fields that are not secrets, as they were and as they are now. */
	original: Record<string, EditDraftValue>;
	values: Record<string, EditDraftValue>;
	/** New secrets, typed only for the ones being replaced. A blank one is left as it is. */
	secrets: Record<string, string>;
	/** Secrets cleared on purpose. Only clearable ones are sent. */
	clearing: string[];
	secretState: ConnectionEditProjection['secretState'];
	validUntil?: string;
	originalValidUntil?: string;
	rateLimitConfig?: RateLimitConfigDto | null;
	originalRateLimitConfig?: RateLimitConfigDto | null;
	spaceId?: string;
	originalSpaceId?: string;
	tags?: string[];
	originalTags?: string[];
}

export interface BuiltUpdate {
	/** The request for both the offer and the save. It never holds a secret's value. */
	request: UpdateConnectionRequest;
	/** The sealed secrets it enters, by field name. */
	toSeal: string[];
	/** Whether anything changes at all. */
	changes: boolean;
}

/** The update request: changed values under `set`, `$entered` markers under `write`. */
export function buildUpdate(d: EditDraft): BuiltUpdate {
	const set: Record<string, unknown> = {};
	const write: Record<string, unknown> = {};
	const clear: string[] = [];
	const toSeal: string[] = [];
	for (const f of visibleFields(d.fields, d.values, d.sections)) {
		if (f.kind === 'shown') continue;
		if (f.kind === 'value') {
			if (f.control === 'object') {
				if (isSecretMapField(f, d.integrationId)) {
					const origMap = normalizeObjectMap(d.original[f.name], false);
					const currRaw = normalizeObjectMap(d.values[f.name], false);
					const filteredCurr: Record<string, string> = {};
					for (const [k, v] of Object.entries(currRaw)) {
						if (!v.trim() && !(k in origMap)) continue;
						filteredCurr[k] = v;
					}
					const origKeys = Object.keys(origMap);
					const currKeys = Object.keys(filteredCurr);
					const keysDiffer =
						origKeys.length !== currKeys.length || currKeys.some((k) => !(k in origMap));
					const hasEntered = currKeys.some((k) => filteredCurr[k].trim() !== '');
					if (keysDiffer || hasEntered) {
						const nextMap: Record<string, unknown> = {};
						for (const [k, v] of Object.entries(filteredCurr)) {
							if (v.trim() !== '') {
								nextMap[k] = { $entered: true };
								toSeal.push(`${f.name}.${k}`);
							} else {
								nextMap[k] = '';
							}
						}
						set[f.name] = nextMap;
					}
				} else {
					const origMap = normalizeObjectMap(d.original[f.name], true);
					const currMap = normalizeObjectMap(d.values[f.name], true);
					if (!mapsEqual(origMap, currMap)) {
						set[f.name] = currMap;
					}
				}
				continue;
			}
			const now = typedOf(f, d.values[f.name]);
			if (JSON.stringify(now) !== JSON.stringify(typedOf(f, d.original[f.name]))) {
				set[f.name] = now;
			}
			continue;
		}
		if (d.clearing.includes(f.name)) {
			if (d.secretState[f.name]?.clearable) clear.push(f.name);
			continue;
		}
		// A blank secret means "leave it as it is", never "clear it".
		const typed = d.secrets[f.name] ?? '';
		if (!typed.trim()) continue;
		if (f.sealed) {
			write[f.name] = { $entered: true };
			toSeal.push(f.name);
		} else write[f.name] = f.trimmed ? typed.trim() : typed;
	}
	const request: UpdateConnectionRequest = { version: d.version };
	const title = d.title.trim();
	if (title && title !== d.originalTitle) request.title = title;
	const patch: NonNullable<UpdateConnectionRequest['connectionParameterPatch']> = {};
	if (Object.keys(set).length) patch.set = set;
	if (Object.keys(write).length) patch.write = write;
	if (clear.length) patch.clear = clear;
	if (Object.keys(patch).length) request.connectionParameterPatch = patch;
	if (d.validUntil !== undefined && d.validUntil.trim() !== (d.originalValidUntil ?? '').trim()) {
		const iso = toRfc3339(d.validUntil);
		if (iso) request.validUntil = iso;
	}
	if (d.rateLimitConfig && !rateLimitsEqual(d.rateLimitConfig, d.originalRateLimitConfig ?? null)) {
		request.rateLimitConfig = { ...d.rateLimitConfig };
	}
	if (d.spaceId !== undefined && d.spaceId !== (d.originalSpaceId ?? '')) {
		if (d.spaceId) request.spaceId = d.spaceId;
	}
	if (d.tags !== undefined) {
		const origTags = d.originalTags ?? [];
		const tagsChanged =
			d.tags.length !== origTags.length || d.tags.some((t) => !origTags.includes(t));
		if (tagsChanged) {
			request.tags = [...d.tags];
		}
	}
	return {
		request,
		toSeal,
		changes:
			request.title !== undefined ||
			request.connectionParameterPatch !== undefined ||
			request.rateLimitConfig !== undefined ||
			request.validUntil !== undefined ||
			request.spaceId !== undefined ||
			request.tags !== undefined
	};
}

/** Needed fields left empty: secrets that are not set and not being entered, and values. */
export function missingFields(d: EditDraft): string[] {
	const out: string[] = [];
	for (const f of visibleFields(d.fields, d.values, d.sections)) {
		if (!isFieldEnabled(f, d.values, d.sections)) continue;
		const needed =
			!!f.field.required ||
			(!!f.field.conditions?.required && evalCondition(f.field.conditions.required, d.values));
		if (!needed || f.kind === 'shown') continue;
		if (f.kind === 'secret') {
			const set = d.secretState[f.name]?.configured && !d.clearing.includes(f.name);
			if (!set && !(d.secrets[f.name] ?? '').trim()) out.push(f.name);
		} else if (f.control === 'object') {
			const map = normalizeObjectMap(d.values[f.name], false);
			if (isSecretMapField(f, d.integrationId)) {
				const origMap = normalizeObjectMap(d.original[f.name], false);
				if (!Object.entries(map).some(([k, v]) => v.trim() !== '' || k in origMap)) {
					out.push(f.name);
				}
			} else if (!Object.entries(map).some(([, v]) => v.trim() !== '')) {
				out.push(f.name);
			}
		} else if (f.control === 'multi_select' || f.control === 'tags') {
			const items = Array.isArray(d.values[f.name])
				? (d.values[f.name] as unknown[]).map(primitiveStr).filter((s) => s.trim().length > 0)
				: [];
			if (!items.length) out.push(f.name);
		} else if (f.control === 'date_range' || f.control === 'number_range') {
			const pair = Array.isArray(d.values[f.name]) ? (d.values[f.name] as unknown[]) : [];
			const a = primitiveStr(pair[0]).trim();
			const b = primitiveStr(pair[1]).trim();
			if (!a || !b) out.push(f.name);
		} else if (f.control !== 'checkbox' && !primitiveStr(d.values[f.name]).trim()) out.push(f.name);
	}
	return out;
}

// ---------------------------------------------------------------- saving

/** An offer that has stopped being taken, or will before the save gets there. */
export function stale(notAfter: number | null | undefined, now: number): boolean {
	return typeof notAfter === 'number' && notAfter * 1000 <= now + 5000;
}

export function expiredOfferError(e: unknown): boolean {
	return (
		e instanceof ApiRequestError &&
		((e.status === 409 && e.code === 'OFFER_STALE') ||
			((e.status === 400 || e.status === 410 || e.status === 422) &&
				/offer|expired|not.?after/i.test(`${e.code} ${e.message}`)))
	);
}

export interface SaveDeps {
	now?: () => number;
	seal?: (offer: SealOffer, secrets: Record<string, string>) => Promise<Record<string, unknown>>;
}

/**
 * Saves the update: offer, seal, save, in that order. `secret(name)` gives a secret's typed
 * value only when it is sealed. An offer is asked for at save time, and asked for again if it
 * has expired, so a form left open a while still saves.
 */
export async function saveUpdate(
	connectionId: string,
	built: BuiltUpdate,
	secret: (name: string) => string,
	deps: SaveDeps = {}
): Promise<ConnectionDetail> {
	const now = deps.now ?? Date.now;
	const seal = deps.seal ?? sealSecrets;
	if (!built.toSeal.length)
		return (await core.updateConnection(connectionId, built.request)).connection;
	for (let attempt = 0; ; attempt++) {
		let offer = await core.connectionUpdateOffer(connectionId, built.request);
		if (stale(offer.notAfter, now()))
			offer = await core.connectionUpdateOffer(connectionId, built.request);
		if (!offer.offer) throw new Error('The server did not offer a way to seal the new key.');
		const plain = Object.fromEntries(built.toSeal.map((n) => [offer.fields?.[n] ?? n, secret(n)]));
		const sealedSecrets = await seal(offer.offer, plain);
		try {
			return (await core.updateConnection(connectionId, { ...built.request, sealedSecrets }))
				.connection;
		} catch (e) {
			if (attempt === 0 && expiredOfferError(e)) continue;
			throw e;
		}
	}
}

// ---------------------------------------------------------------- errors

/** Someone saved the connection after it was opened: the version no longer matches. */
export function isConflict(e: unknown): boolean {
	return e instanceof ApiRequestError && e.status === 409 && e.code === 'version_conflict';
}

/** The field a validation message names, by its name or its label. */
export function fieldOfError(message: string, fields: EditField[]): string | null {
	const m = message.toLowerCase();
	const words = (s: string) =>
		new RegExp(`(^|[^a-z0-9_])${s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}($|[^a-z0-9_])`, 'i');
	for (const f of fields) if (words(f.name.toLowerCase()).test(m)) return f.name;
	for (const f of fields)
		if (f.field.label && words(f.field.label.toLowerCase()).test(m)) return f.name;
	return null;
}
