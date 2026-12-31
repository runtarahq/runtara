import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { core, live as liveApi, management, onboarding } from '#lib/api/client.js';
import type { SetupState } from '#lib/api/types.js';
import { app, reloadSpaces } from '#lib/app/app.svelte.js';
import { notices } from '#lib/app/notices.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import SetupFlow from './SetupFlow.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>();

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args),
	beforeNavigate: vi.fn()
}));

function makeSetup(overrides: Partial<SetupState> = {}): SetupState {
	return {
		page: 1,
		areas: [],
		somethingElse: '',
		company: { name: '', description: '' },
		structure: null,
		finished: false,
		...overrides
	};
}

// A workspace with no dimensions yet: its structure is still open.
async function unorganised() {
	vi.spyOn(core, 'spaces').mockResolvedValue({
		data: {
			spaces: [
				{
					id: 'sp_top',
					name: 'Acme',
					slug: 'acme',
					parentId: null,
					dimensionId: null,
					path: [],
					icon: null,
					createdAt: '2026-11-27T00:00:00Z'
				}
			],
			dimensions: []
		},
		cursor: '1'
	});
	await reloadSpaces();
}

describe('SetupFlow (onboarding)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(() => {
		vi.restoreAllMocks();
		mockGoto.mockReset();
		mockGoto.mockResolvedValue(undefined);
		notices.length = 0;
		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
		session.me = {
			org_id: 't1',
			user_id: 'u1',
			email: 'owner@acme.example',
			name: 'Owner',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		app.workspace = {
			tenantId: 't1',
			name: 'Workspace',
			description: '',
			topSpaceId: 'sp_top',
			timeZone: 'Europe/Berlin',
			host: 'https://acme.runtara.com',
			me: { id: 'u1', name: 'Owner', initials: 'OW', teamIds: [] }
		};
		app.setup = makeSetup();
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: {
				spaces: [
					{
						id: 'sp_top',
						name: 'Acme',
						slug: 'acme',
						parentId: null,
						dimensionId: null,
						path: [],
						icon: null,
						createdAt: '2026-11-27T00:00:00Z'
					},
					{
						id: 'sp_ops',
						name: 'Operations',
						slug: 'operations',
						parentId: 'sp_top',
						dimensionId: 'dim_fn',
						path: [],
						icon: null,
						createdAt: '2026-11-27T00:00:00Z'
					}
				],
				dimensions: [
					{
						id: 'dim_fn',
						key: 'function',
						name: 'Function',
						noun: 'team',
						noneLabel: 'No function',
						position: 0
					}
				]
			},
			cursor: '1'
		});
		vi.spyOn(onboarding, 'patchSetup').mockImplementation((patch) => {
			const next = { ...app.setup!, ...patch };
			app.setup = next;
			return Promise.resolve({ data: next, cursor: '2' });
		});
		vi.spyOn(onboarding, 'aiTool').mockResolvedValue({
			data: {
				tool: null,
				status: 'none',
				mcpAddress: 'https://acme.runtara.com/mcp',
				connectedAt: null
			},
			cursor: '2'
		});
	});

	afterEach(() => {
		liveClient.stop();
	});

	it('reopened for one step from Settings, shows no setup progress', async () => {
		app.setup = makeSetup({ page: 7, finished: true });
		const screen = await render(SetupFlow, { startPage: 7, back: '/settings' });
		await expect.element(screen.getByRole('heading', { level: 1 })).toBeVisible();
		await expect
			.element(screen.getByRole('progressbar', { name: 'Setup' }))
			.not.toBeInTheDocument();
		await screen.unmount();
	});

	it('names its stages, reserves two heading lines, goes from goals to company, and focuses the heading', async () => {
		const screen = await render(SetupFlow, { startPage: 1, back: null });
		const bar = screen.getByRole('progressbar', { name: 'Setup' });
		await expect.element(bar).toHaveAttribute('aria-valuemax', '5');
		await expect.element(bar).toHaveAttribute('aria-valuetext', 'Goals, 1 of 5');
		expect(
			screen
				.getByTestId('setup-stage')
				.elements()
				.map((e) => e.textContent?.trim())
		).toEqual(['Goals', 'Company', 'Spaces', 'Team', 'Your AI tools']);

		const heading1 = screen.getByRole('heading', { level: 1 });
		expect(heading1.element().classList.contains('min-h-two-lines')).toBe(true);

		await screen.getByTestId('setup-primary').click();
		const heading2 = screen.getByRole('heading', {
			level: 1,
			name: 'Tell us about your company.'
		});
		await expect.element(heading2).toBeVisible();
		await expect.poll(() => document.activeElement).toBe(heading2.element());
		await expect.element(bar).toHaveAttribute('aria-valuetext', 'Company, 2 of 5');
	});

	it('a setup saved on the dropped promises page opens on the company page', async () => {
		app.setup = makeSetup({ page: 2 });
		const screen = await render(SetupFlow, { startPage: null, back: null });
		await expect
			.element(screen.getByRole('heading', { level: 1, name: 'Tell us about your company.' }))
			.toBeVisible();
		await screen.getByTestId('setup-back').click();
		await expect
			.element(screen.getByRole('heading', { level: 1, name: 'What should Runtara help with?' }))
			.toBeVisible();
		await screen.unmount();
	});

	it('Page 3 requires company name, updates "What does <name> do?" live, and patches setup + workspace', async () => {
		app.setup = makeSetup({ page: 3 });
		const screen = await render(SetupFlow, { startPage: 3, back: null });

		const primary = screen.getByTestId('setup-primary');
		await expect.element(primary).toBeDisabled();
		await expect.element(primary).toHaveTextContent('Name your company');
		await expect.element(page.getByText('What does your company do?')).toBeVisible();

		await screen.getByTestId('company-name').fill('Acme');
		await expect.element(page.getByText('What does Acme do?')).toBeVisible();
		await expect.element(primary).toBeEnabled();
		await expect.element(primary).toHaveTextContent('Next');

		await screen.getByTestId('company-description').fill('Outdoor gear across DACH.');
		await primary.click();

		expect(onboarding.patchSetup).toHaveBeenCalledWith({
			page: 4,
			company: { name: 'Acme', description: 'Outdoor gear across DACH.' }
		});
		await expect
			.element(screen.getByRole('heading', { name: 'How is your work organised?' }))
			.toBeVisible();
		expect(app.workspace?.name).toBe('Acme');
		expect(app.workspace?.description).toBe('Outdoor gear across DACH.');
	});

	it('Page 4 chooses with arrows without going on, and Next on Start clean skips to Page 6', async () => {
		await unorganised();
		vi.spyOn(onboarding, 'createOrganisation').mockResolvedValue({
			data: { spaces: [], dimensions: [] },
			cursor: '3'
		});
		app.setup = makeSetup({ page: 4, company: { name: 'Acme', description: '' } });
		const screen = await render(SetupFlow, { startPage: 4, back: null });

		const firstRadio = screen.getByTestId('structure-team');
		await expect.element(firstRadio).toHaveAttribute('tabindex', '0');
		firstRadio.element().focus();
		await userEvent.keyboard('{End}');
		const cleanRadio = screen.getByTestId('structure-clean');
		await expect.poll(() => document.activeElement).toBe(cleanRadio.element());

		await expect.element(cleanRadio).toHaveAttribute('aria-checked', 'true');
		await cleanRadio.click();
		// Choosing is not going on: nothing is created until Next.
		await expect
			.element(screen.getByRole('heading', { name: 'How is your work organised?' }))
			.toBeVisible();
		expect(onboarding.createOrganisation).not.toHaveBeenCalled();
		await screen.getByTestId('setup-primary').click();
		await expect.element(screen.getByRole('heading', { name: 'Invite your team.' })).toBeVisible();
		await expect.element(screen.getByTestId('setup-invite-space')).not.toBeInTheDocument();
	});

	it('Page 6 sends invitations at once, keeps what was skipped in the box, withdraws, and Later moves on', async () => {
		await reloadSpaces();
		app.setup = makeSetup({
			page: 6,
			company: { name: 'Acme', description: '' },
			structure: 'team'
		});
		const sent = {
			id: 'inv_1',
			email: 'mia@acme.example',
			role: 'member' as const,
			spaceId: null,
			invitedAt: '2026-12-01T00:00:00Z',
			invitedBy: 'u1',
			expiresAt: '2026-12-08T00:00:00Z',
			link: 'https://app.example/invitations/accept?tenant=t1&token=abc',
			emailed: false
		};
		const invite = vi.spyOn(management, 'invite').mockResolvedValue({
			invitations: [sent],
			skipped: [{ email: 'not-an-email', reason: 'invalid' }]
		});
		const revoke = vi.spyOn(management, 'revokeInvitation').mockResolvedValue(undefined);
		const screen = await render(SetupFlow, { startPage: 6, back: null });

		await expect
			.element(screen.getByTestId('setup-primary'))
			.toHaveTextContent('Add someone first');
		await expect.element(screen.getByTestId('setup-invite-space')).toBeVisible();

		await screen.getByTestId('setup-invite-emails').fill('mia@acme.example, not-an-email');
		await screen.getByTestId('setup-invite-add').click();
		expect(invite).toHaveBeenCalledWith({
			emails: ['mia@acme.example', 'not-an-email'],
			role: 'member',
			spaceId: null
		});
		await expect.element(page.getByText('not-an-email is not an email address.')).toBeVisible();
		await expect.element(screen.getByTestId('setup-invite-emails')).toHaveValue('not-an-email');
		await expect.element(screen.getByText('INVITATIONS · 1')).toBeVisible();
		await expect.element(screen.getByTestId('setup-copy-link')).toBeVisible();
		await expect
			.poll(() => screen.getByTestId('setup-invite-status').element().textContent)
			.toContain('Not emailed');
		await expect.element(screen.getByTestId('setup-unsent')).toBeVisible();
		await expect.element(screen.getByTestId('setup-primary')).toHaveTextContent('Next');

		await screen
			.getByRole('button', { name: 'Withdraw the invitation to mia@acme.example' })
			.click();
		expect(revoke).toHaveBeenCalledWith('inv_1');
		await expect
			.element(screen.getByTestId('setup-primary'))
			.toHaveTextContent('Add someone first');

		await screen.getByTestId('setup-later').click();
		await expect
			.element(screen.getByRole('heading', { name: 'Connect your AI tools.' }))
			.toBeVisible();
	});

	it('Page 6 offers a new link atomically via renewInvitation for an invitation whose link is no longer shown', async () => {
		await reloadSpaces();
		app.setup = makeSetup({
			page: 6,
			company: { name: 'Acme', description: '' },
			structure: 'team'
		});
		const waiting = {
			id: 'inv_old',
			email: 'mia@acme.example',
			role: 'viewer' as const,
			spaceId: 'sp_ops',
			invitedAt: '2026-12-01T00:00:00Z',
			invitedBy: 'u1',
			expiresAt: '2026-12-08T00:00:00Z'
		};
		vi.spyOn(management, 'people').mockResolvedValue({ members: [], invitations: [waiting] });
		const revoke = vi.spyOn(management, 'revokeInvitation');
		const invite = vi.spyOn(management, 'invite');
		const renew = vi.spyOn(management, 'renewInvitation').mockResolvedValue({
			...waiting,
			id: 'inv_new',
			link: 'https://app.example/accept?token=new',
			emailed: false
		});
		const screen = await render(SetupFlow, { startPage: 6, back: null });
		await expect
			.poll(() => screen.getByTestId('setup-invite-status').element().textContent)
			.toContain('Waiting');
		await screen.getByTestId('setup-new-link').click();
		expect(renew).toHaveBeenCalledWith('inv_old');
		expect(revoke).not.toHaveBeenCalled();
		expect(invite).not.toHaveBeenCalled();
		await expect.element(screen.getByTestId('setup-copy-link')).toBeVisible();
		await expect.element(screen.getByTestId('setup-unsent')).toBeVisible();
		await screen.unmount();
	});

	it('Page 7 can be finished without picking an AI tool', async () => {
		vi.spyOn(onboarding, 'aiTool').mockResolvedValue({
			data: {
				tool: null,
				status: 'none',
				mcpAddress: 'https://acme.runtara.com/mcp',
				connectedAt: null
			},
			cursor: '4'
		});
		vi.spyOn(onboarding, 'finishSetup').mockResolvedValue({
			data: makeSetup({ page: 7, finished: true }),
			cursor: '5'
		});
		app.setup = makeSetup({ page: 7 });
		const screen = await render(SetupFlow, { startPage: 7, back: null });
		const primary = screen.getByTestId('setup-primary');
		await expect.element(primary).toHaveTextContent('Finish setup');
		await expect.element(primary).toBeEnabled();

		await primary.click();
		expect(onboarding.finishSetup).toHaveBeenCalledTimes(1);
		expect(mockGoto).toHaveBeenCalledWith('/');
	});

	it('Page 6 keeps the typed emails when the invitations cannot be sent', async () => {
		await reloadSpaces();
		app.setup = makeSetup({
			page: 6,
			company: { name: 'Acme', description: '' },
			structure: 'team'
		});
		vi.spyOn(management, 'invite').mockRejectedValueOnce(new Error('Network error'));

		const screen = await render(SetupFlow, { startPage: 6, back: null });
		const input = screen.getByTestId('setup-invite-emails');
		await input.fill('valid@acme.example, bad-email');
		await screen.getByTestId('setup-invite-add').click();

		await expect.element(screen.getByRole('alert').first()).toBeVisible();
		await expect.element(input).toHaveValue('valid@acme.example, bad-email');
		await expect.element(screen.getByTestId('ready-to-send')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('Page 5 builds the two-dimension example from the chips on the page', async () => {
		await unorganised();
		app.setup = makeSetup({
			page: 5,
			company: { name: 'Acme', description: '' },
			structure: 'team_region'
		});
		const dim = (key: string, label: string, values: string[]) => ({
			key,
			name: label,
			label,
			noun: key,
			noneLabel: `No ${key}`,
			values
		});
		vi.spyOn(onboarding, 'suggestion').mockResolvedValue({
			data: {
				structure: 'team_region',
				dimensions: [
					dim('function', 'Teams', ['Sales', 'Finance']),
					dim('region', 'Regions', ['DACH', 'Nordics'])
				],
				note: 'you can look at Finance in DACH, or all of DACH'
			},
			cursor: '2'
		});
		const screen = await render(SetupFlow, { startPage: 5, back: null });
		await expect
			.element(screen.getByTestId('suggestion-note'))
			.toHaveTextContent('You can look at Sales in DACH, or all of DACH.');
		await screen.getByRole('button', { name: 'Remove DACH' }).click();
		await expect
			.element(screen.getByTestId('suggestion-note'))
			.toHaveTextContent('You can look at Sales in Nordics, or all of Nordics.');
		await screen.unmount();
	});

	it('Page 5 edits structure suggestion chips (remove, add, duplicate error, empty disable) and submits createOrganisation', async () => {
		await unorganised();
		app.setup = makeSetup({
			page: 5,
			company: { name: 'Acme', description: '' },
			structure: 'team'
		});
		vi.spyOn(onboarding, 'suggestion').mockResolvedValue({
			data: {
				structure: 'team',
				dimensions: [
					{
						key: 'function',
						name: 'Function',
						label: 'Teams',
						noun: 'team',
						noneLabel: 'No function',
						values: ['Sales', 'Marketing']
					}
				],
				note: 'each team gets its own space'
			},
			cursor: '2'
		});
		const createOrgSpy = vi
			.spyOn(onboarding, 'createOrganisation')
			.mockRejectedValueOnce(new Error('Create failed'))
			.mockResolvedValueOnce({ data: { spaces: [], dimensions: [] }, cursor: '3' });

		const screen = await render(SetupFlow, { startPage: 5, back: null });
		await expect.element(screen.getByTestId('dimension-function')).toBeVisible();
		await expect
			.element(screen.getByTestId('suggestion-note'))
			.toHaveTextContent('Each team gets its own space.');

		// Remove chip
		await screen.getByRole('button', { name: 'Remove Sales' }).click();
		await expect
			.element(screen.getByRole('button', { name: 'Remove Sales' }))
			.not.toBeInTheDocument();

		// Add chip with Enter
		const addInput = screen.getByTestId('add-function');
		await addInput.fill('Operations');
		await userEvent.keyboard('{Enter}');
		await expect.element(screen.getByRole('button', { name: 'Remove Operations' })).toBeVisible();
		await expect.element(addInput).toHaveValue('');

		// Case-insensitive duplicate shows role="alert"
		await addInput.fill('operations');
		await userEvent.keyboard('{Enter}');
		await expect
			.element(screen.getByRole('alert'))
			.toHaveTextContent('Operations is already here.');

		// Empty dimensions disables Looks right
		await screen.getByRole('button', { name: 'Remove Marketing' }).click();
		await screen.getByRole('button', { name: 'Remove Operations' }).click();
		const primary = screen.getByTestId('setup-primary');
		await expect.element(primary).toBeDisabled();

		// Re-add and submit (error then success -> Page 6)
		await addInput.fill('Finance');
		await userEvent.keyboard('{Enter}');
		await expect.element(primary).toBeEnabled();

		await primary.click();
		await expect
			.element(screen.getByRole('alert'))
			.toHaveTextContent('The spaces could not be created.');

		await primary.click();
		expect(createOrgSpy).toHaveBeenLastCalledWith({
			structure: 'team',
			dimensions: [
				{
					key: 'function',
					name: 'Function',
					noun: 'team',
					noneLabel: 'No function',
					values: ['Finance']
				}
			]
		});
		await expect.element(screen.getByRole('heading', { name: 'Invite your team.' })).toBeVisible();
		expect(core.spaces).toHaveBeenCalled();
		await screen.unmount();
	});

	it('Page 5, once the spaces exist, shows them and creates only what is added', async () => {
		await reloadSpaces();
		app.setup = makeSetup({
			page: 5,
			company: { name: 'Acme', description: '' },
			structure: 'team'
		});
		const suggestion = vi.spyOn(onboarding, 'suggestion');
		const createOrg = vi.spyOn(onboarding, 'createOrganisation');
		const createSpace = vi.spyOn(core, 'createSpace').mockResolvedValue({
			data: {
				id: 'sp_fs',
				name: 'Field Service',
				slug: 'field-service',
				parentId: 'sp_top',
				dimensionId: 'dim_fn',
				path: [],
				icon: null,
				createdAt: '2026-12-02T00:00:00Z'
			},
			cursor: '3'
		});
		const screen = await render(SetupFlow, { startPage: 5, back: null });
		await expect.element(screen.getByRole('heading', { name: 'Your spaces.' })).toBeVisible();
		await expect.element(screen.getByTestId('chip')).toHaveTextContent('Operations');
		const primary = screen.getByTestId('setup-primary');
		await expect.element(primary).toHaveTextContent('Next');

		const add = screen.getByTestId('add-existing');
		await add.fill('operations');
		await userEvent.keyboard('{Enter}');
		await expect
			.element(screen.getByRole('alert'))
			.toHaveTextContent('Operations is already here.');
		await add.fill('Field Service');
		await userEvent.keyboard('{Enter}');
		await expect
			.poll(() => screen.getByTestId('chip-new').element().textContent)
			.toContain('Field Service');
		await expect.element(primary).toHaveTextContent('Add 1 space');

		await primary.click();
		expect(createSpace).toHaveBeenCalledWith({
			name: 'Field Service',
			parentId: 'sp_top',
			dimensionId: 'dim_fn'
		});
		await expect.element(screen.getByRole('heading', { name: 'Invite your team.' })).toBeVisible();
		expect(suggestion).not.toHaveBeenCalled();
		expect(createOrg).not.toHaveBeenCalled();
		await screen.unmount();
	});

	it('Page 7 selects AI tool, copies MCP address, shows the live status, and returns to ?back=/', async () => {
		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: { writeText }
		});
		const waitingTool = {
			tool: 'claude' as const,
			status: 'waiting' as const,
			mcpAddress: 'https://acme.runtara.com/mcp',
			connectedAt: null
		};
		const connectedTool = {
			...waitingTool,
			status: 'connected' as const,
			connectedAt: '2026-11-27T12:00:00Z'
		};
		const aiToolSpy = vi.spyOn(onboarding, 'aiTool').mockResolvedValue({
			data: {
				tool: null,
				status: 'none',
				mcpAddress: 'https://acme.runtara.com/mcp',
				connectedAt: null
			},
			cursor: '2'
		});
		vi.spyOn(onboarding, 'setAiTool').mockImplementation(() => {
			aiToolSpy.mockResolvedValue({ data: waitingTool, cursor: '3' });
			return Promise.resolve({ data: waitingTool, cursor: '3' });
		});
		const finishSpy = vi.spyOn(onboarding, 'finishSetup').mockResolvedValue({
			data: makeSetup({ page: 7, finished: true }),
			cursor: '4'
		});

		app.setup = makeSetup({ page: 7 });
		const screen = await render(SetupFlow, { startPage: 7, back: '/' });

		const primary = screen.getByTestId('setup-primary');
		await expect.element(primary).toHaveTextContent('Done');
		await expect.element(primary).toBeEnabled();
		await expect.element(screen.getByRole('link', { name: 'Back' })).toHaveAttribute('href', '/');

		await screen.getByTestId('tool-claude').click();
		await expect.element(screen.getByTestId('connect-how')).toBeVisible();
		await expect
			.element(screen.getByTestId('tool-status'))
			.toHaveTextContent('Waiting for Claude…');
		await expect.element(primary).toBeEnabled();

		await screen.getByRole('button', { name: 'Copy' }).click();
		expect(writeText).toHaveBeenCalledWith('https://acme.runtara.com/mcp');
		await expect.element(screen.getByRole('button', { name: 'Copied' })).toBeVisible();

		liveClient.manager.handleEvent({
			cursor: '5',
			type: 'onboarding.ai_tool.connected',
			at: '2026-11-27T12:00:00Z',
			topics: ['onboarding:ai-tool'],
			data: { state: connectedTool }
		});
		await expect
			.element(screen.getByTestId('tool-status'))
			.toHaveTextContent('Claude is connected.');

		await primary.click();
		expect(finishSpy).toHaveBeenCalledTimes(1);
		expect(core.spaces).toHaveBeenCalled();
		expect(mockGoto).toHaveBeenCalledWith('/');
		await screen.unmount();
	});
});
