import '../../routes/layout.css';
import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core } from '#lib/api/client.js';
import type { ConnectionDetail, ConnectionType, SealOffer } from '#lib/api/types.js';
import EditConnectionDialog from './EditConnectionDialog.svelte';
import { installSealer } from './seal';

const TYPE: ConnectionType = {
	integrationId: 'http_basic',
	displayName: 'HTTP Basic Auth',
	formDefinition: {
		fields: {
			username: {
				type: 'string',
				label: 'Username',
				required: true,
				order: 0,
				access: 'read_write'
			},
			password: {
				type: 'string',
				label: 'Password',
				required: true,
				order: 1,
				secret: true,
				access: 'write'
			},
			base_url: {
				type: 'string',
				label: 'Base URL',
				required: true,
				order: 2,
				access: 'read_write'
			}
		}
	},
	sealedFields: ['password'],
	trimmedFields: []
};

function detail(version = 'v1', status = 'ACTIVE'): ConnectionDetail {
	return {
		id: 'cn_1',
		title: 'Demo mailbox',
		integrationId: 'http_basic',
		status: status as ConnectionDetail['status'],
		updatedAt: version,
		editProjection: {
			values: { username: 'runtara', base_url: 'https://mail.example' },
			secretState: { password: { configured: true, clearable: false } },
			version
		}
	};
}

const OFFER = {
	connectionId: 'cn_1',
	fields: { password: 'password' },
	notAfter: null,
	offer: {
		public_key: 'pk',
		kid: 'k',
		keyset: 'ks',
		item: 'i',
		field: 'f',
		policy: {}
	} as SealOffer
};

describe('EditConnectionDialog', () => {
	let sealed: Record<string, string>[];

	beforeEach(() => {
		vi.restoreAllMocks();
		sealed = [];
		installSealer((_offer, secrets) => {
			sealed.push(secrets);
			return Promise.resolve({ sealed: 'blob' });
		});
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [TYPE],
			count: 1,
			success: true
		});
	});

	afterEach(() => vi.restoreAllMocks());

	it('replaces a key in place: Set · Replace, then offer, seal and save the same request', async () => {
		vi.spyOn(core, 'connection').mockResolvedValue({ connection: detail(), success: true });
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue(OFFER);
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockResolvedValue({ connection: detail('v2'), success: true });
		const onsaved = vi.fn();
		await render(EditConnectionDialog, { open: true, connectionId: 'cn_1', onsaved });

		// Settings are prefilled; the secret shows only that it is set.
		await expect.element(page.getByLabelText('Username')).toHaveValue('runtara');
		await expect.element(page.getByTestId('secret-set')).toBeVisible();
		expect(page.getByTestId('secret-set').element().textContent).toMatch(/Set\s*Replace/);
		await expect.element(page.getByTestId('secret-password')).not.toBeInTheDocument();

		await page.getByTestId('replace-password').click();
		await page.getByTestId('secret-password').fill('new-secret');
		await page.getByTestId('edit-save').click();

		await vi.waitFor(() => expect(putSpy).toHaveBeenCalledTimes(1));
		const offerReq = offerSpy.mock.calls[0][1];
		expect(offerSpy.mock.calls[0][0]).toBe('cn_1');
		expect(offerReq).toEqual({
			version: 'v1',
			connectionParameterPatch: { write: { password: { $entered: true } } }
		});
		expect(sealed).toEqual([{ password: 'new-secret' }]);
		expect(putSpy.mock.calls[0][0]).toBe('cn_1');
		expect(putSpy.mock.calls[0][1]).toEqual({ ...offerReq, sealedSecrets: { sealed: 'blob' } });
		expect(JSON.stringify(putSpy.mock.calls[0][1])).not.toContain('new-secret');
		expect(offerSpy.mock.invocationCallOrder[0]).toBeLessThan(putSpy.mock.invocationCallOrder[0]);
		await vi.waitFor(() => expect(onsaved).toHaveBeenCalled());
	});

	it('keeps an untouched secret: a settings change sends no offer and no secret', async () => {
		vi.spyOn(core, 'connection').mockResolvedValue({ connection: detail(), success: true });
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer');
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockResolvedValue({ connection: detail('v2'), success: true });
		await render(EditConnectionDialog, { open: true, connectionId: 'cn_1' });

		await page.getByLabelText('Base URL').fill('https://mail2.example');
		await page.getByTestId('edit-save').click();

		await vi.waitFor(() => expect(putSpy).toHaveBeenCalledTimes(1));
		expect(offerSpy).not.toHaveBeenCalled();
		expect(putSpy.mock.calls[0][1]).toEqual({
			version: 'v1',
			connectionParameterPatch: { set: { base_url: 'https://mail2.example' } }
		});
	});

	it('on a version conflict, reloads what was saved and asks for the key again', async () => {
		const load = vi
			.spyOn(core, 'connection')
			.mockResolvedValueOnce({ connection: detail('v1'), success: true })
			.mockResolvedValueOnce({ connection: detail('v2'), success: true });
		vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue(OFFER);
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockRejectedValueOnce(
				new ApiRequestError(409, 'version_conflict', 'Connection changed since it was opened')
			)
			.mockResolvedValueOnce({ connection: detail('v3'), success: true });
		await render(EditConnectionDialog, { open: true, connectionId: 'cn_1' });

		await page.getByTestId('replace-password').click();
		await page.getByTestId('secret-password').fill('first-try');
		await page.getByTestId('edit-save').click();

		await expect.element(page.getByTestId('edit-conflict')).toBeVisible();
		expect(load).toHaveBeenCalledTimes(2);
		// The sealed value is not reused, and the typed one is gone.
		await expect.element(page.getByTestId('secret-password')).not.toBeInTheDocument();

		await page.getByTestId('replace-password').click();
		await page.getByTestId('secret-password').fill('second-try');
		await page.getByTestId('edit-save').click();
		await vi.waitFor(() => expect(putSpy).toHaveBeenCalledTimes(2));
		expect(putSpy.mock.calls[1][1].version).toBe('v2');
		expect(sealed.at(-1)).toEqual({ password: 'second-try' });
	});

	it('shows a validation error on the field it names', async () => {
		vi.spyOn(core, 'connection').mockResolvedValue({ connection: detail(), success: true });
		// The server says 422 when the stored settings break its policy (as a real one does).
		vi.spyOn(core, 'updateConnection').mockRejectedValue(
			new ApiRequestError(422, 'invalid_parameter', 'base_url must use https')
		);
		await render(EditConnectionDialog, { open: true, connectionId: 'cn_1' });
		await page.getByLabelText('Base URL').fill('http://insecure.example');
		await page.getByTestId('edit-save').click();
		await expect
			.element(page.getByTestId('edit-field-error'))
			.toHaveTextContent('base_url must use https');
	});

	it('on Reconnect, opens the secrets ready for the new key', async () => {
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: detail('v1', 'INVALID_CREDENTIALS'),
			success: true
		});
		await render(EditConnectionDialog, { open: true, connectionId: 'cn_1', reconnect: true });
		await expect.element(page.getByTestId('secret-password')).toBeVisible();
		await expect.element(page.getByText('Reconnect Demo mailbox')).toBeVisible();
	});

	it('retries once on 409 OFFER_STALE and saves without discarding user edits', async () => {
		const load = vi
			.spyOn(core, 'connection')
			.mockResolvedValue({ connection: detail('v1'), success: true });
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue(OFFER);
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockRejectedValueOnce(new ApiRequestError(409, 'OFFER_STALE', 'Offer no longer stands'))
			.mockResolvedValueOnce({ connection: detail('v2'), success: true });
		const onsaved = vi.fn();

		await render(EditConnectionDialog, { open: true, connectionId: 'cn_1', onsaved });
		await page.getByTestId('replace-password').click();
		await page.getByTestId('secret-password').fill('fresh-secret');
		await page.getByTestId('edit-save').click();

		await vi.waitFor(() => expect(onsaved).toHaveBeenCalledTimes(1));
		expect(offerSpy).toHaveBeenCalledTimes(2);
		expect(putSpy).toHaveBeenCalledTimes(2);
		expect(load).toHaveBeenCalledTimes(1);
		expect(sealed).toEqual([{ password: 'fresh-secret' }, { password: 'fresh-secret' }]);
		await expect.element(page.getByTestId('edit-conflict')).not.toBeInTheDocument();
	});

	it('shows 409 duplicate_title message without reloading or discarding edits', async () => {
		const load = vi
			.spyOn(core, 'connection')
			.mockResolvedValue({ connection: detail('v1'), success: true });
		vi.spyOn(core, 'updateConnection').mockRejectedValueOnce(
			new ApiRequestError(409, 'duplicate_title', 'A connection named "Taken" already exists.')
		);

		await render(EditConnectionDialog, { open: true, connectionId: 'cn_1' });
		await page.getByTestId('edit-title').fill('Taken');
		await page.getByLabelText('Base URL').fill('https://edited.example');
		await page.getByTestId('edit-save').click();

		await expect
			.element(page.getByTestId('edit-error'))
			.toHaveTextContent('A connection named "Taken" already exists.');
		await expect.element(page.getByTestId('edit-conflict')).not.toBeInTheDocument();
		expect(load).toHaveBeenCalledTimes(1);
		await expect.element(page.getByTestId('edit-title')).toHaveValue('Taken');
		await expect.element(page.getByLabelText('Base URL')).toHaveValue('https://edited.example');
	});

	it('renders MCP extra_headers and tool_hints via ObjectMapField and seals new extra_headers', async () => {
		const mcpType: ConnectionType = {
			integrationId: 'mcp',
			displayName: 'MCP Server',
			formDefinition: {
				fields: {
					url: { type: 'string', label: 'Server URL', required: true, order: 0 },
					extra_headers: { type: 'object', label: 'Extra Headers', order: 1 },
					tool_hints: { type: 'object', label: 'Tool Hints', order: 2 }
				}
			}
		};
		const mcpDetail: ConnectionDetail = {
			id: 'cn_mcp',
			title: 'MCP Prod',
			integrationId: 'mcp',
			status: 'ACTIVE',
			updatedAt: 'v1',
			editProjection: {
				values: {
					url: 'https://mcp.example.com/jsonrpc',
					extra_headers: { 'X-Team': '' },
					tool_hints: { search_docs: 'Search documentation' }
				},
				secretState: {},
				version: 'v1'
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [mcpType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connection').mockResolvedValue({ connection: mcpDetail, success: true });
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue({
			connectionId: 'cn_mcp',
			fields: { 'extra_headers.X-New': 'xh_new_1234' },
			notAfter: null,
			offer: OFFER.offer
		});
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockResolvedValue({ connection: { ...mcpDetail, updatedAt: 'v2' }, success: true });

		await render(EditConnectionDialog, { open: true, connectionId: 'cn_mcp' });

		// Existing header shows as Set with password input and blank placeholder.
		await expect.element(page.getByTestId('object-key-extra_headers')).toHaveValue('X-Team');
		const existingVal = page.getByTestId('object-value-extra_headers');
		await expect.element(existingVal).toHaveAttribute('type', 'password');
		await expect
			.element(existingVal)
			.toHaveAttribute('placeholder', 'Leave blank to keep current value, or enter new value');
		await expect.element(page.getByTestId('object-set-extra_headers')).toHaveTextContent('Set');

		// Add a new header and update tool_hints.
		await page.getByTestId('object-add-extra_headers').click();
		await page.getByTestId('object-key-extra_headers').nth(1).fill('X-New');
		await page.getByTestId('object-value-extra_headers').nth(1).fill('new-header-secret');
		await page.getByTestId('object-value-tool_hints').fill('Updated search hint');
		await page.getByTestId('edit-save').click();

		await vi.waitFor(() => expect(putSpy).toHaveBeenCalledTimes(1));
		expect(offerSpy.mock.calls[0][1]).toEqual({
			version: 'v1',
			connectionParameterPatch: {
				set: {
					extra_headers: {
						'X-Team': '',
						'X-New': { $entered: true }
					},
					tool_hints: {
						search_docs: 'Updated search hint'
					}
				}
			}
		});
		expect(sealed).toEqual([{ xh_new_1234: 'new-header-secret' }]);
		expect(JSON.stringify(putSpy.mock.calls[0][1])).not.toContain('new-header-secret');
	});

	it('allows editing OAuth connection title and non-secret parameters without clobbering OAuth secrets (R4-1)', async () => {
		const oauthType: ConnectionType = {
			integrationId: 'hubspot_oauth',
			displayName: 'HubSpot OAuth',
			oauthConfig: { authorizationUrl: 'https://app.hubspot.com/oauth/authorize' },
			formDefinition: {
				fields: {
					client_id: { type: 'string', label: 'Client ID', required: true, order: 0 },
					client_secret: {
						type: 'string',
						label: 'Client Secret',
						secret: true,
						required: true,
						order: 1
					},
					portal_id: { type: 'string', label: 'Portal ID', order: 2 }
				}
			},
			sealedFields: ['client_secret']
		};
		const oauthDetail: ConnectionDetail = {
			id: 'cn_oauth',
			title: 'HubSpot Prod',
			integrationId: 'hubspot_oauth',
			status: 'ACTIVE',
			updatedAt: 'v1',
			editProjection: {
				values: { oauth_app: 'platform_hs', portal_id: '12345' },
				secretState: { client_secret: { configured: true, clearable: false } },
				version: 'v1'
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [oauthType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connection').mockResolvedValue({ connection: oauthDetail, success: true });
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer');
		const putSpy = vi.spyOn(core, 'updateConnection').mockResolvedValue({
			connection: { ...oauthDetail, title: 'HubSpot EU', updatedAt: 'v2' },
			success: true
		});

		await render(EditConnectionDialog, { open: true, connectionId: 'cn_oauth' });
		await expect.element(page.getByTestId('edit-connection')).toBeVisible();
		await page.getByTestId('edit-title').fill('HubSpot EU');
		await page.getByLabelText('Portal ID').fill('67890');
		await page.getByTestId('edit-save').click();

		await vi.waitFor(() => expect(putSpy).toHaveBeenCalledTimes(1));
		expect(offerSpy).not.toHaveBeenCalled();
		expect(putSpy.mock.calls[0][1]).toEqual({
			version: 'v1',
			title: 'HubSpot EU',
			connectionParameterPatch: {
				set: { portal_id: '67890' }
			}
		});
	});

	it('scans and trusts SSH host keys when editing an SFTP connection (R4-2)', async () => {
		const sftpType: ConnectionType = {
			integrationId: 'sftp',
			displayName: 'SFTP',
			formDefinition: {
				fields: {
					host: { type: 'string', label: 'Host', required: true, order: 0 },
					port: { type: 'number', label: 'Port', order: 1 },
					host_keys: { type: 'array', label: 'Pinned Host Keys', required: true, order: 2 }
				}
			}
		};
		const sftpDetail: ConnectionDetail = {
			id: 'cn_sftp',
			title: 'Partner SFTP',
			integrationId: 'sftp',
			status: 'ACTIVE',
			updatedAt: 'v1',
			editProjection: {
				values: {
					host: 'sftp.partner.example',
					port: 2222,
					host_keys: ['ssh-ed25519 AAAAC3OLD']
				},
				secretState: {},
				version: 'v1'
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [sftpType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connection').mockResolvedValue({ connection: sftpDetail, success: true });
		const keyscanSpy = vi.spyOn(core, 'sshKeyscan').mockResolvedValue({
			host: 'sftp.partner.example',
			port: 2222,
			keys: [
				{
					algorithm: 'ssh-ed25519',
					publicKey: 'ssh-ed25519 AAAAC3NEWKEY',
					fingerprint: 'SHA256:NewFingerprint123'
				}
			]
		});
		const putSpy = vi.spyOn(core, 'updateConnection').mockResolvedValue({
			connection: { ...sftpDetail, updatedAt: 'v2' },
			success: true
		});

		await render(EditConnectionDialog, { open: true, connectionId: 'cn_sftp' });
		await page.getByTestId('sftp-keyscan-btn').click();
		await vi.waitFor(() => expect(keyscanSpy).toHaveBeenCalledTimes(1));
		expect(keyscanSpy).toHaveBeenCalledWith({ host: 'sftp.partner.example', port: 2222 });
		await expect
			.poll(() => page.getByTestId('sftp-keyscan-results').element().textContent)
			.toContain('SHA256:NewFingerprint123');

		await page.getByTestId('sftp-trust-key').click();
		await page.getByTestId('edit-save').click();
		await vi.waitFor(() => expect(putSpy).toHaveBeenCalledTimes(1));
		expect(putSpy.mock.calls[0][1]).toEqual({
			version: 'v1',
			connectionParameterPatch: {
				set: {
					host_keys: ['ssh-ed25519 AAAAC3OLD', 'ssh-ed25519 AAAAC3NEWKEY']
				}
			}
		});
	});

	it('supports sections, FormConditions.enabled, ControlKind variants, validUntil, and rateLimitConfig edits', async () => {
		const richType: ConnectionType = {
			integrationId: 'rich_edit',
			displayName: 'Rich Edit',
			defaultRateLimitConfig: {
				requestsPerSecond: 10,
				burstSize: 20,
				retryOnLimit: true,
				maxRetries: 3,
				maxWaitMs: 30000
			},
			formDefinition: {
				sections: [
					{ id: 'main', label: 'Main settings', order: 1 },
					{ id: 'tuning', label: 'Tuning', order: 2, advanced: true }
				],
				fields: {
					use_override: {
						type: 'boolean',
						label: 'Use override',
						order: 1,
						section: 'main',
						control: { kind: 'toggle' }
					},
					override_host: {
						type: 'string',
						label: 'Override host',
						required: true,
						order: 2,
						section: 'main',
						conditions: {
							enabled: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'use_override' },
									{ valueType: 'immediate', value: true }
								]
							}
						}
					},
					tier: {
						type: 'string',
						label: 'Tier',
						order: 3,
						section: 'main',
						control: {
							kind: 'radio',
							options: [
								{ value: 'free', label: 'Free' },
								{ value: 'pro', label: 'Pro' }
							]
						}
					},
					scopes: {
						type: 'array',
						label: 'Scopes',
						order: 4,
						section: 'tuning',
						control: {
							kind: 'multi_select',
							options: [
								{ value: 'read', label: 'Read' },
								{ value: 'write', label: 'Write' }
							]
						}
					},
					tags: {
						type: 'array',
						label: 'Tags',
						order: 5,
						section: 'tuning',
						control: { kind: 'tags' }
					}
				}
			}
		};
		const richDetail: ConnectionDetail = {
			id: 'cn_rich',
			title: 'Rich Conn',
			integrationId: 'rich_edit',
			status: 'ACTIVE',
			updatedAt: 'v1',
			validUntil: '2026-12-31T10:00:00Z',
			rateLimitConfig: {
				requestsPerSecond: 10,
				burstSize: 20,
				retryOnLimit: true,
				maxRetries: 3,
				maxWaitMs: 30000
			},
			editProjection: {
				values: {
					use_override: false,
					override_host: '',
					tier: 'free',
					scopes: ['read'],
					tags: ['initial']
				},
				secretState: {},
				version: 'v1'
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [richType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connection').mockResolvedValue({ connection: richDetail, success: true });
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockResolvedValue({ connection: { ...richDetail, updatedAt: 'v2' }, success: true });

		const screen = await render(EditConnectionDialog, { open: true, connectionId: 'cn_rich' });

		// Sections render; tuning is in a closed <details>; override_host is disabled even though required
		await expect.element(page.getByTestId('edit-form-section-main')).toBeVisible();
		const tuningEl = page.getByTestId('edit-form-section-tuning').element() as HTMLDetailsElement;
		expect(tuningEl.tagName).toBe('DETAILS');
		expect(tuningEl.open).toBe(false);
		await expect.element(page.getByLabelText('Override host')).toBeDisabled();

		// validUntil is preformatted from detail.validUntil
		const validUntilInput = page.getByTestId('edit-valid-until').element() as HTMLInputElement;
		expect(validUntilInput.value).toMatch(/^2026-12-31T\d{2}:\d{2}$/);

		// Edit ONLY validUntil and rateLimitConfig (and toggle multi_select inside tuning)
		await page.getByTestId('edit-valid-until').fill('2027-03-15T09:00');
		const rlEl = page.getByTestId('edit-rate-limit-section').element() as HTMLDetailsElement;
		rlEl.open = true;
		await page.getByTestId('edit-rate-limit-rps').fill('18');
		tuningEl.open = true;
		await page.getByTestId('edit-field-scopes-write').click();
		await page.getByTestId('edit-field-tier-pro').click();

		await page.getByTestId('edit-save').click();
		await vi.waitFor(() => expect(putSpy).toHaveBeenCalledTimes(1));
		expect(putSpy.mock.calls[0][1].validUntil).toMatch(/^2027-03-15T\d{2}:00:00\.000Z$/);
		expect(putSpy.mock.calls[0][1]).toMatchObject({
			version: 'v1',
			rateLimitConfig: {
				requestsPerSecond: 18,
				burstSize: 20,
				retryOnLimit: true,
				maxRetries: 3,
				maxWaitMs: 30000
			},
			connectionParameterPatch: {
				set: {
					tier: 'pro',
					scopes: ['read', 'write']
				}
			}
		});
		await screen.unmount();
	});

	it('renders legacy http_api_key projection in header mode with no spurious diff and switches header -> query with set + write patch', async () => {
		const sendInIsQuery = {
			type: 'operation' as const,
			op: 'EQ' as const,
			arguments: [
				{ valueType: 'reference' as const, value: 'send_in' },
				{ valueType: 'immediate' as const, value: 'query' }
			]
		};
		const sendInNotQuery = {
			type: 'operation' as const,
			op: 'NOT' as const,
			arguments: [sendInIsQuery]
		};
		const httpApiKeyType: ConnectionType = {
			integrationId: 'http_api_key',
			displayName: 'HTTP API Key',
			sealedFields: ['api_key'],
			trimmedFields: ['api_key', 'query_param'],
			formDefinition: {
				fields: {
					api_key: {
						type: 'string',
						label: 'API Key',
						required: true,
						secret: true,
						access: 'write',
						order: 0
					},
					send_in: {
						type: 'string',
						label: 'Send In',
						default: 'header',
						enumValues: ['header', 'query'],
						required: true,
						access: 'read_write',
						order: 1
					},
					header_name: {
						type: 'string',
						label: 'Header Name',
						default: 'X-API-Key',
						required: true,
						access: 'read_write',
						order: 2,
						conditions: { visible: sendInNotQuery }
					},
					value_format: {
						type: 'string',
						label: 'Value Format',
						required: false,
						access: 'read_write',
						order: 3,
						conditions: { visible: sendInNotQuery }
					},
					query_param: {
						type: 'string',
						label: 'Query Parameter',
						placeholder: 'api_key',
						required: false,
						access: 'read_write',
						order: 4,
						conditions: { visible: sendInIsQuery, required: sendInIsQuery }
					},
					base_url: {
						type: 'string',
						label: 'Base URL',
						required: true,
						access: 'read_write',
						order: 5
					}
				}
			}
		};
		const legacyApiKeyDetail: ConnectionDetail = {
			id: 'cn_apikey',
			title: 'Weather API',
			integrationId: 'http_api_key',
			status: 'ACTIVE',
			updatedAt: 'v1',
			editProjection: {
				values: {
					send_in: 'header',
					header_name: 'X-API-Key',
					base_url: 'https://api.weather.example'
				},
				secretState: {
					api_key: { configured: true, clearable: false }
				},
				version: 'v1'
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [httpApiKeyType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connection').mockResolvedValue({
			connection: legacyApiKeyDetail,
			success: true
		});
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue({
			connectionId: 'cn_apikey',
			fields: { api_key: 'api_key' },
			notAfter: null,
			offer: OFFER.offer
		});
		const putSpy = vi.spyOn(core, 'updateConnection').mockResolvedValue({
			connection: { ...legacyApiKeyDetail, updatedAt: 'v2' },
			success: true
		});

		// 1. Legacy projection opens in header mode; saving untouched produces no spurious request.
		const screen1 = await render(EditConnectionDialog, {
			open: true,
			connectionId: 'cn_apikey'
		});
		await expect.element(page.getByLabelText('Send In')).toHaveValue('header');
		await expect.element(page.getByLabelText('Header Name')).toHaveValue('X-API-Key');
		await expect.element(page.getByLabelText('Value Format')).toBeVisible();
		await expect.element(page.getByLabelText('Query Parameter')).not.toBeInTheDocument();

		await page.getByTestId('edit-save').click();
		await expect.element(page.getByTestId('edit-connection')).not.toBeInTheDocument();
		expect(offerSpy).not.toHaveBeenCalled();
		expect(putSpy).not.toHaveBeenCalled();
		await screen1.unmount();

		// 2. Switching header -> query requires Query Parameter, hides header fields, and submits set + write patch.
		const screen2 = await render(EditConnectionDialog, {
			open: true,
			connectionId: 'cn_apikey'
		});
		await page.getByLabelText('Send In').selectOptions('query');
		await expect.element(page.getByLabelText('Header Name')).not.toBeInTheDocument();
		await expect.element(page.getByLabelText('Value Format')).not.toBeInTheDocument();
		await expect.element(page.getByLabelText('Query Parameter')).toBeVisible();

		// Missing required Query Parameter blocks submit with field error.
		await page.getByTestId('edit-save').click();
		await expect.element(page.getByTestId('edit-field-error')).toHaveTextContent('Fill this in.');
		expect(offerSpy).not.toHaveBeenCalled();
		expect(putSpy).not.toHaveBeenCalled();

		await page.getByLabelText('Query Parameter').fill('  api_key  ');
		await page.getByTestId('replace-api_key').click();
		await page.getByTestId('secret-api_key').fill('  sk_live_query_999  ');
		await page.getByTestId('edit-save').click();

		await vi.waitFor(() => expect(putSpy).toHaveBeenCalledTimes(1));
		const expectedReq = {
			version: 'v1',
			connectionParameterPatch: {
				set: {
					send_in: 'query',
					query_param: 'api_key'
				},
				write: {
					api_key: { $entered: true }
				}
			}
		};
		expect(offerSpy.mock.calls[0]?.[1]).toEqual(expectedReq);
		expect(sealed).toEqual([{ api_key: 'sk_live_query_999' }]);
		expect(putSpy.mock.calls[0]?.[1]).toEqual({
			...expectedReq,
			sealedSecrets: { sealed: 'blob' }
		});
		expect(JSON.stringify(putSpy.mock.calls[0]?.[1])).not.toContain('sk_live_query_999');
		await screen2.unmount();
	});
});
