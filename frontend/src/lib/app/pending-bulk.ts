import { ApiRequestError, core } from '#lib/api/client.js';
import type { AnswerManyRequest } from '#lib/api/types.js';
import { notify } from './notices.svelte.js';
import { session } from './session.svelte.js';

export const PENDING_BULK_STORAGE_KEY = 'runtara.pendingBulkAnswers';
const MAX_AGE_MS = 3_600_000;

export interface PendingBulkEntry {
	tenant: string | null;
	label: string;
	req: AnswerManyRequest;
	savedAt: number;
}

function isValidEntry(e: unknown): e is PendingBulkEntry {
	if (!e || typeof e !== 'object') return false;
	const rec = e as Record<string, unknown>;
	if (
		typeof rec.savedAt !== 'number' ||
		!Number.isFinite(rec.savedAt) ||
		typeof rec.label !== 'string' ||
		(rec.tenant !== null && typeof rec.tenant !== 'string' && rec.tenant !== undefined)
	) {
		return false;
	}
	const req = rec.req;
	if (!req || typeof req !== 'object') return false;
	const r = req as Record<string, unknown>;
	return (
		typeof r.operationId === 'string' &&
		r.operationId.length > 0 &&
		Array.isArray(r.answers) &&
		r.answers.every((a) =>
			Boolean(
				a &&
				typeof a === 'object' &&
				typeof (a as Record<string, unknown>).decisionId === 'string' &&
				((a as Record<string, unknown>).decisionId as string).length > 0
			)
		)
	);
}

function readEntries(): PendingBulkEntry[] {
	if (typeof sessionStorage === 'undefined') return [];
	try {
		const raw = sessionStorage.getItem(PENDING_BULK_STORAGE_KEY);
		if (!raw) return [];
		const parsed: unknown = JSON.parse(raw);
		return Array.isArray(parsed) ? parsed.filter(isValidEntry) : [];
	} catch {
		return [];
	}
}

function writeEntries(entries: PendingBulkEntry[]): void {
	if (typeof sessionStorage === 'undefined') return;
	try {
		if (entries.length === 0) {
			sessionStorage.removeItem(PENDING_BULK_STORAGE_KEY);
		} else {
			sessionStorage.setItem(PENDING_BULK_STORAGE_KEY, JSON.stringify(entries));
		}
	} catch {
		/* ignore storage unavailability */
	}
}

export function savePendingBulk(req: AnswerManyRequest, label: string): void {
	const entries = readEntries().filter((e) => e.req.operationId !== req.operationId);
	entries.push({
		tenant: session.tenant ?? null,
		label,
		req,
		savedAt: Date.now()
	});
	writeEntries(entries);
}

export function removePendingBulk(operationId: string): void {
	const entries = readEntries();
	if (entries.length === 0) return;
	const next = entries.filter((e) => e.req.operationId !== operationId);
	if (next.length !== entries.length) writeEntries(next);
}

export function clearPendingBulk(): void {
	if (typeof sessionStorage === 'undefined') return;
	try {
		sessionStorage.removeItem(PENDING_BULK_STORAGE_KEY);
	} catch {
		/* ignore storage unavailability */
	}
}

export async function replayPendingBulkAnswers(): Promise<void> {
	const entries = readEntries();
	if (entries.length === 0) return;

	const now = Date.now();
	const fresh = entries.filter(
		(e) => typeof e?.savedAt === 'number' && now - e.savedAt < MAX_AGE_MS && e.req?.operationId
	);
	if (fresh.length !== entries.length) writeEntries(fresh);
	if (fresh.length === 0) return;

	const currentTenant = session.tenant ?? null;
	const mine = fresh.filter((e) => (e.tenant ?? null) === currentTenant);
	for (const entry of mine) {
		if (session.phase === 'maintenance') return;
		try {
			const res = await core.answerMany(entry.req);
			removePendingBulk(entry.req.operationId);
			if (res.data.invalid.length > 0) {
				const count = res.data.invalid.length;
				notify({
					tone: 'error',
					title: 'Some queued answers could not be sent',
					text: `${count} ${count === 1 ? 'run' : 'runs'} could not accept "${entry.label}".`
				});
			}
		} catch (err) {
			if (err instanceof ApiRequestError && (err.status === 503 || err.status === 0)) {
				return;
			}
			removePendingBulk(entry.req.operationId);
			notify({
				tone: 'error',
				title: 'Queued answers could not be sent',
				text: err instanceof ApiRequestError ? err.message : `Could not send "${entry.label}".`
			});
		}
	}
}
