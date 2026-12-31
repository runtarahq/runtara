import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { ApiRequestError, core, live as liveApi } from '#lib/api/client.js';
import type { Dimension, Space, WorkflowOverview, WorkflowSummary } from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { notices } from '#lib/app/notices.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import WorkflowAgentCard from './WorkflowAgentCard.svelte';
import WorkflowPage from './WorkflowPage.svelte';

function makeWorkflow(over: Partial<WorkflowSummary> = {}): WorkflowSummary {
	return {
		id: 'wf_agent',
		name: 'AI agent',
		slug: null,
		publishedAgent: null,
		spaceId: 'sp_top',
		spacePath: 'Runtara Demo',
		tags: [],
		shares: [],
		owner: null,
		start: null,
		stepCount: 5,
		needsConnection: null,
		samplesReceived: 0,
		lastRun: null,
		latestFailedRunId: null,
		status: { tone: 'ok', text: 'Healthy' },
		needsAttention: false,
		runsToday: 0,
		updated: '2026-12-19T00:00:00Z',
		...over
	};
}

describe('WorkflowAgentCard (F6)', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		notices.splice(0);
	});

	it('validates and saves slug, handles 409 WORKFLOW_AGENT_PUBLISHED, and publishes as agent', async () => {
		const slugSpy = vi
			.spyOn(core, 'updateWorkflowSlug')
			.mockRejectedValueOnce(
				new ApiRequestError(
					409,
					'WORKFLOW_AGENT_PUBLISHED',
					"Workflow is currently published as agent 'ai-agent'; unpublish it before changing its slug"
				)
			)
			.mockResolvedValueOnce({ slug: 'ai-agent' });
		const pubSpy = vi.spyOn(core, 'publishWorkflowAgent').mockResolvedValue({
			slug: 'ai-agent',
			agentId: 'ai-agent',
			capabilityId: 'run',
			workflowId: 'wf_agent',
			version: 1
		});
		const onchange = vi.fn();

		const screen = await render(WorkflowAgentCard, {
			workflow: makeWorkflow(),
			liveVersion: 1,
			canUpdate: true,
			onchange
		});

		await expect.element(screen.getByTestId('publish-agent-btn')).toBeDisabled();

		// Invalid slug shows inline validation error
		await screen.getByTestId('workflow-slug-input').fill('Bad Slug!');
		await expect.element(screen.getByTestId('slug-validation-error')).toBeVisible();
		await expect.element(screen.getByTestId('save-slug-btn')).toBeDisabled();

		// First save hits 409 WORKFLOW_AGENT_PUBLISHED
		await screen.getByTestId('workflow-slug-input').fill('ai-agent');
		await expect.element(screen.getByTestId('save-slug-btn')).toBeEnabled();
		await screen.getByTestId('save-slug-btn').click();
		await expect
			.element(screen.getByTestId('slug-server-error'))
			.toMatchTextContent(/published as agent/i);

		// Retry saves slug and enables Publish as agent
		await screen.getByTestId('save-slug-btn').click();
		await expect.poll(() => slugSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByTestId('publish-agent-btn')).toBeEnabled();

		await screen.getByTestId('publish-agent-btn').click();
		await expect.poll(() => pubSpy.mock.calls.length).toBe(1);
		await expect
			.element(screen.getByTestId('agent-published-status'))
			.toHaveTextContent('Published as agent · v1');
		await expect.element(screen.getByTestId('workflow-slug-input')).toBeDisabled();
		await expect.element(screen.getByTestId('slug-locked-hint')).toBeVisible();
		expect(onchange).toHaveBeenCalledTimes(2);
		await screen.unmount();
	});

	it('shows stale-pin warning when liveVersion > publishedAgent.version, updates, copies snippet, and unpublishes', async () => {
		const pubSpy = vi.spyOn(core, 'publishWorkflowAgent').mockResolvedValue({
			slug: 'ai-agent',
			agentId: 'ai-agent',
			capabilityId: 'run',
			workflowId: 'wf_agent',
			version: 3
		});
		const unpubSpy = vi
			.spyOn(core, 'unpublishWorkflowAgent')
			.mockResolvedValue({ slug: 'ai-agent' });
		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: { writeText }
		});

		const screen = await render(WorkflowAgentCard, {
			workflow: makeWorkflow({
				slug: 'ai-agent',
				publishedAgent: { slug: 'ai-agent', version: 2 }
			}),
			liveVersion: 3,
			canUpdate: true
		});

		await expect.element(screen.getByTestId('agent-stale-pin')).toBeVisible();
		await expect
			.element(screen.getByTestId('agent-stale-pin'))
			.toMatchTextContent(/Version 3 is live, but callers of ai-agent still get v2/);

		await screen.getByTestId('copy-agent-snippet').click();
		expect(writeText).toHaveBeenCalledWith('(:require [ai-agent :as ai])\n(ai/run {})');

		await screen.getByTestId('update-agent-btn').click();
		await expect.poll(() => pubSpy.mock.calls.length).toBe(1);
		await expect.element(screen.getByTestId('agent-stale-pin')).not.toBeInTheDocument();
		await expect
			.element(screen.getByTestId('agent-published-status'))
			.toHaveTextContent('Published as agent · v3');

		await screen.getByTestId('unpublish-agent-btn').click();
		await screen.getByTestId('confirm-unpublish-agent').click();
		await expect.poll(() => unpubSpy.mock.calls.length).toBe(1);
		await expect.element(screen.getByTestId('publish-agent-btn')).toBeVisible();
		await expect.element(screen.getByTestId('workflow-slug-input')).toBeEnabled();
		await screen.unmount();
	});

	it('surfaces stale-pin banner on rollback (liveVersion < publishedAgent.version) and disables Update agent when liveBuildFailed (R3-2)', async () => {
		const screen = await render(WorkflowAgentCard, {
			workflow: makeWorkflow({
				slug: 'ai-agent',
				publishedAgent: { slug: 'ai-agent', version: 3 }
			}),
			liveVersion: 1,
			liveBuildFailed: true,
			canUpdate: true
		});

		await expect.element(screen.getByTestId('agent-stale-pin')).toBeVisible();
		await expect
			.element(screen.getByTestId('agent-stale-pin'))
			.toMatchTextContent(/Version 1 is live, but callers of ai-agent still get v3/);
		await expect.element(screen.getByTestId('update-agent-btn')).toBeDisabled();
		await expect
			.element(screen.getByTestId('update-agent-btn'))
			.toHaveTextContent('Update agent to v1');
		await expect
			.element(screen.getByTestId('agent-publish-hint'))
			.toHaveTextContent('Fix build problems in the live version before updating this agent.');
		await screen.unmount();
	});
});

describe('WorkflowPage published agent strip (F6)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	const DIMENSIONS: Dimension[] = [
		{
			id: 'dim_fn',
			key: 'function',
			name: 'Function',
			noun: 'function',
			noneLabel: 'No function',
			position: 0
		}
	];
	const SPACES: Space[] = [
		{
			id: 'sp_top',
			name: 'Runtara Demo',
			slug: 'runtara-demo',
			parentId: null,
			dimensionId: null,
			path: [],
			icon: null,
			createdAt: '2026-01-01T00:00:00Z'
		}
	];

	beforeEach(async () => {
		vi.restoreAllMocks();
		session.me = {
			org_id: 't1',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'owner',
			scope: 'all',
			permissions: {}
		};
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: SPACES, dimensions: DIMENSIONS },
			cursor: '1'
		});
		await reloadSpaces();
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
	});

	afterEach(() => {
		liveClient.stop();
	});

	it('renders Published as fact and Row 1 agent strip above Runs/Steps with Copy import & Unpublish', async () => {
		const overview: WorkflowOverview = {
			workflow: makeWorkflow({
				slug: 'ai-agent',
				publishedAgent: { slug: 'ai-agent', version: 1 }
			}),
			version: 1,
			steps: [{ number: 1, name: 'servers', kindLabel: 'Value' }],
			attention: [],
			connections: [],
			handsWorkTo: null,
			startedFrom: [makeWorkflow({ id: 'wf_caller', name: 'Workflow factory' })]
		};
		vi.spyOn(core, 'workflowOverview').mockResolvedValue({ data: overview, cursor: '1' });
		vi.spyOn(core, 'runs').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 10,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		vi.spyOn(core, 'runStates').mockResolvedValue({ data: [], cursor: '1' });
		vi.spyOn(core, 'queryRuns').mockResolvedValue({
			data: { columns: [], rows: [], total: 0, hasMore: false },
			cursor: '1'
		});
		vi.spyOn(core, 'workflowStarts').mockResolvedValue({ data: [], cursor: '1' });
		vi.spyOn(core, 'workflowVersions').mockResolvedValue({ data: [], cursor: '1' });

		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: { writeText }
		});
		const unpubSpy = vi
			.spyOn(core, 'unpublishWorkflowAgent')
			.mockResolvedValue({ slug: 'ai-agent' });

		const screen = await render(WorkflowPage, { id: 'wf_agent' });
		await expect
			.element(screen.getByTestId('item-line'))
			.toMatchTextContent(/Published as ai-agent/);
		await expect.element(screen.getByTestId('workflow-agent-strip')).toBeVisible();
		await expect
			.element(screen.getByTestId('agent-strip-require'))
			.toHaveTextContent('(:require [ai-agent :as ai])');
		await expect
			.element(screen.getByTestId('agent-strip-meta'))
			.toHaveTextContent('v1 · 1 caller (Workflow factory)');

		await screen.getByTestId('copy-agent-import').click();
		expect(writeText).toHaveBeenCalledWith('(:require [ai-agent :as ai])');

		await screen.getByTestId('strip-unpublish-agent').click();
		await screen.getByTestId('confirm-strip-unpublish').click();
		await expect.poll(() => unpubSpy.mock.calls.length).toBe(1);
		await screen.unmount();
	});
});
