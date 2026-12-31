import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { core } from '#lib/api/client.js';
import type { InvocationTrigger, WorkflowSummary } from '#lib/api/types.js';
import { notices } from '#lib/app/notices.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import WorkflowSettings from './WorkflowSettings.svelte';

const WF: WorkflowSummary = {
	id: 'wf_1',
	name: 'Collect approvals',
	spaceId: 'sp_top',
	spacePath: 'Acme',
	tags: [],
	shares: [],
	owner: null,
	start: null,
	stepCount: 2,
	needsConnection: null,
	samplesReceived: 0,
	lastRun: null,
	latestFailedRunId: null,
	status: { tone: 'ok', text: 'Healthy' },
	needsAttention: false,
	runsToday: 0,
	updated: '2026-12-01T00:00:00Z'
};

const ADDR = 'https://acme.example/api/runtime/acme/events/http/st_req/run';
const REQUEST: InvocationTrigger = {
	id: 'st_req',
	active: true,
	trigger_type: 'HTTP',
	workflow_id: 'wf_1',
	name: 'Orders',
	configuration: null,
	single_instance: false,
	last_run: null,
	created_at: '2026-12-01T00:00:00Z',
	updated_at: '2026-12-01T00:00:00Z',
	address: ADDR
};
const SCHEDULE: InvocationTrigger = {
	...REQUEST,
	id: 'st_cron',
	trigger_type: 'CRON',
	name: null,
	address: undefined,
	configuration: { expression: '0 6 * * *', timezone: 'UTC' }
};

const ok = <T>(data: T) => ({ data, cursor: '1' });

describe('Workflow starts (08)', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		notices.splice(0);
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'owner',
			scope: 'all',
			permissions: {}
		};
		vi.spyOn(core, 'workflowVersions').mockResolvedValue(ok([]));
	});

	it('shows each start with what it listens on, and the address copies whole', async () => {
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(
			ok([REQUEST, { ...SCHEDULE, active: false }])
		);
		const screen = await render(WorkflowSettings, { workflow: WF });
		const rows = screen.getByTestId('start-row');
		await expect.poll(() => rows.elements().length).toBe(2);
		await expect.element(rows.nth(0).getByTestId('start-value')).toHaveTextContent(ADDR);
		await expect.element(rows.nth(0).getByTestId('start-state')).toHaveTextContent('Listening');
		await expect
			.element(rows.nth(0).getByTestId('start-line'))
			.toHaveTextContent('No requests yet · answers right away');
		await expect
			.element(rows.nth(1).getByTestId('start-value'))
			.toHaveTextContent('0 6 * * * · UTC');
		await expect.element(rows.nth(1).getByTestId('start-state')).toHaveTextContent('Paused');
		await expect.element(rows.nth(1).getByTestId('toggle-start')).toHaveTextContent('Resume');

		const write = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			value: { writeText: write },
			configurable: true
		});
		await rows.nth(0).getByTestId('copy-start-value').click();
		expect(write).toHaveBeenCalledWith(ADDR);
		await expect.element(rows.nth(0).getByTestId('copy-start-value')).toHaveTextContent('Copied');
		await screen.unmount();
	});

	it('pauses in one click, and the notice puts it back', async () => {
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([REQUEST]));
		const update = vi
			.spyOn(core, 'updateStart')
			.mockImplementation((_id, req) =>
				Promise.resolve(ok({ ...REQUEST, active: Boolean(req.active) }))
			);
		const screen = await render(WorkflowSettings, { workflow: WF });
		await screen.getByTestId('toggle-start').click();
		await expect.poll(() => update.mock.calls[0]?.[1]).toEqual({ active: false });
		await expect.element(screen.getByTestId('start-state')).toHaveTextContent('Paused');
		await expect.poll(() => notices[0]?.title).toBe('Start paused');
		notices[0].action!.run();
		await expect.poll(() => update.mock.calls[1]?.[1]).toEqual({ active: true });
		await expect.element(screen.getByTestId('start-state')).toHaveTextContent('Listening');
		await screen.unmount();
	});

	it('edits a request start: only what changed is sent', async () => {
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([REQUEST]));
		const update = vi
			.spyOn(core, 'updateStart')
			.mockResolvedValue(
				ok({ ...REQUEST, name: 'Shop orders', configuration: { synchronous: true } })
			);
		const screen = await render(WorkflowSettings, { workflow: WF });
		await screen.getByTestId('edit-start').click();
		await expect.element(screen.getByTestId('dialog-address')).toHaveTextContent(ADDR);
		await screen.getByTestId('start-name').fill('Shop orders');
		await screen.getByRole('radio', { name: 'With the run’s result' }).click();
		await screen.getByTestId('save-start').click();
		await expect
			.poll(() => update.mock.calls[0]?.[1])
			.toEqual({
				name: 'Shop orders',
				configuration: { synchronous: true }
			});
		await expect.element(screen.getByTestId('start-title')).toHaveTextContent('Shop orders');
		await expect
			.poll(() => screen.getByTestId('start-line').element().textContent)
			.toContain('answers with the run’s result');
		await screen.unmount();
	});

	it('edits a schedule: a preset writes the cron, a bad cron is not saved', async () => {
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([SCHEDULE]));
		const update = vi
			.spyOn(core, 'updateStart')
			.mockImplementation((_id, req) => Promise.resolve(ok({ ...SCHEDULE, ...req }) as never));
		const screen = await render(WorkflowSettings, { workflow: WF });
		await screen.getByTestId('edit-start').click();
		await expect.element(screen.getByTestId('schedule-next')).toBeVisible();
		await screen.getByRole('radio', { name: 'Weekdays' }).click();
		await expect.element(screen.getByTestId('schedule-cron')).toHaveValue('0 6 * * 1-5');

		await screen.getByTestId('schedule-cron').fill('nonsense');
		await screen.getByTestId('save-start').click();
		await expect
			.poll(() => screen.getByRole('alert').element().textContent)
			.toContain('5- or 6-part cron');
		expect(update).not.toHaveBeenCalled();

		await screen.getByTestId('schedule-cron').fill('30 7 * * 1');
		await expect
			.element(screen.getByRole('radio', { name: 'Every week' }))
			.toHaveAttribute('aria-checked', 'true');
		await screen.getByTestId('save-start').click();
		await expect
			.poll(() => update.mock.calls[0]?.[1])
			.toEqual({
				configuration: { expression: '30 7 * * 1', timezone: 'UTC' }
			});
		await screen.unmount();
	});

	it('gives a request start a new address after asking', async () => {
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([REQUEST]));
		const fresh = ADDR.replace('st_req', 'st_new');
		const rotate = vi
			.spyOn(core, 'newStartAddress')
			.mockResolvedValue(ok({ ...REQUEST, id: 'st_new', address: fresh }));
		const screen = await render(WorkflowSettings, { workflow: WF });
		await screen.getByTestId('edit-start').click();
		await screen.getByTestId('new-address').click();
		expect(rotate).not.toHaveBeenCalled();
		await screen.getByTestId('confirm-new-address').click();
		await expect.poll(() => rotate.mock.calls[0]?.[0]).toBe('st_req');
		await expect.element(screen.getByTestId('start-value')).toHaveTextContent(fresh);
		await screen.unmount();
	});

	it('adds a request start and shows its address at once', async () => {
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([]));
		const add = vi.spyOn(core, 'addStart').mockResolvedValue(ok(REQUEST));
		const screen = await render(WorkflowSettings, { workflow: WF });
		await expect
			.element(screen.getByText('Nothing starts it on its own.', { exact: false }))
			.toBeVisible();
		await screen.getByTestId('add-start').click();
		await screen.getByTestId('add-source-request').click();
		await expect
			.poll(() => add.mock.calls[0]?.[0])
			.toMatchObject({
				workflow_id: 'wf_1',
				trigger_type: 'HTTP'
			});
		await expect.element(screen.getByTestId('added-address')).toHaveTextContent(ADDR);
		await expect.poll(() => screen.getByTestId('added-curl').element().textContent).toContain(ADDR);
		await screen.getByTestId('added-done').click();
		await expect.poll(() => screen.getByTestId('start-row').elements().length).toBe(1);
		await screen.unmount();
	});

	it('a viewer sees the starts but cannot change or add them', async () => {
		session.me = { ...session.me!, role: 'viewer', permissions: { 'trigger:read': 'allow' } };
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([REQUEST]));
		const screen = await render(WorkflowSettings, { workflow: WF });
		await expect.element(screen.getByTestId('start-value')).toHaveTextContent(ADDR);
		await expect.element(screen.getByTestId('edit-start')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('toggle-start')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('remove-start')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('add-start')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('edits run_label_template on a request start and shows it on the row', async () => {
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([REQUEST]));
		const update = vi.spyOn(core, 'updateStart').mockResolvedValue(
			ok({
				...REQUEST,
				configuration: { run_label_template: 'order-{field:/id}' }
			})
		);
		const screen = await render(WorkflowSettings, { workflow: WF });
		await screen.getByTestId('edit-start').click();
		await screen.getByTestId('start-run-label-template').fill('order-{field:/id}');
		await screen.getByTestId('save-start').click();
		await expect
			.poll(() => update.mock.calls[0]?.[1])
			.toEqual({
				configuration: { run_label_template: 'order-{field:/id}' }
			});
		await expect
			.poll(() => screen.getByTestId('start-line').element().textContent)
			.toContain('label order-{field:/id}');
		await screen.unmount();
	});

	it('shows Narrowed permissions badge on StartRow and edits permissions in StartDialog (F5)', async () => {
		const narrowedReq: InvocationTrigger = {
			...REQUEST,
			configuration: {
				permissions: {
					connections: 'declared',
					publicHttp: 'none'
				}
			}
		};
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([narrowedReq]));
		const update = vi
			.spyOn(core, 'updateStart')
			.mockResolvedValue(ok({ ...REQUEST, configuration: {} }));
		vi.spyOn(core, 'workflows').mockResolvedValue(ok({ content: [] } as never));
		vi.spyOn(core, 'connections').mockResolvedValue(ok({ content: [] } as never));

		const screen = await render(WorkflowSettings, { workflow: WF });
		await expect
			.element(screen.getByTestId('start-narrowed-permissions'))
			.toHaveTextContent('Narrowed permissions');

		await screen.getByTestId('edit-start').click();
		await expect.element(screen.getByTestId('permissions-summary')).toBeVisible();
		await screen.getByRole('radio', { name: 'Whole workspace' }).click();
		await screen.getByTestId('save-start').click();
		await expect.poll(() => update.mock.calls[0]?.[1]).toEqual({ configuration: {} });
		await screen.unmount();
	});

	it('gates trigger edit/pause/remove on trigger.created_by rather than workflow.owner (P1-4)', async () => {
		session.me = {
			org_id: 'org_acme',
			user_id: 'u_member',
			email: 'mem@acme.example',
			name: 'Member',
			role: 'member',
			scope: 'all',
			permissions: {
				'trigger:read': 'allow',
				'trigger:update': 'own',
				'trigger:delete': 'own'
			}
		};
		const ownTrigger: InvocationTrigger = {
			...REQUEST,
			id: 'st_own',
			name: 'My Start',
			created_by: 'u_member'
		};
		const otherTrigger: InvocationTrigger = {
			...SCHEDULE,
			id: 'st_other',
			name: 'Their Start',
			created_by: 'u_other'
		};
		const legacyTrigger: InvocationTrigger = {
			...SCHEDULE,
			id: 'st_legacy',
			name: 'Legacy Start',
			created_by: null
		};
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(
			ok([ownTrigger, otherTrigger, legacyTrigger])
		);

		// Workflow owned by someone else: member can STILL edit/remove their own trigger.
		const screen = await render(WorkflowSettings, {
			workflow: { ...WF, owner: { kind: 'person', id: 'u_other', name: 'Other' } }
		});
		const rows = screen.getByTestId('start-row');
		await expect.poll(() => rows.elements().length).toBe(3);

		await expect.element(rows.nth(0).getByTestId('edit-start')).toBeVisible();
		await expect.element(rows.nth(0).getByTestId('toggle-start')).toBeVisible();
		await expect.element(rows.nth(0).getByTestId('remove-start')).toBeVisible();

		expect(rows.nth(1).element().querySelector('[data-testid="edit-start"]')).toBeNull();
		expect(rows.nth(1).element().querySelector('[data-testid="toggle-start"]')).toBeNull();
		expect(rows.nth(1).element().querySelector('[data-testid="remove-start"]')).toBeNull();

		expect(rows.nth(2).element().querySelector('[data-testid="edit-start"]')).toBeNull();
		expect(rows.nth(2).element().querySelector('[data-testid="remove-start"]')).toBeNull();
		await screen.unmount();

		// Even when member owns the workflow, they still cannot edit/remove another user's trigger.
		const screenOwnedWf = await render(WorkflowSettings, {
			workflow: { ...WF, owner: { kind: 'person', id: 'u_member', name: 'Member' } }
		});
		const rows2 = screenOwnedWf.getByTestId('start-row');
		await expect.poll(() => rows2.elements().length).toBe(3);
		await expect.element(rows2.nth(0).getByTestId('edit-start')).toBeVisible();
		expect(rows2.nth(1).element().querySelector('[data-testid="edit-start"]')).toBeNull();
		expect(rows2.nth(1).element().querySelector('[data-testid="remove-start"]')).toBeNull();
		await screenOwnedWf.unmount();
	});

	it('displays wasmSize/packageSize/memoryFloorBytes/errorMessage and supports forceRecompile Rebuild with compilationProgress polling (R3-4)', async () => {
		vi.spyOn(core, 'workflowStarts').mockResolvedValue(ok([]));
		vi.spyOn(core, 'workflowVersions')
			.mockResolvedValueOnce(
				ok([
					{
						versionId: 'v2',
						workflowId: 'wf_1',
						versionNumber: 2,
						isActive: false,
						compiled: false,
						compilationStatus: 'failed',
						errorMessage: 'Memory floor exceeded',
						packageSize: 2048,
						createdAt: '2026-12-02T00:00:00Z',
						updatedAt: '2026-12-02T00:00:00Z'
					},
					{
						versionId: 'v1',
						workflowId: 'wf_1',
						versionNumber: 1,
						isActive: true,
						compiled: true,
						compilationStatus: 'success',
						wasmSize: 1536,
						packageSize: 1024,
						memoryFloorBytes: 16 * 1024 * 1024,
						createdAt: '2026-12-01T00:00:00Z',
						updatedAt: '2026-12-01T00:00:00Z'
					}
				])
			)
			.mockResolvedValueOnce(
				ok([
					{
						versionId: 'v2',
						workflowId: 'wf_1',
						versionNumber: 2,
						isActive: false,
						compiled: true,
						compilationStatus: 'success',
						wasmSize: 4096,
						packageSize: 2048,
						memoryFloorBytes: 32 * 1024 * 1024,
						createdAt: '2026-12-02T00:00:00Z',
						updatedAt: '2026-12-02T00:00:00Z'
					},
					{
						versionId: 'v1',
						workflowId: 'wf_1',
						versionNumber: 1,
						isActive: true,
						compiled: true,
						compilationStatus: 'success',
						wasmSize: 1536,
						packageSize: 1024,
						memoryFloorBytes: 16 * 1024 * 1024,
						createdAt: '2026-12-01T00:00:00Z',
						updatedAt: '2026-12-01T00:00:00Z'
					}
				])
			);

		const screen = await render(WorkflowSettings, { workflow: WF });
		const rows = screen.getByTestId('version-row');
		await expect.poll(() => rows.elements().length).toBe(2);

		await expect
			.element(rows.nth(0).getByTestId('version-metrics'))
			.toHaveTextContent('Package 2.0 KB');
		await expect
			.element(rows.nth(0).getByTestId('version-error-message'))
			.toHaveTextContent('Memory floor exceeded');
		await expect
			.element(rows.nth(1).getByTestId('version-metrics'))
			.toHaveTextContent('WASM 1.5 KB · Package 1.0 KB · Memory floor 16 MB');

		vi.useFakeTimers();
		try {
			let resolveCompile!: (v: Awaited<ReturnType<typeof core.compileWorkflow>>) => void;
			const compileSpy = vi.spyOn(core, 'compileWorkflow').mockImplementation(
				() =>
					new Promise((resolve) => {
						resolveCompile = resolve;
					})
			);
			const progressSpy = vi.spyOn(core, 'compilationProgress').mockResolvedValue({
				status: 'in_progress',
				stage: 'building',
				stageIndex: 2,
				totalStages: 5,
				message: 'Compiling workflow'
			});

			await rows.nth(0).getByTestId('rebuild-version').click();
			await vi.advanceTimersByTimeAsync(1100);
			expect(progressSpy).toHaveBeenCalledWith('wf_1', 2);
			await expect
				.element(rows.nth(0).getByTestId('version-compile-progress'))
				.toHaveTextContent('building (2/5) · Compiling workflow');

			resolveCompile({ success: true, workflowId: 'wf_1', version: '2', recompiled: true });
			await vi.advanceTimersByTimeAsync(50);

			expect(compileSpy).toHaveBeenCalledWith('wf_1', 2, { forceRecompile: true });
			await expect
				.element(rows.nth(0).getByTestId('version-metrics'))
				.toHaveTextContent('WASM 4.0 KB · Package 2.0 KB · Memory floor 32 MB');
		} finally {
			vi.useRealTimers();
		}
		await screen.unmount();
	});
});
