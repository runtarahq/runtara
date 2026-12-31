import { afterEach, describe, expect, it, vi } from 'vitest';
import { core } from '#lib/api/client.js';
import type { WorkflowDetail } from '#lib/api/types.js';
import { isUnbuiltWorkflowError, liveVersionRunnable, loadRunPlan } from './run-plan';

function makeDetail(over: Partial<WorkflowDetail> = {}): WorkflowDetail {
	return {
		id: 'wf_1',
		name: 'Order sync',
		description: '',
		created: '2026-01-01T00:00:00Z',
		updated: '2026-01-01T00:00:00Z',
		currentVersionNumber: 1,
		lastVersionNumber: 1,
		inputSchema: {},
		executionGraph: null,
		...over
	};
}

describe('run-plan (SYN-978)', () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	const versions = (
		...v: Array<{ n: number; compiled: boolean; status?: string; active?: boolean }>
	) => ({
		data: v.map(({ n, compiled, status, active }) => ({
			versionId: `wf_1-v${n}`,
			workflowId: 'wf_1',
			versionNumber: n,
			compiled,
			compilationStatus: status ?? null,
			isActive: active ?? n === 1,
			createdAt: '2026-01-01T00:00:00Z',
			updatedAt: '2026-01-01T00:00:00Z'
		})),
		cursor: '1'
	});

	it('marks the plan when the live version did not build: the server refuses it', async () => {
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(makeDetail());
		vi.spyOn(core, 'workflowVersions').mockResolvedValue(
			versions({ n: 1, compiled: false, status: 'failed' })
		);
		expect((await loadRunPlan('wf_1')).buildFailed).toBe(true);
	});

	it('lets a version that is only not built yet run: the server builds it on start', async () => {
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(makeDetail());
		vi.spyOn(core, 'workflowVersions').mockResolvedValue(versions({ n: 1, compiled: false }));
		expect((await loadRunPlan('wf_1')).buildFailed).toBeUndefined();
	});

	it('recognizes both 422 workflow_not_runnable and uncompiled error messages', () => {
		expect(isUnbuiltWorkflowError('anything', 'workflow_not_runnable')).toBe(true);
		expect(isUnbuiltWorkflowError('version 1 has no compiled image')).toBe(true);
		expect(isUnbuiltWorkflowError('text is too long', 'validation_error')).toBe(false);
	});
});

describe('liveVersionRunnable (SYN-978)', () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});
	const version = (
		n: number,
		compiled: boolean,
		isActive: boolean,
		status: string | null = null
	) => ({
		versionId: `wf_1-v${n}`,
		workflowId: 'wf_1',
		versionNumber: n,
		compiled,
		compilationStatus: status,
		isActive,
		createdAt: '2026-01-01T00:00:00Z',
		updatedAt: '2026-01-01T00:00:00Z'
	});

	it('is false only when the live version did not build; not built yet still runs', async () => {
		vi.spyOn(core, 'workflowVersions').mockResolvedValue({
			data: [version(1, false, true, 'failed'), version(2, false, false), version(3, true, false)],
			cursor: '1'
		});
		expect(await liveVersionRunnable('wf_1', 1)).toBe(false);
		expect(await liveVersionRunnable('wf_1', 2)).toBe(true);
		expect(await liveVersionRunnable('wf_1', 3)).toBe(true);
		// Unknown version number: the active one decides.
		expect(await liveVersionRunnable('wf_1', 9)).toBe(false);
	});

	it('is null when the versions cannot be read', async () => {
		vi.spyOn(core, 'workflowVersions').mockRejectedValue(new Error('offline'));
		expect(await liveVersionRunnable('wf_1', 1)).toBeNull();
	});
});
