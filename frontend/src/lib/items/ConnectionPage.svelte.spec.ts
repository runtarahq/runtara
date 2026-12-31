import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { ApiRequestError, core, live as liveApi } from '#lib/api/client.js';
import type { ConnectionOverview, Space, WorkflowSummary } from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import ConnectionPage from './ConnectionPage.svelte';

const goto = vi.hoisted(() => vi.fn(() => Promise.resolve()));
vi.mock('$app/navigation', () => ({ goto }));

const SPACES: Space[] = [
	{
		id: 'sp_top',
		name: 'Acme',
		slug: 'acme',
		parentId: null,
		dimensionId: null,
		path: [],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	},
	{
		id: 'sp_mkt',
		name: 'Marketing',
		slug: 'marketing',
		parentId: 'sp_top',
		dimensionId: null,
		path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

function workflow(id: string, name: string): WorkflowSummary {
	return {
		id,
		name,
		spaceId: 'sp_mkt',
		spacePath: 'Marketing',
		tags: [],
		shares: [],
		owner: null,
		start: null,
		stepCount: 3,
		needsConnection: null,
		samplesReceived: 0,
		lastRun: null,
		latestFailedRunId: null,
		status: { tone: 'ok', text: 'Running' },
		needsAttention: false,
		runsToday: 0,
		updated: '2026-12-01T00:00:00Z'
	};
}

function overview(usedBy: WorkflowSummary[]): ConnectionOverview {
	return {
		connection: {
			id: 'cn_1',
			title: 'HubSpot',
			app: 'HubSpot',
			spaceId: 'sp_mkt',
			spacePath: 'Marketing',
			tags: [],
			shares: [],
			owner: null,
			usedBy: usedBy.length,
			credentials: 'API key',
			health: { tone: 'ok', text: 'Working' },
			needsAttention: false,
			status: 'ACTIVE',
			validUntil: null
		},
		usedBy
	};
}

describe('ConnectionPage removal', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		goto.mockClear();
		session.me = {
			org_id: 'org_acme',
			user_id: 'u1',
			email: 'ada@acme.example',
			name: 'Ada',
			role: 'owner',
			scope: 'all',
			permissions: {}
		};
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: SPACES, dimensions: [] },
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

	it('names the workflows that use it, removes it, and goes to its space', async () => {
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({
			data: overview([workflow('wf_1', 'Order Sync'), workflow('wf_2', 'Lead Import')]),
			cursor: '1'
		});
		const remove = vi.spyOn(core, 'removeConnection').mockResolvedValue(undefined);

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await screen.getByTestId('remove-connection').click();

		await expect.element(screen.getByText('Remove HubSpot?')).toBeVisible();
		await expect.element(screen.getByText(/2 workflows use it/)).toBeVisible();
		const list = screen.getByTestId('remove-used-by');
		await expect
			.poll(() => [...list.element().querySelectorAll('li')].map((li) => li.textContent?.trim()))
			.toEqual(['Order Sync', 'Lead Import']);

		await screen.getByTestId('confirm-remove-connection').click();
		await expect.poll(() => remove.mock.calls.length).toBe(1);
		expect(remove).toHaveBeenCalledWith('cn_1');
		await expect.poll(() => goto.mock.calls.length).toBe(1);
		expect(goto.mock.calls[0]).toEqual([
			expect.stringContaining('marketing'),
			{ replaceState: true }
		]);
		await screen.unmount();
	});

	it('says no workflow uses it when none does', async () => {
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await screen.getByTestId('remove-connection').click();
		await expect.element(screen.getByText(/No workflow uses it/)).toBeVisible();
		await screen.unmount();
	});

	it('keeps the dialog open with the reason when removal fails', async () => {
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });
		vi.spyOn(core, 'removeConnection').mockRejectedValue(
			new ApiRequestError(500, 'INTERNAL', 'Failed to delete connection')
		);

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await screen.getByTestId('remove-connection').click();
		await screen.getByTestId('confirm-remove-connection').click();
		await expect
			.element(screen.getByRole('alert'))
			.toHaveTextContent('Failed to delete connection');
		expect(goto).not.toHaveBeenCalled();
		await screen.unmount();
	});

	it('offers no removal and no editing to a viewer', async () => {
		session.me = { ...session.me!, role: 'viewer', permissions: { 'connection:read': 'allow' } };
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await expect.element(screen.getByText('HubSpot').first()).toBeVisible();
		expect(screen.getByTestId('remove-connection').query()).toBeNull();
		expect(screen.getByTestId('edit-connection').query()).toBeNull();
		await screen.unmount();
	});

	it('reconnects a broken connection in place, not by making a new one', async () => {
		const broken = overview([]);
		broken.connection.status = 'INVALID_CREDENTIALS';
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: broken, cursor: '1' });
		const load = vi.spyOn(core, 'connection').mockResolvedValue({
			connection: {
				id: 'cn_1',
				title: 'HubSpot',
				integrationId: 'hubspot',
				status: 'INVALID_CREDENTIALS',
				updatedAt: 'v1',
				editProjection: {
					values: {},
					secretState: { api_key: { configured: true, clearable: false } },
					version: 'v1'
				}
			},
			success: true
		});
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'hubspot',
					displayName: 'HubSpot',
					formDefinition: {
						fields: {
							api_key: { type: 'string', label: 'API key', required: true, secret: true }
						}
					},
					sealedFields: ['api_key']
				}
			],
			count: 1,
			success: true
		});

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		const reconnect = screen.getByTestId('reconnect-connection');
		await expect.element(reconnect).toBeVisible();
		// A button that edits this connection, not a link to the create flow.
		expect(reconnect.element().tagName).toBe('BUTTON');
		await reconnect.click();
		await expect.element(screen.getByTestId('secret-api_key')).toBeVisible();
		expect(load).toHaveBeenCalledWith('cn_1');
		await screen.unmount();
	});

	it('shows its base URL and other settings, and only whether its key is set (SYN-981)', async () => {
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: {
				id: 'cn_1',
				title: 'Orders API Sandbox',
				integrationId: 'http_bearer',
				status: 'ACTIVE',
				updatedAt: 'v1',
				editProjection: {
					values: { base_url: 'https://httpbin.org' },
					secretState: { token: { configured: true, clearable: false } },
					version: 'v1'
				}
			},
			success: true
		});
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'http_bearer',
					displayName: 'HTTP Bearer Token',
					formDefinition: {
						fields: {
							base_url: { type: 'string', label: 'Base URL', order: 0, access: 'read_write' },
							token: { type: 'string', label: 'Token', order: 1, secret: true, access: 'write' }
						}
					},
					sealedFields: ['token']
				}
			],
			count: 1,
			success: true
		});

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await expect
			.element(screen.getByTestId('connection-setting-base_url'))
			.toHaveTextContent('https://httpbin.org');
		await expect.element(screen.getByTestId('connection-setting-token')).toHaveTextContent('Set');
		await screen.unmount();
	});

	it('tests a testable connection and says what runtara found, also when it cannot run (SYN-981)', async () => {
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: {
				id: 'cn_1',
				title: 'HubSpot',
				integrationId: 'hubspot_token',
				status: 'ACTIVE',
				updatedAt: 'v1',
				editProjection: { values: {}, secretState: {}, version: 'v1' }
			},
			success: true
		});
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'hubspot_token',
					displayName: 'HubSpot',
					testable: true,
					formDefinition: { fields: {} }
				}
			],
			count: 1,
			success: true
		});
		const test = vi
			.spyOn(core, 'testConnection')
			.mockResolvedValueOnce({
				result: 'refused',
				status: 'INVALID_CREDENTIALS',
				message: 'HubSpot refused the key.',
				providerStatus: 401,
				checkedAt: '2026-12-19T10:00:00Z',
				durationMs: 120
			})
			.mockRejectedValueOnce(
				new ApiRequestError(
					429,
					'too_soon',
					'This connection was just tested. Try again in a few seconds.'
				)
			);

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await screen.getByTestId('test-connection').click();
		await expect
			.element(screen.getByTestId('test-result-message'))
			.toHaveTextContent('HubSpot refused the key.');
		await expect
			.element(screen.getByTestId('test-result-head'))
			.toHaveTextContent('The key was refused');
		expect(test).toHaveBeenCalledWith('cn_1');

		await screen.getByTestId('test-connection').click();
		await expect
			.element(screen.getByTestId('test-result-error'))
			.toHaveTextContent('This connection was just tested. Try again in a few seconds.');
		await screen.unmount();
	});

	it('offers no Test for a type runtara cannot test (SYN-981)', async () => {
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });
		const types = vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{ integrationId: 'hubspot_token', displayName: 'HubSpot', formDefinition: { fields: {} } }
			],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: {
				id: 'cn_1',
				title: 'HubSpot',
				integrationId: 'hubspot_token',
				status: 'ACTIVE',
				updatedAt: 'v1',
				editProjection: { values: {}, secretState: {}, version: 'v1' }
			},
			success: true
		});
		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await expect.element(screen.getByTestId('edit-connection')).toBeVisible();
		await expect.poll(() => types.mock.calls.length).toBeGreaterThan(0);
		await expect.element(screen.getByTestId('test-connection')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('shows workspace name instead of em-dash in Used by for top-level workflows (SYN-984)', async () => {
		const rootWorkflow = { ...workflow('wf_root', 'Root Sync'), spaceId: 'sp_top', spacePath: '' };
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({
			data: overview([rootWorkflow]),
			cursor: '1'
		});

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		const usedBy = screen.getByTestId('used-by');
		await expect.element(usedBy).toMatchTextContent(/Acme/);
		expect(usedBy.element().textContent).not.toContain('—');
		await screen.unmount();
	});

	it('renders native TOOLS section for MCP connections with Allowed/Blocked scope, Refresh list, Test... dialog, and Edit scope handoff (F13)', async () => {
		const mcpOverview: ConnectionOverview = {
			connection: {
				id: 'cn_mcp',
				title: 'Runtara self (MCP)',
				app: 'MCP Server',
				spaceId: 'sp_mkt',
				spacePath: 'Marketing',
				tags: [],
				shares: [],
				owner: null,
				usedBy: 0,
				credentials: 'Key sealed',
				health: { tone: 'ok', text: 'Healthy' },
				needsAttention: false,
				status: 'ACTIVE',
				validUntil: null
			},
			usedBy: []
		};
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: mcpOverview, cursor: '1' });
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: {
				id: 'cn_mcp',
				title: 'Runtara self (MCP)',
				integrationId: 'mcp',
				status: 'ACTIVE',
				updatedAt: 'v1',
				editProjection: {
					values: {
						url: 'http://127.0.0.1:7001/mcp',
						auth_mode: 'none',
						tool_scope: ['list_workflows', 'read_source']
					},
					secretState: {},
					version: 'v1'
				}
			},
			success: true
		});
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'mcp',
					displayName: 'MCP Server',
					formDefinition: {
						fields: {
							url: { type: 'string', label: 'Server URL', order: 0, access: 'read_write' },
							auth_mode: { type: 'string', label: 'Auth Mode', order: 1, access: 'read_write' },
							tool_scope: { type: 'array', label: 'Tool Scope', order: 2, access: 'read_write' }
						}
					}
				}
			],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [mcpOverview.connection],
				number: 0,
				size: 200,
				totalElements: 1,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 1
			},
			cursor: '1'
		});
		const testCapSpy = vi.spyOn(core, 'testCapability').mockImplementation((_agent, capId) => {
			if (capId === 'mcp-tool-search') {
				return Promise.resolve({
					success: true,
					executionTimeMs: 24,
					output: {
						total_available: 3,
						tools: [
							{
								name: 'list_workflows',
								description: 'Lists workflows in the active space',
								inputSchema: { type: 'object', properties: {} }
							},
							{
								name: 'read_source',
								description: 'Reads Clojure workflow source and version',
								inputSchema: {
									type: 'object',
									required: ['workflow_id'],
									properties: { workflow_id: { type: 'string' } }
								}
							},
							{
								name: 'deploy_latest',
								description: 'Promotes the latest draft to live production',
								inputSchema: { type: 'object', properties: {} }
							}
						]
					}
				});
			}
			return Promise.resolve({
				success: true,
				executionTimeMs: 18,
				output: { text: 'ok', is_error: false }
			});
		});

		const screen = await render(ConnectionPage, { id: 'cn_mcp' });
		const toolsSection = screen.getByTestId('mcp-tools-section');
		await expect.element(toolsSection).toBeVisible();
		await expect.element(toolsSection).toMatchTextContent(/TOOLS · 3/);

		const rows = screen.getByTestId('mcp-tool-row');
		await expect.element(rows.nth(0)).toMatchTextContent(/list_workflows/);
		await expect.element(rows.nth(0)).toMatchTextContent(/Read/);
		await expect.element(rows.nth(0)).toMatchTextContent(/Allowed/);
		await expect.element(rows.nth(2)).toMatchTextContent(/deploy_latest/);
		await expect.element(rows.nth(2)).toMatchTextContent(/Deploy/);
		await expect.element(rows.nth(2)).toMatchTextContent(/Blocked/);
		// Initial load + tool_scope hydration should invoke mcp-tool-search only once.
		expect(testCapSpy.mock.calls.filter((c) => c[1] === 'mcp-tool-search')).toHaveLength(1);

		// Verify per-call 429 retry handles fallback search without restarting Call #1
		let fallbackCalls = 0;
		testCapSpy.mockImplementation((_agent, capId, req) => {
			if (capId === 'mcp-tool-search') {
				const query = (req as { input?: { query?: string } }).input?.query ?? '';
				if (query === '') {
					return Promise.resolve({
						success: true,
						executionTimeMs: 10,
						output: { total_available: 1, tools: [] }
					});
				}
				fallbackCalls++;
				if (fallbackCalls === 1) {
					return Promise.reject(
						new ApiRequestError(429, 'too_soon', 'Rate limit exceeded. Wait 0.05s before retrying')
					);
				}
				return Promise.resolve({
					success: true,
					executionTimeMs: 12,
					output: {
						total_available: 1,
						tools: [{ name: 'list_workflows', description: 'Lists workflows' }]
					}
				});
			}
			return Promise.resolve({ success: true, executionTimeMs: 10, output: {} });
		});
		await screen.getByTestId('mcp-tools-refresh').click();
		await expect.element(screen.getByTestId('mcp-tool-row')).toMatchTextContent(/list_workflows/);
		expect(fallbackCalls).toBe(2);

		// Never render AI Usage / Latest Evaluation on ConnectionPage
		expect(screen.getByTestId('activity-ai-strip').query()).toBeNull();

		// Refresh list calls testCapability again
		await screen.getByTestId('mcp-tools-refresh').click();
		await expect.poll(() => testCapSpy.mock.calls.length).toBeGreaterThanOrEqual(2);

		// Clicking Test... opens TestCapabilityDialog for mcp/mcp-tool-invoke
		await rows.nth(0).getByTestId('mcp-tool-test').click();
		await expect.element(screen.getByTestId('test-capability-dialog')).toBeVisible();
		await screen.getByTestId('test-capability-run').click();
		await expect.element(screen.getByTestId('test-capability-result')).toBeVisible();
		expect(testCapSpy).toHaveBeenCalledWith('mcp', 'mcp-tool-invoke', {
			connectionId: 'cn_mcp',
			input: { tool_name: 'list_workflows', args: {} }
		});
		await screen
			.getByTestId('test-capability-dialog')
			.getByRole('button', { name: 'Close' })
			.click();

		// Clicking Edit tool scope opens EditConnectionDialog
		await screen.getByTestId('mcp-edit-scope').click();
		await expect.element(screen.getByTestId('edit-title')).toBeVisible();

		await screen.unmount();
	});

	it('refetches on connection.deleted (404 -> ItemMissing) and workflow.deleted matching usedBy (P1-6)', async () => {
		const overviewSpy = vi
			.spyOn(core, 'connectionOverview')
			.mockResolvedValueOnce({ data: overview([workflow('wf_1', 'Order Sync')]), cursor: '1' })
			.mockResolvedValueOnce({ data: overview([]), cursor: '2' })
			.mockRejectedValueOnce(new ApiRequestError(404, 'not_found', 'Connection not found'));

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await expect.element(screen.getByText('Order Sync')).toBeVisible();

		liveClient.manager.handleEvent({
			cursor: '2',
			at: '2026-12-01T00:01:00Z',
			topics: ['contents-deep:sp_top'],
			type: 'workflow.deleted',
			data: { workflowId: 'wf_1' }
		});

		await expect.poll(() => overviewSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByText('No workflow uses HubSpot yet.')).toBeVisible();

		liveClient.manager.handleEvent({
			cursor: '3',
			at: '2026-12-01T00:02:00Z',
			topics: ['contents-deep:sp_top'],
			type: 'connection.deleted',
			data: { connectionId: 'cn_1' }
		});

		await expect.poll(() => overviewSpy.mock.calls.length).toBe(3);
		await expect.element(screen.getByTestId('item-missing')).toBeVisible();
		await expect.element(screen.getByText('This connection is not here.')).toBeVisible();
		await screen.unmount();
	});

	it('renders OAuth grantState details when present on connectionDetail (R4-1)', async () => {
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: {
				id: 'cn_1',
				title: 'Google Drive',
				integrationId: 'google_drive',
				status: 'ACTIVE',
				updatedAt: 'v1',
				editProjection: { values: {}, secretState: {}, version: 'v1' },
				grantState: {
					hasAccessToken: true,
					hasRefreshToken: true,
					authorizedAt: '2026-12-01T10:00:00Z',
					tokenExpiresAt: '2026-12-01T11:00:00Z'
				}
			},
			success: true
		});
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'google_drive',
					displayName: 'Google Drive',
					oauthConfig: { authorizationUrl: 'https://accounts.google.com/o/oauth2/v2/auth' },
					formDefinition: { fields: {} }
				}
			],
			count: 1,
			success: true
		});

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await expect.element(screen.getByTestId('connection-grant-state')).toBeVisible();
		await expect.element(screen.getByTestId('grant-access-token')).toHaveTextContent('Present');
		await expect
			.element(screen.getByTestId('grant-refresh-token'))
			.toHaveTextContent('Present (auto-renews)');
		await expect.element(screen.getByTestId('grant-authorized-at')).toBeVisible();
		await expect.element(screen.getByTestId('grant-token-expires-at')).toBeVisible();
		await screen.unmount();
	});

	it('hides Test button from viewers even when connection is testable (R5-4)', async () => {
		session.me = { ...session.me!, role: 'viewer', permissions: { 'connection:read': 'allow' } };
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: {
				id: 'cn_1',
				title: 'HubSpot',
				integrationId: 'hubspot_token',
				status: 'ACTIVE',
				updatedAt: 'v1',
				editProjection: { values: {}, secretState: {}, version: 'v1' }
			},
			success: true
		});
		const typesSpy = vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'hubspot_token',
					displayName: 'HubSpot',
					testable: true,
					formDefinition: { fields: {} }
				}
			],
			count: 1,
			success: true
		});

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await expect.poll(() => typesSpy.mock.calls.length).toBeGreaterThan(0);
		await expect.element(screen.getByText('HubSpot').first()).toBeVisible();
		expect(screen.getByTestId('test-connection').query()).toBeNull();
		await screen.unmount();
	});

	it('renders rateLimitConfig and rateLimitStats when present on connectionDetail (M2c)', async () => {
		vi.spyOn(core, 'connectionOverview').mockResolvedValue({ data: overview([]), cursor: '1' });
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: {
				id: 'cn_1',
				title: 'HubSpot',
				integrationId: 'hubspot_token',
				status: 'ACTIVE',
				updatedAt: 'v1',
				editProjection: { values: {}, secretState: {}, version: 'v1' },
				rateLimitConfig: {
					requestsPerSecond: 25,
					burstSize: 50,
					retryOnLimit: true,
					maxRetries: 4,
					maxWaitMs: 12000
				},
				rateLimitStats: {
					interval: '24h',
					totalRequests: 1200,
					rateLimitedCount: 15,
					retryCount: 12,
					rateLimitedPercent: 1.25
				}
			},
			success: true
		});
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{ integrationId: 'hubspot_token', displayName: 'HubSpot', formDefinition: { fields: {} } }
			],
			count: 1,
			success: true
		});

		const screen = await render(ConnectionPage, { id: 'cn_1' });
		await expect.element(screen.getByTestId('connection-rate-limits')).toBeVisible();
		await expect.element(screen.getByTestId('rate-limit-rps')).toHaveTextContent('25');
		await expect.element(screen.getByTestId('rate-limit-burst')).toHaveTextContent('50');
		await expect
			.element(screen.getByTestId('rate-limit-retry'))
			.toHaveTextContent('Yes (up to 4 retries, 12000 ms max wait)');
		await expect
			.element(screen.getByTestId('rate-limit-stats'))
			.toHaveTextContent('1200 requests · 15 rate-limited (1.3%) · 12 retries');
		await screen.unmount();
	});
});
