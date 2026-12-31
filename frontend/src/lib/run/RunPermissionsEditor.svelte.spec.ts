import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../routes/layout.css';
import { core } from '#lib/api/client.js';
import type { Dimension, RunPermissions, Space } from '#lib/api/types.js';
import { SpaceTree } from '#lib/domain/tree.js';
import RunPermissionsEditor from './RunPermissionsEditor.svelte';
import ScopeRuleEditor from './ScopeRuleEditor.svelte';

const DIMENSIONS: Dimension[] = [
	{
		id: 'dim_fn',
		key: 'function',
		name: 'Function',
		noun: 'function',
		noneLabel: 'No function',
		position: 0
	},
	{
		id: 'dim_tag',
		key: 'tag',
		name: 'Tag',
		noun: 'tag',
		noneLabel: 'No tag',
		position: 1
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
	},
	{
		id: 'sp_ops',
		name: 'Operations',
		slug: 'operations',
		parentId: 'sp_top',
		dimensionId: 'dim_fn',
		path: [{ id: 'sp_top', name: 'Runtara Demo', slug: 'runtara-demo' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	},
	{
		id: 'sp_ai_tool',
		name: 'ai-tool',
		slug: 'ai-tool',
		parentId: 'sp_top',
		dimensionId: 'dim_tag',
		path: [{ id: 'sp_top', name: 'Runtara Demo', slug: 'runtara-demo' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

const TREE = new SpaceTree(SPACES, DIMENSIONS);

const WORKFLOWS = [
	{ id: 'wf_1', name: 'Lookup Customer', spaceId: 'sp_ops', tags: ['sp_ai_tool'] },
	{ id: 'wf_2', name: 'Price Approval', spaceId: 'sp_ops', tags: ['sp_ai_tool'] },
	{ id: 'wf_3', name: 'Nightly Billing', spaceId: 'sp_ops', tags: [] }
];

const CONNECTIONS = [
	{ id: 'cn_1', name: 'Local llama', spaceId: 'sp_top', tags: [] },
	{ id: 'cn_2', name: 'RustFS', spaceId: 'sp_ops', tags: [] }
];

describe('RunPermissionsEditor (F5)', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.spyOn(core, 'workflows').mockResolvedValue({ data: { content: [] } } as never);
		vi.spyOn(core, 'connections').mockResolvedValue({ data: { content: [] } } as never);
	});

	it('toggles between Whole workspace and Narrowed, initializing AI agent preset with match counts', async () => {
		let current: RunPermissions | null = null;
		const screen = await render(RunPermissionsEditor, {
			value: null,
			onchange: (v: RunPermissions | null) => {
				current = v;
			},
			tree: TREE,
			workflows: WORKFLOWS,
			connections: CONNECTIONS
		});

		await expect.element(screen.getByTestId('permissions-summary')).not.toBeInTheDocument();

		await screen.getByRole('radio', { name: 'Narrowed' }).click();
		await expect.element(screen.getByTestId('permissions-summary')).toBeVisible();
		await expect.element(screen.getByTestId('permissions-preset')).toHaveValue('ai_agent');
		await expect.element(screen.getByTestId('start-matches')).toHaveTextContent('matches 2');
		await expect
			.element(screen.getByTestId('permissions-summary-start'))
			.toMatchTextContent(/Only tag ai-tool/);
		expect(current).toEqual({
			start: { allow: { tags: ['sp_ai_tool'] } },
			connections: 'declared',
			publicHttp: 'none',
			signal: 'lineage',
			control: 'children',
			reads: 'lineage'
		});

		await screen.getByTestId('permissions-preset').selectOptions('isolated_readonly');
		expect(current).toEqual({
			start: { allow: {} },
			connections: 'declared',
			publicHttp: 'none',
			signal: 'none',
			control: 'none',
			reads: 'lineage'
		});

		await screen.getByRole('radio', { name: 'Whole workspace' }).click();
		expect(current).toBeNull();
		await expect.element(screen.getByTestId('permissions-summary')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('edits all 6 domains including ScopeRuleEditor allow/deny and allowHosts', async () => {
		let current: RunPermissions | null = {
			start: { allow: { tags: ['sp_ai_tool'] } },
			connections: 'declared',
			publicHttp: 'none',
			signal: 'lineage',
			control: 'children',
			reads: 'lineage'
		};

		const screen = await render(RunPermissionsEditor, {
			value: current,
			onchange: (v: RunPermissions | null) => {
				current = v;
			},
			tree: TREE,
			workflows: WORKFLOWS,
			connections: CONNECTIONS
		});

		await screen.getByTestId('permissions-edit-toggle').click();
		await expect.element(screen.getByTestId('permissions-fields')).toBeVisible();

		// Exclude wf_2 via deny in start ScopeRuleEditor
		await screen.getByTestId('toggle-scope-deny').click();
		await screen.getByTestId('deny-item-wf_2').click();
		await expect.element(screen.getByTestId('start-matches')).toHaveTextContent('matches 1');
		expect(current?.start).toEqual({
			allow: { tags: ['sp_ai_tool'] },
			deny: { ids: ['wf_2'] }
		});

		// Connections -> Scope rule -> allow cn_1
		await screen.getByTestId('perm-connections-select').selectOptions('rule');
		await screen.getByTestId('allow-item-cn_1').click();
		await expect.element(screen.getByTestId('conn-matches')).toHaveTextContent('matches 1');

		// Public HTTP -> Allowlist hosts
		await screen.getByTestId('perm-http-select').selectOptions('hosts');
		await screen.getByTestId('perm-http-hosts').fill('api.stripe.com, hooks.slack.com');
		expect(current?.publicHttp).toEqual({ allowHosts: ['api.stripe.com', 'hooks.slack.com'] });

		// Signals -> Lineage + action keys
		await screen.getByTestId('perm-signal-select').selectOptions('custom');
		await screen.getByTestId('perm-signal-keys').fill('approve-refund');
		expect(current?.signal).toEqual({ lineage: true, actionKeys: ['approve-refund'] });

		// Control & Reads
		await screen.getByTestId('perm-control-select').selectOptions('none');
		await screen.getByTestId('perm-reads-select').selectOptions('tenant');
		expect(current?.control).toBe('none');
		expect(current?.reads).toBe('tenant');

		await screen.unmount();
	});

	it('formats { all: [...] } chained rules and counts matches across every rule in the chain', async () => {
		const screen = await render(RunPermissionsEditor, {
			value: {
				start: {
					all: [
						{ allow: { tags: ['sp_ai_tool'] } },
						{ allow: { spaces: ['sp_ops'] }, deny: { ids: ['wf_2'] } }
					]
				},
				connections: {
					all: [{ allow: { spaces: ['sp_ops'] } }, { allow: { ids: ['cn_2'] } }]
				}
			},
			tree: TREE,
			workflows: WORKFLOWS,
			connections: CONNECTIONS
		});

		await expect
			.element(screen.getByTestId('permissions-summary-start'))
			.toMatchTextContent(/Must match all 2 rules/);
		await expect.element(screen.getByTestId('start-matches')).toHaveTextContent('matches 1');
		await expect
			.element(screen.getByTestId('permissions-summary-connections'))
			.toMatchTextContent(/Must match all 2 rules/);
		await expect.element(screen.getByTestId('conn-matches')).toHaveTextContent('matches 1');

		await screen.unmount();
	});

	it('shows None and matches 0 when allow is omitted and deny is non-empty', async () => {
		const editor = await render(RunPermissionsEditor, {
			value: {
				start: { deny: { ids: ['wf_1'] } },
				connections: { allow: {}, deny: { ids: ['cn_1'] } }
			},
			tree: TREE,
			workflows: WORKFLOWS,
			connections: CONNECTIONS
		});

		await expect
			.element(editor.getByTestId('permissions-summary-start'))
			.toMatchTextContent(/None/);
		await expect.element(editor.getByTestId('start-matches')).toHaveTextContent('matches 0');
		await expect
			.element(editor.getByTestId('permissions-summary-connections'))
			.toMatchTextContent(/None/);
		await expect.element(editor.getByTestId('conn-matches')).toHaveTextContent('matches 0');
		await editor.unmount();

		const scopeRule = await render(ScopeRuleEditor, {
			kind: 'workflow',
			value: { deny: { ids: ['wf_1'] } },
			tree: TREE,
			items: WORKFLOWS,
			allowAllByDefault: true
		});

		await expect
			.element(scopeRule.getByTestId('scope-rule-matches'))
			.toHaveTextContent('matches 0 workflows');
		await scopeRule.unmount();
	});
});
