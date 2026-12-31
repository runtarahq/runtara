<script lang="ts">
	import { beforeNavigate, goto } from '$app/navigation';
	import { page } from '$app/state';
	import { answerWords } from '#lib/domain/decision-words.js';
	import {
		nothingWaiting,
		waitsOn,
		whoseFrom,
		whoseHeading,
		whoseQuery,
		whoseTopic,
		type Whose
	} from './whose';
	import { onDestroy, untrack } from 'svelte';
	import { ApiRequestError, authHeaders, core, url } from '#lib/api/client.js';
	import type { AnswerManyRequest, Decision, DecisionQuestion, Id } from '#lib/api/types.js';
	import { tidyDecision } from '#lib/domain/decision-words.js';
	import { personName } from '#lib/app/people.svelte.js';
	import { app } from '#lib/app/app.svelte.js';
	import { removePendingBulk, savePendingBulk } from '#lib/app/pending-bulk.js';
	import { can } from '#lib/app/session.svelte.js';
	import { tryParseBlobRefString } from '#lib/domain/blob-ref.js';
	import {
		buildFactFilterChips,
		editQuestionHref,
		emitWaitingOptimistic,
		emitWaitingOptimisticSettled,
		maskQuestionTemplate,
		shortAge,
		type FactFilterChip
	} from '#lib/domain/decisions.js';
	import { plural } from '#lib/domain/format.js';
	import { topics } from '#lib/domain/topics.js';
	import { minCursor, REFETCH } from '#lib/live/resource.js';
	import { useLive } from '#lib/live/use-live.svelte.js';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';

	let { questionKey }: { questionKey: string } = $props();

	interface DetailData {
		questionKey: string;
		question: DecisionQuestion | null;
		items: Decision[];
		unfilteredItems: Decision[];
		counts: { me: number; team: number; all?: number };
	}

	interface ResolvedRow {
		decision: Decision;
		pending: boolean;
		conflict: boolean;
	}

	interface PendingBatch {
		operationId: string;
		answerLabel: string;
		answerValue: unknown;
		rows: Decision[];
		note: string;
		who: Whose;
		status: 'waiting' | 'flushing' | 'done';
		timerId: ReturnType<typeof setTimeout>;
		cachedHeaders: Record<string, string>;
	}

	interface FlushedBanner {
		strong: string;
		text: string;
	}

	const who = $derived<Whose>(whoseFrom(page.url.searchParams));
	const sort = $derived(page.url.searchParams.get('sort') ?? 'asked');
	const filters = $derived.by(() => {
		const f: Record<string, string> = {};
		for (const [k, v] of page.url.searchParams) {
			if (k.startsWith('f.') && v.trim() !== '') f[k] = v;
		}
		return f;
	});
	const hasFilters = $derived(Object.keys(filters).length > 0);
	const canExecute = $derived(can('workflow:execute'));

	const live = useLive<DetailData>(() => {
		const w = who;
		const key = questionKey;
		const currentFilters = filters;
		const currentSort = sort;
		const filtered = Object.keys(currentFilters).length > 0;
		return {
			topics: [topics.decisions(whoseTopic(w)), topics.waitingCount()],
			load: async () => {
				const [qRes, dRes, allRes] = await Promise.all([
					core.decisionQuestions(w),
					core.decisions(w, 'open', {
						question: key,
						filters: currentFilters,
						sort: currentSort
					}),
					filtered ? core.decisions(w, 'open', { question: key }) : Promise.resolve(null)
				]);
				const question = qRes.data.items.find((x) => x.key === key) ?? null;
				return {
					data: {
						questionKey: key,
						question,
						items: dRes.data.items,
						unfilteredItems: allRes ? allRes.data.items : dRes.data.items,
						counts: dRes.data.counts
					},
					cursor: minCursor(dRes.cursor, qRes.cursor, allRes?.cursor)
				};
			},
			apply: (d, e) => {
				if (e.type === 'waiting.count') {
					if (w === 'all') return REFETCH;
					return { ...d, counts: { ...d.counts, ...e.data } };
				}
				if (e.type === 'decision.created') {
					if (e.data.decision.questionKey === key) return REFETCH;
					return d;
				}
				// A closed decision can no longer be answered: it leaves the list, with no answer to show.
				if (e.type === 'decision.closed') {
					const closed = e.data.decision;
					if (closed.questionKey !== key) return d;
					const wasTracked =
						d.unfilteredItems.some((x) => x.id === closed.id) ||
						d.items.some((x) => x.id === closed.id);
					if (!wasTracked) return d;
					selectedIds = selectedIds.filter((id) => id !== closed.id);
					return {
						...d,
						items: d.items.filter((x) => x.id !== closed.id),
						unfilteredItems: d.unfilteredItems.filter((x) => x.id !== closed.id),
						question: d.question
							? { ...d.question, open: Math.max(0, d.question.open - 1) }
							: d.question
					};
				}
				if (e.type === 'decision.answered') {
					const ans = tidyDecision(e.data.decision);
					if (ans.questionKey !== key) return d;
					const wasTracked =
						d.unfilteredItems.some((x) => x.id === ans.id) || d.items.some((x) => x.id === ans.id);
					const existingResolved = resolvedRows[ans.id];
					if (existingResolved?.pending) {
						externalConflicts[ans.id] = ans;
					} else if (!existingResolved) {
						resolvedRows[ans.id] = {
							decision: ans,
							pending: false,
							conflict: !selfAnsweredIds[ans.id]
						};
					}
					selectedIds = selectedIds.filter((id) => id !== ans.id);
					return {
						...d,
						items: d.items.filter((x) => x.id !== ans.id),
						unfilteredItems: d.unfilteredItems.filter((x) => x.id !== ans.id),
						question:
							d.question && wasTracked
								? { ...d.question, open: Math.max(0, d.question.open - 1) }
								: d.question
					};
				}
				return d;
			}
		};
	});

	let lastQuestionMeta = $state<DecisionQuestion | null>(null);
	let rowOrder = $state<Id[]>([]);
	let resolvedRows = $state<Record<Id, ResolvedRow>>({});
	let externalConflicts = $state<Record<Id, Decision>>({});
	let selectedIds = $state<Id[]>([]);
	let busyRows = $state<Record<Id, boolean>>({});
	let error = $state<string | null>(null);
	let bulkConfirm = $state<{
		answer: { value: unknown; label: string; effect: string | null };
		rows: Decision[];
	} | null>(null);
	let bulkNote = $state('');
	let confirmingBulk = $state(false);
	let pendingBatch = $state<PendingBatch | null>(null);
	let flushedBanner = $state<FlushedBanner | null>(null);
	let headerCheckboxEl = $state<HTMLInputElement | null>(null);
	const selfAnsweredIds: Record<Id, boolean> = {};
	let activeKey: string | null = null;
	let keyEpoch = 0;
	let activeFlushPromise: Promise<'ok' | 'invalid' | 'error' | 'unavailable'> | null = null;
	let bypassBeforeNavigate = false;

	const MAX_BATCH_DECISIONS = 200;

	type BatchInvalidItem = { decisionId: Id; code: string; reason?: string | null };

	function buildChunkRequests(batch: PendingBatch): { rows: Decision[]; req: AnswerManyRequest }[] {
		const chunks: Decision[][] = [];
		for (let i = 0; i < batch.rows.length; i += MAX_BATCH_DECISIONS) {
			chunks.push(batch.rows.slice(i, i + MAX_BATCH_DECISIONS));
		}
		if (chunks.length === 0) return [];
		const note = batch.note.trim() || undefined;
		return chunks.map((rows, idx) => ({
			rows,
			req: {
				operationId: chunks.length > 1 ? `${batch.operationId}:${idx}` : batch.operationId,
				answers: rows.map((r) => ({ decisionId: r.id, value: batch.answerValue })),
				note
			}
		}));
	}

	function flushDetachedBatch(batch: PendingBatch) {
		if (batch.status !== 'waiting') return;
		batch.status = 'flushing';
		clearTimeout(batch.timerId);
		const chunks = buildChunkRequests(batch);
		emitWaitingOptimisticSettled();
		void (async () => {
			let idx = 0;
			try {
				for (; idx < chunks.length; idx++) {
					const chunk = chunks[idx];
					await core.answerMany(chunk.req);
					removePendingBulk(chunk.req.operationId);
				}
			} catch (e) {
				const isUnavailable = e instanceof ApiRequestError && (e.status === 503 || e.status === 0);
				if (!isUnavailable) {
					for (let j = idx; j < chunks.length; j++) {
						removePendingBulk(chunks[j].req.operationId);
					}
				}
			}
		})();
	}

	$effect.pre(() => {
		const key = questionKey;
		if (activeKey === null) {
			activeKey = key;
			return;
		}
		if (activeKey !== key) {
			activeKey = key;
			keyEpoch += 1;
			activeFlushPromise = null;
			const oldBatch = untrack(() => pendingBatch);
			if (oldBatch?.status === 'waiting') {
				flushDetachedBatch(oldBatch);
			}
			lastQuestionMeta = null;
			rowOrder = [];
			resolvedRows = {};
			externalConflicts = {};
			selectedIds = [];
			busyRows = {};
			error = null;
			bulkConfirm = null;
			bulkNote = '';
			confirmingBulk = false;
			pendingBatch = null;
			flushedBanner = null;
			for (const k of Object.keys(selfAnsweredIds)) delete selfAnsweredIds[k];
		}
	});

	const currentData = $derived(live.data?.questionKey === questionKey ? live.data : null);

	$effect(() => {
		const data = currentData;
		if (!data) return;
		if (data.question) {
			lastQuestionMeta = data.question;
		} else {
			const prev = untrack(() => lastQuestionMeta);
			if (prev && prev.open !== data.unfilteredItems.length) {
				lastQuestionMeta = { ...prev, open: data.unfilteredItems.length };
			}
		}
	});

	$effect(() => {
		const items = currentData?.items;
		if (!items) return;
		const prev = untrack(() => rowOrder);
		const resolved = untrack(() => resolvedRows);
		const busy = untrack(() => busyRows);
		const itemIds: Record<Id, boolean> = {};
		for (const d of items) itemIds[d.id] = true;
		let openIdx = 0;
		const nextOrder: Id[] = [];
		const seen: Record<Id, boolean> = {};
		// Preserve previously seen rows that were resolved in-session at their original indices.
		for (const id of prev) {
			if (!itemIds[id] && (resolved[id] || busy[id])) {
				if (!seen[id]) {
					seen[id] = true;
					nextOrder.push(id);
				}
			} else if (itemIds[id] && openIdx < items.length) {
				const nextOpen = items[openIdx++].id;
				if (!seen[nextOpen]) {
					seen[nextOpen] = true;
					nextOrder.push(nextOpen);
				}
			}
		}
		while (openIdx < items.length) {
			const nextOpen = items[openIdx++].id;
			if (!seen[nextOpen]) {
				seen[nextOpen] = true;
				nextOrder.push(nextOpen);
			}
		}
		rowOrder = nextOrder;
	});

	const q = $derived(currentData?.question ?? lastQuestionMeta);

	$effect(() => {
		setPage({
			plain: [
				{ label: whoseHeading(who), href: `/waiting${whoseQuery(who)}` },
				{ label: 'By question', href: `/waiting/questions${whoseQuery(who)}` },
				{ label: q ? maskQuestionTemplate(q.question) : 'Question' }
			]
		});
	});

	const displayRows = $derived.by(() => {
		const items = currentData?.items ?? [];
		const byId = new Map<Id, Decision>(items.map((d) => [d.id, d]));
		const out: Decision[] = [];
		const seen: Record<Id, boolean> = {};
		for (const id of rowOrder) {
			const resolved = resolvedRows[id]?.decision;
			const open = byId.get(id);
			const row = resolved ?? open;
			if (row && !seen[id]) {
				seen[id] = true;
				out.push(row);
			}
		}
		for (const d of items) {
			if (!seen[d.id]) {
				seen[d.id] = true;
				out.push(resolvedRows[d.id]?.decision ?? d);
			}
		}
		return out;
	});

	const selectableRows = $derived(
		displayRows.filter((d) => !resolvedRows[d.id] && d.status === 'open' && d.bulk)
	);
	const selectedRows = $derived(selectableRows.filter((d) => selectedIds.includes(d.id)));
	const allSelected = $derived(
		selectableRows.length > 0 && selectedRows.length === selectableRows.length
	);
	const someSelected = $derived(selectedRows.length > 0 && !allSelected);

	$effect(() => {
		if (headerCheckboxEl) headerCheckboxEl.indeterminate = someSelected;
	});

	const baseOpenCount = $derived(
		currentData
			? (currentData.question?.open ?? currentData.unfilteredItems.length)
			: (lastQuestionMeta?.open ?? 0)
	);
	const pendingCount = $derived(
		Object.entries(resolvedRows).filter(([id, r]) => r.pending && !externalConflicts[id]).length
	);
	const optimisticOpenCount = $derived(Math.max(0, baseOpenCount - pendingCount));

	const filterChips = $derived.by((): FactFilterChip[] => {
		if (!q) return [];
		const chips = buildFactFilterChips(q.facts, currentData?.unfilteredItems ?? []);
		const seen: Record<string, boolean> = {};
		for (const c of chips) seen[c.id] = true;
		for (const [k, v] of Object.entries(filters)) {
			const id = `${k}=${v}`;
			if (!seen[id]) {
				seen[id] = true;
				const factKey = k.startsWith('f.') ? (k.endsWith('.max') ? k.slice(2, -4) : k.slice(2)) : k;
				const factLabel = q.facts.find((f) => f.key === factKey)?.label ?? factKey;
				const label = k.endsWith('.max') ? `${factLabel} up to ${v}` : `${factLabel}: ${v}`;
				chips.push({
					id,
					label,
					param: k,
					value: v
				});
			}
		}
		return chips;
	});

	const backHref = $derived(`/waiting/questions${whoseQuery(who)}`);
	const oneByOneHref = (id: Id) =>
		`/waiting${whoseQuery(who) || '?'}${whoseQuery(who) ? '&' : ''}d=${encodeURIComponent(id)}`;

	function firstFactValue(d: Decision): string {
		const first = d.facts[0]?.value;
		if (first) return first;
		const key = q?.facts[0]?.key;
		if (key && d.factValues[key] != null) return String(d.factValues[key]);
		return d.runId;
	}

	function factCellValue(d: Decision, fact: { key: string; label: string }): string {
		const formatted = d.facts.find((f) => f.label === fact.label)?.value;
		const raw =
			formatted !== undefined && formatted !== ''
				? formatted
				: d.factValues[fact.key] !== undefined &&
					  d.factValues[fact.key] !== null &&
					  d.factValues[fact.key] !== ''
					? String(d.factValues[fact.key])
					: '';
		if (!raw) return '—';
		const blobFact = tryParseBlobRefString(raw);
		return blobFact ? blobFact.filename || blobFact.$runtaraBlob : raw;
	}

	function toggleFilter(chip: FactFilterChip) {
		const u = new URL(page.url.href);
		if (u.searchParams.get(chip.param) === chip.value) {
			u.searchParams.delete(chip.param);
		} else {
			u.searchParams.set(chip.param, chip.value);
		}
		selectedIds = [];
		void goto(u, { replace: true, reset: false });
	}

	function toggleSort(target: string) {
		const u = new URL(page.url.href);
		if (target === 'asked') {
			if (sort === 'asked') u.searchParams.set('sort', '-asked');
			else u.searchParams.delete('sort');
		} else {
			const asc = `f.${target}`;
			const desc = `-f.${target}`;
			if (sort === asc) u.searchParams.set('sort', desc);
			else if (sort === desc) u.searchParams.delete('sort');
			else u.searchParams.set('sort', asc);
		}
		void goto(u, { replace: true, reset: false });
	}

	function toggleAll() {
		selectedIds = allSelected ? [] : selectableRows.map((d) => d.id);
	}

	function toggleRow(id: Id) {
		selectedIds = selectedIds.includes(id)
			? selectedIds.filter((x) => x !== id)
			: [...selectedIds, id];
	}

	async function answerRow(
		d: Decision,
		opt: { value: unknown; label: string; effect: string | null }
	) {
		if (!canExecute || d.answer.kind !== 'choice' || busyRows[d.id]) return;
		const reqKey = questionKey;
		const reqEpoch = keyEpoch;
		busyRows[d.id] = true;
		error = null;
		selfAnsweredIds[d.id] = true;
		try {
			const res = await core.answer(d, { [d.answer.field]: opt.value });
			if (questionKey !== reqKey || keyEpoch !== reqEpoch) return;
			resolvedRows[d.id] = { decision: res.data.decision, pending: false, conflict: false };
			selectedIds = selectedIds.filter((x) => x !== d.id);
			if (live.data && live.data.questionKey === reqKey) {
				const wasTracked =
					live.data.unfilteredItems.some((x) => x.id === d.id) ||
					live.data.items.some((x) => x.id === d.id);
				live.data.items = live.data.items.filter((x) => x.id !== d.id);
				live.data.unfilteredItems = live.data.unfilteredItems.filter((x) => x.id !== d.id);
				if (wasTracked) {
					live.data.counts = {
						...live.data.counts,
						[who]: Math.max(0, (live.data.counts[who] ?? 0) - 1)
					};
					if (live.data.question) {
						live.data.question = {
							...live.data.question,
							open: Math.max(0, live.data.question.open - 1)
						};
					}
				}
			}
		} catch (e) {
			if (questionKey !== reqKey || keyEpoch !== reqEpoch) return;
			if (e instanceof ApiRequestError && e.code === 'INPUT_ALREADY_ANSWERED') {
				error = 'Someone answered this already.';
				const latest = (await core.decision(d.id)).data;
				if (questionKey !== reqKey || keyEpoch !== reqEpoch) return;
				resolvedRows[d.id] = { decision: latest, pending: false, conflict: true };
				selectedIds = selectedIds.filter((x) => x !== d.id);
				if (live.data && live.data.questionKey === reqKey) {
					const wasTracked =
						live.data.unfilteredItems.some((x) => x.id === d.id) ||
						live.data.items.some((x) => x.id === d.id);
					live.data.items = live.data.items.filter((x) => x.id !== d.id);
					live.data.unfilteredItems = live.data.unfilteredItems.filter((x) => x.id !== d.id);
					if (wasTracked && live.data.question) {
						live.data.question = {
							...live.data.question,
							open: Math.max(0, live.data.question.open - 1)
						};
					}
				}
			} else {
				delete selfAnsweredIds[d.id];
				error = e instanceof ApiRequestError ? e.message : 'The answer could not be sent.';
			}
		} finally {
			if (questionKey === reqKey && keyEpoch === reqEpoch) busyRows[d.id] = false;
		}
	}

	function rowSupportsAnswer(d: Decision, value: unknown): boolean {
		return d.answer.kind === 'choice' && d.answer.options.some((o) => o.value === value);
	}

	function openBulkConfirm(answer: { value: unknown; label: string; effect: string | null }) {
		if (!selectedRows.length || !selectedRows.every((r) => rowSupportsAnswer(r, answer.value))) {
			return;
		}
		bulkConfirm = { answer, rows: [...selectedRows] };
		bulkNote = '';
	}

	async function flushPendingBatch(): Promise<'ok' | 'invalid' | 'error' | 'unavailable'> {
		if (activeFlushPromise) return activeFlushPromise;
		const batch = pendingBatch;
		if (!batch || batch.status !== 'waiting') return 'ok';
		const reqKey = questionKey;
		const reqEpoch = keyEpoch;
		batch.status = 'flushing';
		clearTimeout(batch.timerId);

		const chunks = buildChunkRequests(batch);

		let run!: Promise<'ok' | 'invalid' | 'error' | 'unavailable'>;
		run = (async (): Promise<'ok' | 'invalid' | 'error' | 'unavailable'> => {
			const completedRowIds: Record<Id, true> = {};
			const answered: Decision[] = [];
			const alreadyAnswered: Decision[] = [];
			const invalid: BatchInvalidItem[] = [];
			let chunkIdx = 0;

			try {
				for (; chunkIdx < chunks.length; chunkIdx++) {
					const chunk = chunks[chunkIdx];
					const res = await core.answerMany(chunk.req);
					removePendingBulk(chunk.req.operationId);
					for (const r of chunk.rows) completedRowIds[r.id] = true;
					answered.push(...res.data.answered);
					alreadyAnswered.push(...res.data.alreadyAnswered);
					const chunkInvalid = res.data.invalid as BatchInvalidItem[];
					invalid.push(...chunkInvalid);

					if (questionKey === reqKey && keyEpoch === reqEpoch) {
						for (const r of chunk.rows) {
							delete externalConflicts[r.id];
						}
						for (const d of res.data.answered) {
							resolvedRows[d.id] = { decision: d, pending: false, conflict: false };
						}
						for (const d of res.data.alreadyAnswered) {
							resolvedRows[d.id] = { decision: d, pending: false, conflict: true };
						}
						for (const inv of chunkInvalid) {
							delete resolvedRows[inv.decisionId];
							delete selfAnsweredIds[inv.decisionId];
						}
					}
				}

				emitWaitingOptimisticSettled();
				if (questionKey !== reqKey || keyEpoch !== reqEpoch) {
					return invalid.length > 0 ? 'invalid' : 'ok';
				}
				if (pendingBatch === batch) pendingBatch = null;
				const n = answered.length;
				const alreadyCount = alreadyAnswered.length;
				const invalidCount = invalid.length;

				if (invalidCount > 0) {
					const describeInvalid = (inv: BatchInvalidItem) => {
						const row = batch.rows.find((r) => r.id === inv.decisionId);
						const name = row ? firstFactValue(row) : inv.decisionId;
						const reason =
							inv.reason?.trim() ||
							(inv.code === 'duplicate_decision_id' ? 'duplicate decision ID' : '');
						return reason ? `${name} (${reason})` : name;
					};
					const invalidNames = invalid.map(describeInvalid);
					if (invalid.every((inv) => inv.code === 'NOT_ALLOWED')) {
						error = `You are not allowed to answer ${invalidNames.join(', ')}.`;
					} else if (invalid.every((inv) => inv.code === 'duplicate_decision_id')) {
						error = `Duplicate decision in batch for ${invalidNames.join(', ')}.`;
					} else {
						error = `"${batch.answerLabel}" is not valid for ${invalidNames.join(', ')}.`;
					}
				}

				if (alreadyCount > 0) {
					const names = alreadyAnswered.map((d) => firstFactValue(d));
					const verb = alreadyCount === 1 ? 'was' : 'were';
					flushedBanner = {
						strong: n > 0 ? `${batch.answerLabel} for ${plural(n, 'run')}.` : 'Already answered.',
						text: `${names.join(', ')} ${verb} already answered.`
					};
				} else if (n > 0) {
					flushedBanner = {
						strong: `${batch.answerLabel} for ${plural(n, 'run')}.`,
						text: `The ${n === 1 ? 'run' : 'runs'} carried on from where ${n === 1 ? 'it was' : 'they were'} waiting.`
					};
				} else {
					flushedBanner = null;
					if (invalidCount === 0) {
						error = 'No runs were answered.';
					}
				}
				void live.refresh();
				return invalidCount > 0 ? 'invalid' : 'ok';
			} catch (e) {
				const isUnavailable = e instanceof ApiRequestError && (e.status === 503 || e.status === 0);
				const completedCount = Object.keys(completedRowIds).length;
				if (!isUnavailable) {
					for (let j = chunkIdx; j < chunks.length; j++) {
						removePendingBulk(chunks[j].req.operationId);
					}
				}
				emitWaitingOptimisticSettled();
				if (questionKey !== reqKey || keyEpoch !== reqEpoch) {
					return isUnavailable ? 'unavailable' : 'error';
				}
				for (const r of batch.rows) {
					if (completedRowIds[r.id]) continue;
					const ext = externalConflicts[r.id];
					if (ext) {
						resolvedRows[r.id] = { decision: ext, pending: false, conflict: true };
						delete externalConflicts[r.id];
					} else {
						delete resolvedRows[r.id];
					}
					delete selfAnsweredIds[r.id];
				}
				if (pendingBatch === batch) pendingBatch = null;
				const msg = e instanceof ApiRequestError ? e.message : 'The answers could not be sent.';
				error =
					answered.length > 0 ? `${msg} (${plural(answered.length, 'run')} already sent.)` : msg;
				if (completedCount > 0) void live.refresh();
				return isUnavailable ? 'unavailable' : 'error';
			} finally {
				if (activeFlushPromise === run) activeFlushPromise = null;
			}
		})();

		activeFlushPromise = run;
		return run;
	}

	async function confirmBulk() {
		const pending = bulkConfirm;
		if (!pending || confirmingBulk) return;
		const reqKey = questionKey;
		const reqEpoch = keyEpoch;
		confirmingBulk = true;
		const { answer, rows } = pending;
		const note = bulkNote;
		bulkConfirm = null;
		bulkNote = '';
		error = null;
		try {
			if (pendingBatch?.status === 'waiting' || activeFlushPromise !== null) {
				await flushPendingBatch();
			}
			if (questionKey !== reqKey || keyEpoch !== reqEpoch) return;

			const remainingRows = rows.filter(
				(r) =>
					!resolvedRows[r.id] &&
					!busyRows[r.id] &&
					(!currentData || currentData.items.some((it) => it.id === r.id && it.status === 'open'))
			);
			selectedIds = selectedIds.filter((id) => !rows.some((r) => r.id === id));
			if (remainingRows.length === 0) return;

			flushedBanner = null;

			const nowIso = new Date().toISOString();
			for (const r of remainingRows) {
				selfAnsweredIds[r.id] = true;
				resolvedRows[r.id] = {
					decision: {
						...r,
						status: 'answered',
						answered: {
							value: answer.value,
							label: answer.label,
							note: note.trim() || null,
							by: app.workspace?.me.id ?? 'me',
							at: nowIso
						}
					},
					pending: true,
					conflict: false
				};
			}

			const batch: PendingBatch = {
				operationId: crypto.randomUUID(),
				answerLabel: answer.label,
				answerValue: answer.value,
				rows: remainingRows,
				note,
				who,
				status: 'waiting',
				timerId: setTimeout(() => void flushPendingBatch(), 5000),
				cachedHeaders: {}
			};
			pendingBatch = batch;
			for (const chunk of buildChunkRequests(batch)) {
				savePendingBulk(chunk.req, batch.answerLabel);
			}
			void authHeaders()
				.then((h) => {
					batch.cachedHeaders = h;
				})
				.catch(() => {});

			emitWaitingOptimistic(
				who === 'me' ? -remainingRows.length : 0,
				who === 'team' ? -remainingRows.length : 0
			);
		} finally {
			if (questionKey === reqKey && keyEpoch === reqEpoch) confirmingBulk = false;
		}
	}

	function undoBatch() {
		const batch = pendingBatch;
		if (!batch || batch.status !== 'waiting') return;
		clearTimeout(batch.timerId);
		for (const chunk of buildChunkRequests(batch)) {
			removePendingBulk(chunk.req.operationId);
		}
		for (const r of batch.rows) {
			const ext = externalConflicts[r.id];
			if (ext) {
				resolvedRows[r.id] = { decision: ext, pending: false, conflict: true };
				delete externalConflicts[r.id];
			} else {
				delete resolvedRows[r.id];
			}
			delete selfAnsweredIds[r.id];
		}
		pendingBatch = null;
		emitWaitingOptimistic(0, 0);
	}

	function flushOnUnload() {
		const batch = pendingBatch;
		if (!batch || batch.status !== 'waiting') return;
		batch.status = 'flushing';
		clearTimeout(batch.timerId);
		for (const chunk of buildChunkRequests(batch)) {
			void fetch(url('/api/runtime/operations/requests/submit-batch'), {
				method: 'POST',
				headers: { 'Content-Type': 'application/json', ...batch.cachedHeaders },
				body: JSON.stringify(chunk.req),
				keepalive: true
			})
				.then((r) => {
					if (r.ok) removePendingBulk(chunk.req.operationId);
				})
				.catch(() => {});
		}
	}

	beforeNavigate((nav) => {
		if (bypassBeforeNavigate) {
			bypassBeforeNavigate = false;
			return;
		}
		const shouldFlush = pendingBatch?.status === 'waiting' || activeFlushPromise !== null;
		if (!shouldFlush) return;
		const flush = pendingBatch?.status === 'waiting' ? flushPendingBatch() : activeFlushPromise!;
		if (nav && typeof nav.cancel === 'function' && nav.to && nav.type !== 'leave') {
			const targetUrl = nav.to.url;
			nav.cancel();
			void flush.then((outcome) => {
				if (outcome === 'ok' || outcome === 'unavailable') {
					if (targetUrl.origin === window.location.origin) {
						bypassBeforeNavigate = true;
						void Promise.resolve(goto(targetUrl)).finally(() => {
							bypassBeforeNavigate = false;
						});
					} else {
						window.location.href = targetUrl.href;
					}
				}
			});
		}
	});

	onDestroy(() => {
		if (pendingBatch?.status === 'waiting') void flushPendingBatch();
	});
</script>

<svelte:window onpagehide={flushOnUnload} onbeforeunload={flushOnUnload} />

<div class="mx-auto max-w-wide px-4 pt-8 pb-16 sm:px-8" data-testid="question-detail">
	<div class="flex flex-wrap items-center justify-between gap-3">
		<a class="text-support font-medium text-secondary hover:text-ink" href={backHref}>
			← All questions
		</a>
		{#if q?.canEdit}
			<Button href={editQuestionHref(q.workflowId, questionKey)} testid="edit-question">
				Edit the question
			</Button>
		{/if}
	</div>

	{#if live.error && !currentData}
		<LoadError what="This question" onretry={() => void live.refresh()} />
	{:else if q}
		<h1 class="mt-3 page-heading" data-testid="question-title">
			{maskQuestionTemplate(q.question)}
		</h1>
		<p class="mt-1.5 text-support text-muted" data-testid="question-subtitle">
			{[q.workflowName, q.spacePath, waitsOn(who), `${optimisticOpenCount} waiting`]
				.filter(Boolean)
				.join(' · ')}
		</p>

		{#if pendingBatch}
			<div
				class="mt-5 flex flex-wrap items-center justify-between gap-3 rounded-container border border-ok-border bg-ok-surface px-4 py-3 text-support"
				role="status"
				data-testid="bulk-bar"
			>
				<p class="text-ok-text">
					<strong class="font-semibold">
						{pendingBatch.answerLabel} for {plural(pendingBatch.rows.length, 'run')}.
					</strong>
					The {pendingBatch.rows.length === 1 ? 'run' : 'runs'} carried on from where
					{pendingBatch.rows.length === 1 ? 'it was' : 'they were'} waiting.
				</p>
				<Button
					variant="text"
					disabled={pendingBatch.status === 'flushing'}
					onclick={undoBatch}
					testid="bulk-undo"
				>
					Undo
				</Button>
			</div>
		{:else if flushedBanner}
			<div
				class="mt-5 flex flex-wrap items-center justify-between gap-3 rounded-container border border-ok-border bg-ok-surface px-4 py-3 text-support"
				role="status"
				data-testid="bulk-bar"
			>
				<p class="text-ok-text">
					<strong class="font-semibold">{flushedBanner.strong}</strong>
					{flushedBanner.text}
				</p>
				<button
					type="button"
					class="inline-flex size-6 items-center justify-center rounded-full text-ok-text hover:bg-ok-surface-hover"
					aria-label="Dismiss"
					onclick={() => (flushedBanner = null)}
				>
					<span aria-hidden="true">×</span>
				</button>
			</div>
		{/if}

		{#if error}
			<p class="mt-4 text-support text-failed-text" role="alert" data-testid="question-error">
				{error}
			</p>
		{/if}

		{#if filterChips.length > 0 || (selectedRows.length > 0 && canExecute)}
			<div class="mt-5 flex flex-wrap items-center justify-between gap-3">
				<div class="flex flex-wrap items-center gap-2">
					{#if filterChips.length > 0}
						<span class="text-meta font-medium text-muted">Show only</span>
						{#each filterChips as chip (chip.id)}
							{@const active = filters[chip.param] === chip.value}
							<button
								type="button"
								aria-pressed={active}
								title={chip.label}
								onclick={() => toggleFilter(chip)}
								class="inline-flex h-7 max-w-80 items-center rounded-full border px-3 text-meta transition-colors {active
									? 'border-brand bg-selected font-medium text-brand'
									: 'border-hairline bg-white text-secondary hover:border-border-strong hover:text-ink'}"
								data-testid="filter-chip"
							>
								<span class="truncate">{chip.label}</span>
							</button>
						{/each}
					{/if}
				</div>

				{#if selectedRows.length > 0 && canExecute}
					{@const hasIncompatible = q.answers.some((a) =>
						selectedRows.some((r) => !rowSupportsAnswer(r, a.value))
					)}
					<div class="flex flex-wrap items-center gap-2" data-testid="bulk-actions">
						<span class="text-support font-medium text-secondary">
							{selectedRows.length} selected
						</span>
						{#each q.answers as ans (String(ans.value))}
							{@const validCount = selectedRows.filter((r) =>
								rowSupportsAnswer(r, ans.value)
							).length}
							{@const allValid = validCount === selectedRows.length}
							<button
								type="button"
								disabled={!allValid}
								title={!allValid
									? validCount === 0
										? 'Not available for the selected runs (asked by an earlier version)'
										: `Only available for ${validCount} of ${selectedRows.length} selected runs`
									: undefined}
								onclick={() => openBulkConfirm(ans)}
								class="inline-flex h-8 items-center rounded-control border px-3 text-support font-medium transition-colors {allValid
									? 'border-brand/40 bg-selected text-brand hover:bg-brand/10'
									: 'cursor-not-allowed border-hairline bg-tint text-secondary'}"
								data-testid="bulk-answer-btn"
							>
								{ans.label}
							</button>
						{/each}
						<Button variant="text" onclick={() => (selectedIds = [])} testid="bulk-clear">
							Clear
						</Button>
						{#if hasIncompatible}
							<span class="text-meta text-muted" data-testid="bulk-version-hint">
								Some answers aren't available for runs from an earlier version.
							</span>
						{/if}
					</div>
				{/if}
			</div>
		{/if}

		{#if displayRows.length === 0}
			{#if hasFilters}
				<p class="mt-8 text-secondary" data-testid="question-filtered-empty">
					Nothing waiting matches. Turn a filter off to see the rest.
				</p>
			{:else}
				<p class="mt-8 text-secondary" data-testid="question-empty">
					{nothingWaiting(who)}
				</p>
			{/if}
		{:else}
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<div
				class="mt-4 overflow-x-auto rounded-container border border-hairline"
				tabindex="0"
				role="region"
				aria-label="Waiting decisions"
			>
				<table class="w-full border-collapse text-left text-support">
					<thead>
						<tr
							class="border-b border-hairline bg-tint text-micro font-semibold tracking-label text-muted uppercase"
						>
							{#if canExecute && q.answers.length > 0}
								<th class="w-10 px-3 py-2.5">
									<input
										bind:this={headerCheckboxEl}
										type="checkbox"
										class="size-4"
										aria-label="Select all"
										checked={allSelected}
										disabled={selectableRows.length === 0}
										onchange={toggleAll}
										data-testid="select-all"
									/>
								</th>
							{/if}
							{#if q.facts.length === 0}
								<th class="px-3 py-2.5 font-semibold whitespace-nowrap">Item</th>
							{:else}
								{#each q.facts as fact (fact.key)}
									{@const sortAsc = sort === `f.${fact.key}`}
									{@const sortDesc = sort === `-f.${fact.key}`}
									{@const isNumeric = fact.type === 'number' || fact.type === 'money'}
									<th
										class="px-3 py-2.5 font-semibold whitespace-nowrap {isNumeric
											? 'text-right'
											: ''}"
										aria-sort={sortAsc ? 'ascending' : sortDesc ? 'descending' : 'none'}
									>
										<button
											type="button"
											class="inline-flex items-center gap-1 whitespace-nowrap hover:text-ink"
											onclick={() => toggleSort(fact.key)}
										>
											{fact.label}
											{#if sortAsc}
												<span aria-hidden="true">↑</span>
											{:else if sortDesc}
												<span aria-hidden="true">↓</span>
											{/if}
										</button>
									</th>
								{/each}
							{/if}
							<th
								class="px-3 py-2.5 text-right font-semibold whitespace-nowrap"
								aria-sort={sort === 'asked'
									? 'ascending'
									: sort === '-asked'
										? 'descending'
										: 'none'}
							>
								<button
									type="button"
									class="inline-flex items-center gap-1 whitespace-nowrap hover:text-ink"
									onclick={() => toggleSort('asked')}
								>
									Waiting
									{#if sort === 'asked'}
										<span aria-hidden="true">↑</span>
									{:else if sort === '-asked'}
										<span aria-hidden="true">↓</span>
									{/if}
								</button>
							</th>
							{#if canExecute}
								<th class="px-3 py-2.5 text-right font-semibold whitespace-nowrap">Answer</th>
							{/if}
						</tr>
					</thead>
					<tbody>
						{#each displayRows as d (d.id)}
							{@const resolved = resolvedRows[d.id]}
							{@const isResolved = Boolean(resolved) || d.status === 'answered'}
							<tr
								class="border-t border-row align-middle first:border-t-0 {isResolved
									? 'bg-tint text-secondary'
									: 'hover:bg-tint'}"
								data-testid="question-decision-row"
								data-status={isResolved ? 'answered' : 'open'}
							>
								{#if canExecute && q.answers.length > 0}
									<td class="px-3 py-2.5 whitespace-nowrap">
										{#if !isResolved && d.bulk}
											<input
												type="checkbox"
												class="size-4"
												aria-label="Select {firstFactValue(d)}"
												checked={selectedIds.includes(d.id)}
												onchange={() => toggleRow(d.id)}
												data-testid="row-checkbox"
											/>
										{/if}
									</td>
								{/if}
								{#if q.facts.length === 0}
									{@const itemLabel = d.runLabel || d.question}
									<td class="px-3 py-2.5 whitespace-nowrap">
										<a
											class="block w-fit max-w-96 truncate font-medium text-link hover:underline"
											href={oneByOneHref(d.id)}
											title={itemLabel}
										>
											{itemLabel}
										</a>
									</td>
								{:else}
									{#each q.facts as fact, fi (fact.key)}
										{@const val = factCellValue(d, fact)}
										{@const isNumeric = fact.type === 'number' || fact.type === 'money'}
										<td
											class="px-3 py-2.5 whitespace-nowrap {isNumeric
												? 'text-right tabular-nums'
												: ''}"
										>
											{#if fi === 0}
												<a
													class="block w-fit max-w-60 truncate font-medium text-link hover:underline {isNumeric
														? 'ml-auto'
														: ''}"
													href={oneByOneHref(d.id)}
													title={val !== '—' ? val : undefined}
												>
													{val}
												</a>
											{:else}
												<span
													class="block max-w-60 truncate {isNumeric ? 'ml-auto' : ''}"
													title={val !== '—' ? val : undefined}
												>
													{val}
												</span>
											{/if}
										</td>
									{/each}
								{/if}
								<td class="px-3 py-2.5 text-right whitespace-nowrap text-muted">
									{#if resolved}
										<span
											class="inline-flex items-center gap-1 font-medium {resolved.conflict
												? 'text-waiting-text'
												: 'text-ok-text'}"
										>
											<span aria-hidden="true">✓</span>
											{#if resolved.conflict}
												{personName(resolved.decision.answered?.by) ?? 'Someone'} answered · {resolved
													.decision.answered
													? answerWords(resolved.decision.answered).label
													: 'Answered'}
											{:else}
												{resolved.decision.answered
													? answerWords(resolved.decision.answered).label
													: 'Answered'} · just now
											{/if}
										</span>
									{:else if d.status === 'answered' && d.answered}
										<span class="inline-flex items-center gap-1 font-medium text-ok-text">
											<span aria-hidden="true">✓</span>
											{answerWords(d.answered).label}
										</span>
									{:else}
										{shortAge(d.askedAt)}
									{/if}
								</td>
								{#if canExecute}
									<td class="px-3 py-2.5 text-right whitespace-nowrap">
										{#if isResolved}
											<span class="text-secondary">Answered</span>
										{:else if d.answer.kind === 'choice'}
											<div class="inline-flex flex-nowrap justify-end gap-1.5">
												{#each d.answer.options as opt (String(opt.value))}
													<button
														type="button"
														disabled={busyRows[d.id]}
														onclick={() => void answerRow(d, opt)}
														class="inline-flex h-7 items-center rounded-control border border-hairline bg-white px-2.5 text-meta font-medium whitespace-nowrap text-ink transition-colors hover:bg-tint disabled:text-muted"
														data-testid="row-answer-btn"
													>
														{opt.label}
													</button>
												{/each}
											</div>
										{:else}
											<a class="link" href={oneByOneHref(d.id)}>Open</a>
										{/if}
									</td>
								{/if}
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			<p class="mt-4 text-support text-muted">
				The columns are the facts the question shows. Open a row to see the whole question and add a
				note.
			</p>
		{/if}
	{:else if currentData}
		<p class="mt-8 text-secondary" data-testid="question-empty">
			{nothingWaiting(who)}
		</p>
	{/if}
</div>

<Dialog
	open={bulkConfirm !== null}
	title={bulkConfirm
		? `${bulkConfirm.answer.label} for ${plural(bulkConfirm.rows.length, 'run')}?`
		: ''}
	onclose={() => {
		if (!confirmingBulk) bulkConfirm = null;
	}}
>
	{#if bulkConfirm}
		{#if bulkConfirm.answer.effect}
			<p class="mt-2 text-support text-secondary">{bulkConfirm.answer.effect}</p>
		{/if}
		<p
			class="mt-3 max-h-32 overflow-y-auto text-support font-medium text-ink"
			data-testid="bulk-confirm-items"
		>
			{bulkConfirm.rows.map((r) => firstFactValue(r)).join(', ')}
		</p>
		<label class="mt-4 flex flex-col gap-1.5">
			<span class="text-support font-medium">
				Note <span class="font-normal text-muted">· optional, kept with each run</span>
			</span>
			<textarea
				rows={2}
				maxlength={2000}
				class="rounded-control border border-hairline px-3 py-2 text-support"
				bind:value={bulkNote}
				data-testid="bulk-note"></textarea>
		</label>
		<div class="mt-6 flex justify-end gap-2">
			<Button variant="text" disabled={confirmingBulk} onclick={() => (bulkConfirm = null)}>
				Cancel
			</Button>
			<Button
				variant="primary"
				disabled={confirmingBulk}
				onclick={confirmBulk}
				testid="bulk-confirm-submit"
			>
				{bulkConfirm.answer.label} for {plural(bulkConfirm.rows.length, 'run')}
			</Button>
		</div>
	{/if}
</Dialog>
