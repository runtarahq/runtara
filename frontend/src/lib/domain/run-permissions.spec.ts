import { describe, expect, it } from 'vitest';
import {
	compactPermissionsSummary,
	describeRunPermissions,
	isNarrowedPermissions,
	permissionRefusal,
	referencedConnectionIds,
	unwrapScopeRules
} from './run-permissions';

describe('isNarrowedPermissions', () => {
	it('treats null, empty, and all-default permissions as unrestricted', () => {
		expect(isNarrowedPermissions(null)).toBe(false);
		expect(isNarrowedPermissions(undefined)).toBe(false);
		expect(isNarrowedPermissions({})).toBe(false);
		expect(
			isNarrowedPermissions({
				start: 'any',
				signal: 'any',
				control: 'children',
				connections: 'any',
				publicHttp: 'any',
				reads: 'tenant'
			})
		).toBe(false);
		expect(isNarrowedPermissions({ start: { all: [] }, connections: { all: [] } })).toBe(false);
	});

	it('detects narrowing on every domain', () => {
		expect(isNarrowedPermissions({ start: { allow: { tags: ['ai-tool'] } } })).toBe(true);
		expect(isNarrowedPermissions({ connections: 'declared' })).toBe(true);
		expect(isNarrowedPermissions({ connections: { allow: { ids: ['c1'] } } })).toBe(true);
		expect(isNarrowedPermissions({ publicHttp: 'none' })).toBe(true);
		expect(isNarrowedPermissions({ publicHttp: { allowHosts: ['api.example.com'] } })).toBe(true);
		expect(isNarrowedPermissions({ signal: 'lineage' })).toBe(true);
		expect(isNarrowedPermissions({ control: 'none' })).toBe(true);
		expect(isNarrowedPermissions({ reads: 'lineage' })).toBe(true);
	});
});

describe('describeRunPermissions', () => {
	it('formats space/tag/id rules with resolved names and stacked rule chains', () => {
		const spaces = new Map([
			['sp_support', 'Support'],
			['sp_billing', 'Billing']
		]);
		const rows = describeRunPermissions(
			{
				start: {
					all: [
						{ allow: { spaces: ['sp_support'], tags: ['ai-tool'] } },
						{ deny: { spaces: ['sp_billing'] } }
					]
				},
				connections: {
					allow: { spaces: ['sp_support'] },
					deny: { tags: ['billing'] }
				},
				publicHttp: 'none',
				signal: { lineage: true, actionKeys: ['approve-refund'] },
				control: 'none',
				reads: 'lineage'
			},
			{ spaceName: (id) => spaces.get(id) }
		);

		expect(rows).toEqual([
			{
				key: 'start',
				label: 'Child workflows',
				summary: 'Must match all 2 rules',
				details: ['Only space Support, tag ai-tool', 'None'],
				narrowed: true
			},
			{
				key: 'connections',
				label: 'Connections',
				summary: 'Only space Support; except tag billing',
				narrowed: true
			},
			{
				key: 'publicHttp',
				label: 'Public HTTP',
				summary: 'Blocked',
				narrowed: true
			},
			{
				key: 'signal',
				label: 'Signals',
				summary: 'Lineage and action key approve-refund',
				narrowed: true
			},
			{
				key: 'control',
				label: 'Child control',
				summary: 'Blocked',
				narrowed: true
			},
			{
				key: 'reads',
				label: 'Reads',
				summary: "This run's lineage only",
				narrowed: true
			}
		]);
	});

	it('formats declared connections, host allowlists, and empty allow rules', () => {
		const rows = describeRunPermissions({
			start: { allow: {} },
			connections: 'declared',
			publicHttp: { allowHosts: ['api.stripe.com', 'hooks.slack.com'] },
			signal: 'none',
			control: 'children',
			reads: 'tenant'
		});

		expect(rows.find((r) => r.key === 'start')).toMatchObject({
			summary: 'None',
			narrowed: true
		});
		expect(rows.find((r) => r.key === 'connections')).toMatchObject({
			summary: 'Only connections declared in this workflow',
			narrowed: true
		});
		expect(rows.find((r) => r.key === 'publicHttp')).toMatchObject({
			summary: 'Only api.stripe.com, hooks.slack.com',
			narrowed: true
		});
		expect(rows.find((r) => r.key === 'signal')).toMatchObject({
			summary: 'Blocked',
			narrowed: true
		});
		expect(rows.find((r) => r.key === 'control')).toMatchObject({
			summary: 'Direct children',
			narrowed: false
		});
		expect(rows.find((r) => r.key === 'reads')).toMatchObject({
			summary: 'Whole workspace',
			narrowed: false
		});

		expect(compactPermissionsSummary({ publicHttp: 'none', reads: 'lineage' })).toEqual([
			'Public HTTP: Blocked',
			"Reads: This run's lineage only"
		]);
	});

	it('treats omitted or empty allow with non-empty deny as None (admits nothing)', () => {
		const rows = describeRunPermissions({
			start: { deny: { ids: ['wf-1'] } },
			connections: { allow: {}, deny: { spaces: ['sp_1'] } }
		});

		expect(rows.find((r) => r.key === 'start')).toMatchObject({
			summary: 'None',
			narrowed: true
		});
		expect(rows.find((r) => r.key === 'connections')).toMatchObject({
			summary: 'None',
			narrowed: true
		});
	});
});

describe('unwrapScopeRules & referencedConnectionIds', () => {
	it('unwraps single rules, { all: [...] } chains, and empty/unrestricted sentinels', () => {
		expect(unwrapScopeRules(undefined)).toBeNull();
		expect(unwrapScopeRules('any')).toBeNull();
		expect(unwrapScopeRules('declared')).toBeNull();
		expect(unwrapScopeRules({ all: [] })).toBeNull();

		const single = { allow: { ids: ['wf_1'] } };
		expect(unwrapScopeRules(single)).toEqual([single]);

		const chain = [{ allow: { spaces: ['sp_1'] } }, { deny: { ids: ['wf_2'] } }];
		expect(unwrapScopeRules({ all: chain })).toEqual(chain);
	});

	it('collects unique connection IDs from allow and deny across { all: [...] } rules', () => {
		expect(referencedConnectionIds(null)).toEqual([]);
		expect(referencedConnectionIds({ connections: 'any' })).toEqual([]);
		expect(referencedConnectionIds({ connections: 'declared' })).toEqual([]);
		expect(referencedConnectionIds({ connections: { all: [] } })).toEqual([]);
		expect(
			referencedConnectionIds({
				connections: {
					all: [
						{ allow: { ids: ['cn_1', 'cn_2'] }, deny: { ids: ['cn_3'] } },
						{ allow: { ids: ['cn_2', 'cn_4'] }, deny: { ids: ['cn_1'] } }
					]
				}
			})
		).toEqual(['cn_1', 'cn_2', 'cn_3', 'cn_4']);
	});
});

describe('permissionRefusal', () => {
	it('classifies connection, public HTTP, and control refusals distinctly', () => {
		expect(
			permissionRefusal(
				'Failed at step 2: {"code":"HTTP_CONNECTION_DENIED","message":"Run permissions do not allow access to connection \'conn-billing\'","category":"permanent"}'
			)
		).toEqual({
			kind: 'connection',
			label: 'Blocked by run permissions',
			headline: 'Connection blocked by run permissions',
			code: 'HTTP_CONNECTION_DENIED',
			detail: "Run permissions do not allow access to connection 'conn-billing'"
		});

		expect(
			permissionRefusal({
				code: 'HTTP_DESTINATION_DENIED',
				message: "Run permissions do not allow unauthenticated HTTP requests to host 'evil.example'"
			})
		).toEqual({
			kind: 'public_http',
			label: 'Blocked by run permissions',
			headline: 'Public HTTP blocked by run permissions',
			code: 'HTTP_DESTINATION_DENIED',
			detail: "Run permissions do not allow unauthenticated HTTP requests to host 'evil.example'"
		});

		expect(
			permissionRefusal('CONTROL_DENIED: Run permissions do not allow starting workflow wf-admin')
		).toEqual({
			kind: 'control',
			label: 'Blocked by run permissions',
			headline: 'Workflow start blocked by run permissions',
			code: 'CONTROL_DENIED',
			detail: 'Run permissions do not allow starting workflow wf-admin'
		});

		expect(
			permissionRefusal(
				"Run permissions do not allow unauthenticated HTTP requests to host 'example.com'"
			)
		).toMatchObject({
			kind: 'public_http',
			code: 'HTTP_DESTINATION_DENIED'
		});
	});

	it('does not misclassify missing connections or upstream failures as permission refusals', () => {
		expect(
			permissionRefusal(
				'{"code":"HTTP_MISSING_CONNECTION","message":"Connection not found","category":"permanent"}'
			)
		).toBeNull();
		expect(
			permissionRefusal(
				'{"code":"UPSTREAM_ERROR","message":"Stripe returned 503","category":"transient"}'
			)
		).toBeNull();
		expect(permissionRefusal({ code: 'NETWORK_ERROR', message: 'Connection refused' })).toBeNull();
		expect(permissionRefusal('Timeout waiting for upstream response')).toBeNull();
		expect(permissionRefusal(null)).toBeNull();
	});
});
