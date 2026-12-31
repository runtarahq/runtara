import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { AnswerManyRequest } from '#lib/api/types.js';
import { notices } from './notices.svelte.js';
import {
	clearPendingBulk,
	PENDING_BULK_STORAGE_KEY,
	removePendingBulk,
	replayPendingBulkAnswers,
	savePendingBulk,
	type PendingBulkEntry
} from './pending-bulk.js';
import { session } from './session.svelte.js';

function makeReq(operationId = 'op_1'): AnswerManyRequest {
	return {
		operationId,
		answers: [{ decisionId: 'dec_1', value: 'split' }]
	};
}

describe('pending-bulk outbox resilience', () => {
	let store: Map<string, string>;

	beforeEach(() => {
		store = new Map<string, string>();
		vi.stubGlobal('sessionStorage', {
			getItem: (k: string) => store.get(k) ?? null,
			setItem: (k: string, v: string) => void store.set(k, v),
			removeItem: (k: string) => void store.delete(k),
			clear: () => store.clear()
		});
		notices.length = 0;
		session.phase = 'ready';
		session.tenant = 't1';
	});

	afterEach(() => {
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
		notices.length = 0;
	});

	it('savePendingBulk replaces [null] and malformed entries in sessionStorage without throwing', () => {
		sessionStorage.setItem(
			PENDING_BULK_STORAGE_KEY,
			JSON.stringify([
				null,
				{},
				{ savedAt: Date.now(), label: 'Missing req' },
				{ savedAt: Date.now(), label: 'Missing op', req: { answers: [] } },
				{ savedAt: Date.now(), label: 'Bad answers', req: { operationId: 'op_bad', answers: 'x' } },
				{
					savedAt: Date.now(),
					label: 'Null answer item',
					req: { operationId: 'op_null_ans', answers: [null] }
				},
				{
					savedAt: Date.now(),
					label: 'Empty answer object',
					req: { operationId: 'op_empty_ans', answers: [{}] }
				},
				{
					savedAt: Date.now(),
					label: 'Empty decisionId',
					req: { operationId: 'op_empty_dec', answers: [{ decisionId: '', value: 'split' }] }
				},
				{ savedAt: 'bad', label: 'Bad savedAt', req: makeReq('op_bad_ts') },
				{ savedAt: Date.now(), label: 123, req: makeReq('op_bad_lbl') }
			])
		);

		savePendingBulk(makeReq('op_new'), 'Split it');

		const stored = JSON.parse(
			sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)!
		) as PendingBulkEntry[];
		expect(stored).toHaveLength(1);
		expect(stored[0]).toMatchObject({
			tenant: 't1',
			label: 'Split it',
			req: makeReq('op_new')
		});
	});

	it('removePendingBulk filters [{}] without throwing and removes matching valid entries', () => {
		sessionStorage.setItem(PENDING_BULK_STORAGE_KEY, '[{}]');
		expect(() => removePendingBulk('op_1')).not.toThrow();

		const valid: PendingBulkEntry = {
			tenant: 't1',
			label: 'Split it',
			req: makeReq('op_1'),
			savedAt: Date.now()
		};
		const other: PendingBulkEntry = {
			tenant: 't1',
			label: 'Wait',
			req: makeReq('op_2'),
			savedAt: Date.now()
		};
		sessionStorage.setItem(PENDING_BULK_STORAGE_KEY, JSON.stringify([{}, null, valid, other]));

		removePendingBulk('op_1');

		const remaining = JSON.parse(
			sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)!
		) as PendingBulkEntry[];
		expect(remaining).toHaveLength(1);
		expect(remaining[0].req.operationId).toBe('op_2');

		removePendingBulk('op_2');
		expect(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)).toBeNull();
	});

	it('replayPendingBulkAnswers ignores [null, {}] safely while replaying valid entries', async () => {
		const answerManySpy = vi.spyOn(core, 'answerMany').mockResolvedValue({
			data: { answered: [], alreadyAnswered: [], invalid: [] },
			cursor: '2'
		});

		sessionStorage.setItem(PENDING_BULK_STORAGE_KEY, '[null, {}]');
		await replayPendingBulkAnswers();
		expect(answerManySpy).not.toHaveBeenCalled();

		const now = Date.now();
		const validMine: PendingBulkEntry = {
			tenant: 't1',
			label: 'Split it',
			req: makeReq('op_mine'),
			savedAt: now
		};
		const validOtherTenant: PendingBulkEntry = {
			tenant: 't_other',
			label: 'Approve',
			req: makeReq('op_other'),
			savedAt: now
		};
		sessionStorage.setItem(
			PENDING_BULK_STORAGE_KEY,
			JSON.stringify([null, {}, { req: { operationId: '' } }, validMine, validOtherTenant])
		);

		await replayPendingBulkAnswers();

		expect(answerManySpy).toHaveBeenCalledTimes(1);
		expect(answerManySpy).toHaveBeenCalledWith(makeReq('op_mine'));
		const after = JSON.parse(
			sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)!
		) as PendingBulkEntry[];
		expect(after).toHaveLength(1);
		expect(after[0].req.operationId).toBe('op_other');
	});

	it('replayPendingBulkAnswers keeps valid entries on 503 and clears on clearPendingBulk', async () => {
		vi.spyOn(core, 'answerMany').mockRejectedValue(
			new ApiRequestError(503, 'unavailable', 'Maintenance')
		);
		savePendingBulk(makeReq('op_503'), 'Split it');

		await replayPendingBulkAnswers();
		expect(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)).toBeTruthy();

		clearPendingBulk();
		expect(sessionStorage.getItem(PENDING_BULK_STORAGE_KEY)).toBeNull();
	});
});
