import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core, live as liveApi } from '#lib/api/client.js';
import type { ConnectionType, Dimension, Space } from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import ConnectView from './ConnectView.svelte';
import { installSealer } from './seal';
import { wasmSeal } from './seal-wasm';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
const mockPageUrl = {
	current: new URL('http://localhost/connect?app=stripe&space=sp_fin&return=%2Fnew%3Fstart%3Dst_1'),
	getUrl: null as (() => URL) | null
};

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return mockPageUrl.getUrl ? mockPageUrl.getUrl() : mockPageUrl.current;
		},
		params: {}
	}
}));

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
		id: 'dim_reg',
		key: 'region',
		name: 'Region',
		noun: 'region',
		noneLabel: 'No region',
		position: 1
	}
];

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
		id: 'sp_fin',
		name: 'Finance',
		slug: 'finance',
		parentId: 'sp_top',
		dimensionId: 'dim_fn',
		path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	},
	{
		id: 'sp_emea',
		name: 'EMEA',
		slug: 'emea',
		parentId: 'sp_top',
		dimensionId: 'dim_reg',
		path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

const STRIPE: ConnectionType = {
	integrationId: 'stripe',
	displayName: 'Stripe',
	category: 'Payments',
	description: 'Payments API',
	formDefinition: {
		fields: {
			apiKey: { label: 'API key', required: true, secret: false, placeholder: 'rk_test_...' }
		}
	}
};

describe('ConnectView (M2)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		mockGoto.mockClear();
		mockGoto.mockResolvedValue(undefined);
		mockPageUrl.getUrl = null;
		mockPageUrl.current = new URL(
			'http://localhost/connect?app=stripe&space=sp_fin&return=%2Fnew%3Fstart%3Dst_1'
		);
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
	});

	afterEach(() => {
		installSealer(wasmSeal);
		liveClient.stop();
	});

	it('renders required attributes/indicators, Back to workflow link, and navigates to safe ?return= after connecting', async () => {
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [STRIPE],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 1000,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_new',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);
		await expect
			.element(screen.getByTestId('back-return'))
			.toHaveAttribute('href', '/new?start=st_1');
		await expect
			.element(screen.getByTestId('connection-title'))
			.toHaveAttribute('aria-required', 'true');
		await expect
			.element(screen.getByTestId('field-apiKey'))
			.toHaveAttribute('aria-required', 'true');

		await screen.getByTestId('field-apiKey').fill('rk_test_123');
		await screen.getByTestId('save-connection').click();
		await expect.poll(() => mockGoto.mock.calls.length).toBe(1);
		expect(mockGoto).toHaveBeenCalledWith('/new?start=st_1');
		await screen.unmount();
	});

	it('renders integration picker when ?app= is omitted, filters apps, and switches to/from form', async () => {
		const urlBox = $state({ current: new URL('http://localhost/connect?space=sp_fin') });
		mockPageUrl.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});
		const hubspot: ConnectionType = {
			integrationId: 'hubspot',
			displayName: 'HubSpot',
			category: 'CRM',
			description: 'CRM contacts and deals',
			formDefinition: {
				fields: {
					token: { label: 'Private app token', required: true, secret: true }
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [STRIPE, hubspot],
			count: 2,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [
					{
						id: 'cn_existing',
						title: 'Stripe EU',
						app: 'Stripe',
						spaceId: 'sp_fin',
						spacePath: 'Finance',
						tags: [],
						shares: [],
						owner: null,
						usedBy: 1,
						credentials: 'API key',
						health: { tone: 'ok', text: 'Healthy' },
						needsAttention: false,
						status: 'ACTIVE',
						validUntil: null
					}
				],
				number: 0,
				size: 1000,
				totalElements: 1,
				totalPages: 1,
				first: true,
				last: true,
				numberOfElements: 1
			},
			cursor: '1'
		});

		const screen = await render(ConnectView);
		await expect.element(screen.getByRole('heading', { name: 'Connect an app' })).toBeVisible();
		await expect.element(screen.getByTestId('app-picker')).toBeVisible();
		await expect.element(screen.getByText('APPS · 2')).toBeVisible();
		await expect.element(screen.getByText('1 already connected')).toBeVisible();

		const search = screen.getByTestId('app-search');
		await search.fill('hub');
		expect(screen.container.querySelectorAll('[data-testid="app"]')).toHaveLength(1);
		await expect.element(screen.getByText('HubSpot')).toBeVisible();

		await search.fill('zzz-none');
		await expect
			.element(
				screen.getByText(
					'No app like that. Try "HTTP API Key" or "HTTP Bearer Token" for any HTTP API that takes a key.'
				)
			)
			.toBeVisible();

		await search.fill('');
		await screen.getByTestId('app').first().click();
		expect(urlBox.current.searchParams.get('app')).toBe('stripe');
		await expect.element(screen.getByRole('heading', { name: 'Connect Stripe' })).toBeVisible();

		await screen.getByTestId('change-app').click();
		expect(urlBox.current.searchParams.has('app')).toBe(false);
		await expect.element(screen.getByRole('heading', { name: 'Connect an app' })).toBeVisible();
		await screen.unmount();
	});

	it('rejects unsafe ?return=//evil.com and navigates to /connections/:id on submit', async () => {
		mockPageUrl.current = new URL(
			'http://localhost/connect?app=stripe&space=sp_fin&return=//evil.com'
		);
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [STRIPE],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 1000,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_new',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);
		await expect.element(screen.getByTestId('connection-title')).toBeVisible();
		await expect.element(screen.getByTestId('back-return')).not.toBeInTheDocument();

		await screen.getByTestId('field-apiKey').fill('rk_test_123');
		await screen.getByTestId('save-connection').click();
		await expect.poll(() => mockGoto.mock.calls.length).toBe(1);
		expect(mockGoto).toHaveBeenCalledWith('/connections/cn_new');
		await screen.unmount();
	});

	it('shows text-failed-text alert and re-enables save button when secret sealing fails', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=secret-app&space=sp_fin');
		const secretApp: ConnectionType = {
			integrationId: 'secret-app',
			displayName: 'Secret App',
			category: 'API',
			description: 'Sealed token API',
			formDefinition: {
				fields: {
					token: { label: 'API token', required: true, secret: true }
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [secretApp],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 1000,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		vi.spyOn(core, 'connectionOffer').mockResolvedValue({
			connectionId: 'cn_sec_1',
			offer: {
				kid: 'k1',
				keyset: 'ks1',
				item: 'cn_sec_1',
				field: 'token',
				public_key: 'invalid-base64',
				policy: {}
			},
			fields: { token: 'token' }
		});
		const createSpy = vi.spyOn(core, 'createConnection');

		const screen = await render(ConnectView);
		await screen.getByTestId('field-token').fill('super-secret-token');
		const saveBtn = screen.getByTestId('save-connection');
		await saveBtn.click();

		const alert = screen.getByRole('alert');
		await expect.element(alert).toBeVisible();
		await expect.element(alert).toHaveTextContent('The connection could not be saved.');
		expect(alert.element().classList.contains('text-failed-text')).toBe(true);
		await expect.element(saveBtn).toBeEnabled();
		expect(createSpy).not.toHaveBeenCalled();
		expect(mockGoto).not.toHaveBeenCalled();
		await screen.unmount();
	});

	it('falls back to top-level space when ?space= names a Region space or unknown space ID', async () => {
		const urlBox = $state({
			current: new URL('http://localhost/connect?app=stripe&space=sp_emea')
		});
		mockPageUrl.getUrl = () => urlBox.current;

		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [STRIPE],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 1000,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const createSpy = vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_region_fallback',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);
		const selectEl = screen.getByTestId('connection-space').element() as HTMLSelectElement;
		await expect.poll(() => selectEl.value).toBe('sp_top');
		expect(selectEl.selectedIndex).toBe(0);

		// Unknown space ID also falls back cleanly to top-level space
		urlBox.current = new URL('http://localhost/connect?app=stripe&space=sp_unknown_999');
		await expect.poll(() => selectEl.value).toBe('sp_top');
		expect(selectEl.selectedIndex).toBe(0);

		await screen.getByTestId('field-apiKey').fill('rk_test_123');
		await screen.getByTestId('save-connection').click();
		await expect.poll(() => createSpy.mock.calls.length).toBe(1);
		expect(createSpy.mock.calls[0]?.[0]).toMatchObject({ spaceId: 'sp_top' });
		await screen.unmount();
	});

	it('scans SFTP host keys, trusts fingerprint into host_keys, and switches auth_method fields', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=sftp&space=sp_fin');
		const sftpType: ConnectionType = {
			integrationId: 'sftp',
			displayName: 'SFTP',
			category: 'Files',
			description: 'SSH File Transfer Protocol',
			sealedFields: ['private_key', 'password'],
			formDefinition: {
				fields: {
					host: { type: 'string', label: 'Host', required: true, order: 1 },
					port: { type: 'number', label: 'Port', default: 22, order: 2 },
					username: { type: 'string', label: 'Username', required: true, order: 3 },
					host_keys: { type: 'array', label: 'Pinned Host Keys', required: true, order: 4 },
					auth_method: {
						type: 'string',
						label: 'Auth Method',
						default: 'private_key',
						required: true,
						order: 5,
						control: {
							kind: 'select',
							options: [
								{ value: 'private_key', label: 'Private Key' },
								{ value: 'password', label: 'Password' }
							]
						}
					},
					private_key: {
						type: 'string',
						label: 'Private Key',
						secret: true,
						order: 6,
						control: { kind: 'secret_textarea' },
						conditions: {
							visible: { op: 'eq', field: 'auth_method', value: 'private_key' },
							required: { op: 'eq', field: 'auth_method', value: 'private_key' }
						}
					},
					password: {
						type: 'string',
						label: 'Password',
						secret: true,
						order: 7,
						control: { kind: 'password' },
						conditions: {
							visible: { op: 'eq', field: 'auth_method', value: 'password' },
							required: { op: 'eq', field: 'auth_method', value: 'password' }
						}
					}
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [sftpType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const keyscanSpy = vi.spyOn(core, 'sshKeyscan').mockResolvedValue({
			host: 'sftp.partner.example',
			port: 2222,
			keys: [
				{
					algorithm: 'ssh-ed25519',
					publicKey:
						'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl',
					fingerprint: 'SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU'
				}
			]
		});
		const offerSpy = vi.spyOn(core, 'connectionOffer').mockResolvedValue({
			connectionId: 'cn_sftp_1',
			offer: {
				kid: 'k1',
				keyset: 'ks1',
				item: 'cn_sftp_1',
				field: 'password',
				public_key: 'invalid-base64',
				policy: {}
			},
			fields: { password: 'password' }
		});

		const screen = await render(ConnectView);
		await expect.element(screen.getByTestId('field-private_key')).toBeVisible();
		await expect.element(screen.getByTestId('field-password')).not.toBeInTheDocument();

		await screen.getByTestId('field-host').fill('sftp.partner.example');
		await screen.getByTestId('field-port').fill('2222');
		await screen.getByTestId('field-username').fill('etl');

		await screen.getByTestId('sftp-keyscan-btn').click();
		await expect.poll(() => keyscanSpy.mock.calls.length).toBe(1);
		expect(keyscanSpy).toHaveBeenCalledWith({ host: 'sftp.partner.example', port: 2222 });
		await expect.element(screen.getByTestId('sftp-keyscan-results')).toBeVisible();
		expect(screen.getByTestId('sftp-keyscan-results').element().textContent).toContain(
			'SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU'
		);

		await screen.getByTestId('sftp-trust-key').click();
		const hostKeysEl = screen.getByTestId('field-host_keys').element() as HTMLTextAreaElement;
		expect(hostKeysEl.value).toContain('ssh-ed25519 AAAAC3NzaC1lZDI1NTE5');

		// Switch auth_method to password: password field appears, private_key disappears.
		await screen.getByTestId('field-auth_method').selectOptions('password');
		await expect.element(screen.getByTestId('field-password')).toBeVisible();
		await expect.element(screen.getByTestId('field-private_key')).not.toBeInTheDocument();

		await screen.getByTestId('field-password').fill('s3cr3t!');
		await screen.getByTestId('save-connection').click();
		await expect.poll(() => offerSpy.mock.calls.length).toBe(1);
		expect(offerSpy.mock.calls[0]?.[0]).toMatchObject({
			integrationId: 'sftp',
			connectionParameters: {
				host: 'sftp.partner.example',
				port: 2222,
				username: 'etl',
				host_keys: [
					'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl'
				],
				auth_method: 'password',
				password: { $entered: true }
			}
		});
		// Inactive private_key field must NOT be sent when auth_method is password.
		expect(offerSpy.mock.calls[0]?.[0].connectionParameters).not.toHaveProperty('private_key');
		await screen.unmount();
	});

	it('filters catalog by category pills, and offers sign-in apps with a badge (SYN-982)', async () => {
		mockPageUrl.current = new URL('http://localhost/connect');
		const oauthApp: ConnectionType = {
			integrationId: 'google_drive',
			displayName: 'Google Drive',
			category: 'Storage',
			description: 'Cloud files',
			formDefinition: { fields: {} },
			oauthConfig: {
				authorizationUrl: 'https://accounts.google.com/o/oauth2/v2/auth',
				tokenUrl: 'https://oauth2.googleapis.com/token',
				scopes: ['drive.readonly']
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [STRIPE, oauthApp],
			count: 2,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});

		const screen = await render(ConnectView);
		await expect.element(screen.getByTestId('app-categories')).toBeVisible();
		await expect
			.element(screen.getByTestId('app-oauth-badge'))
			.toHaveTextContent('Sign in to connect');

		await screen.getByRole('button', { name: 'Storage' }).click();
		expect(screen.container.querySelectorAll('[data-testid="app"]')).toHaveLength(1);
		await expect.element(screen.getByText('Google Drive')).toBeVisible();

		await screen.getByRole('button', { name: 'All' }).click();
		expect(screen.container.querySelectorAll('[data-testid="app"]')).toHaveLength(2);

		// A sign-in app is offered like any other.
		const cards = [...screen.container.querySelectorAll<HTMLButtonElement>('[data-testid="app"]')];
		expect(cards.every((c) => !c.disabled)).toBe(true);

		// Cancel leads back to the workspace's connections.
		await expect
			.element(screen.getByTestId('connect-cancel'))
			.toHaveAttribute('href', '/library/connections');
		await screen.unmount();
	});

	it('saves a sign-in app, then signs in to it in a popup and opens the connection (SYN-982)', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=acme_oauth');
		const acme: ConnectionType = {
			integrationId: 'acme_oauth',
			displayName: 'Acme',
			summary: 'Read and write your Acme records.',
			description: 'Acme REST API with OAuth2 authorization code grant',
			formDefinition: {
				fields: {
					client_id: {
						type: 'string',
						label: 'Client ID',
						required: true,
						summary: 'From the app you registered with Acme.'
					}
				}
			},
			oauthConfig: { authUrl: 'https://acme.example/authorize' }
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [acme],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const create = vi.spyOn(core, 'createConnection').mockResolvedValue({
			success: true,
			connectionId: 'cn_acme'
		} as Awaited<ReturnType<typeof core.createConnection>>);
		vi.spyOn(core, 'oauthAuthorize').mockResolvedValue({
			authorizationUrl: 'https://acme.example/authorize?state=s1',
			redirectUri: 'https://api.example/api/oauth/t1/callback'
		});
		// The popup: opened empty at the click, then sent to the app.
		const popup = { closed: false, close: vi.fn(), location: { href: 'about:blank' } };
		const open = vi.spyOn(window, 'open').mockReturnValue(popup as unknown as Window);

		const screen = await render(ConnectView);
		await expect.element(screen.getByText('From the app you registered with Acme.')).toBeVisible();
		await screen.getByTestId('field-client_id').fill('acme-client');
		const save = screen.getByTestId('save-connection');
		await expect.element(save).toHaveTextContent('Sign in to Acme');
		await save.click();

		await expect.poll(() => popup.location.href).toBe('https://acme.example/authorize?state=s1');
		expect(open).toHaveBeenCalledTimes(1);
		expect(create).toHaveBeenCalledWith(
			expect.objectContaining({
				integrationId: 'acme_oauth',
				connectionParameters: { client_id: 'acme-client' }
			})
		);
		await expect.element(screen.getByTestId('sign-in-waiting')).toBeVisible();

		// The landing page reports the sign-in done.
		const channel = new BroadcastChannel('runtara-oauth');
		channel.postMessage({
			type: 'oauth-complete',
			flow: sessionStorage.getItem('runtara-oauth-flow'),
			success: true,
			pending: false,
			connectionId: 'cn_acme',
			error: ''
		});
		channel.close();
		await expect.poll(() => mockGoto.mock.calls.at(-1)?.[0]).toBe('/connections/cn_acme');
		await screen.unmount();
	});

	it('says what to fix when the app refuses the sign-in, and signs in again without saving twice (SYN-982)', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=acme_oauth');
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'acme_oauth',
					displayName: 'Acme',
					formDefinition: { fields: {} },
					oauthConfig: {}
				}
			],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const create = vi.spyOn(core, 'createConnection').mockResolvedValue({
			success: true,
			connectionId: 'cn_acme'
		} as Awaited<ReturnType<typeof core.createConnection>>);
		vi.spyOn(core, 'oauthAuthorize').mockResolvedValue({
			authorizationUrl: 'https://acme.example/authorize?state=s1',
			redirectUri: 'https://api.example/api/oauth/t1/callback'
		});
		const popup = { closed: false, close: vi.fn(), location: { href: 'about:blank' } };
		vi.spyOn(window, 'open').mockReturnValue(popup as unknown as Window);

		const screen = await render(ConnectView);
		await screen.getByTestId('save-connection').click();
		await expect.poll(() => popup.location.href).toContain('acme.example');
		const channel = new BroadcastChannel('runtara-oauth');
		channel.postMessage({
			type: 'oauth-complete',
			flow: sessionStorage.getItem('runtara-oauth-flow'),
			success: false,
			connectionId: '',
			error: 'access_denied'
		});
		channel.close();
		await expect
			.element(screen.getByTestId('sign-in-error'))
			.toHaveTextContent('Access was not given.');
		await expect
			.element(screen.getByText('https://api.example/api/oauth/t1/callback'))
			.toBeVisible();
		await expect.element(screen.getByTestId('sign-in-saved')).toBeVisible();
		await expect
			.element(screen.getByTestId('save-connection'))
			.toHaveTextContent('Sign in to Acme again');
		await screen.getByTestId('save-connection').click();
		await expect
			.poll(() => (core.oauthAuthorize as ReturnType<typeof vi.fn>).mock.calls.length)
			.toBe(2);
		expect(create).toHaveBeenCalledTimes(1);
		await screen.unmount();
	});

	it('tests a connection before it is saved, sending what Save would, and says when it must be saved first (SYN-981)', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=acme_key');
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'acme_key',
					displayName: 'Acme',
					testable: true,
					testableBeforeSave: true,
					formDefinition: {
						fields: { base_url: { type: 'string', label: 'Base URL', required: true } }
					}
				}
			],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const test = vi
			.spyOn(core, 'testUnsavedConnection')
			.mockResolvedValueOnce({
				result: 'ok',
				message: 'Acme accepted the key.',
				checkedAt: '2026-12-19T10:00:00Z',
				durationMs: 90
			})
			.mockRejectedValueOnce(
				new ApiRequestError(400, 'not_testable', 'This connection cannot be tested: no.')
			);
		const create = vi.spyOn(core, 'createConnection');

		const screen = await render(ConnectView);
		await screen.getByTestId('field-base_url').fill('https://api.acme.example');
		await screen.getByTestId('test-unsaved-connection').click();
		await expect
			.element(screen.getByTestId('test-result-message'))
			.toHaveTextContent('Acme accepted the key.');
		expect(test).toHaveBeenCalledWith(
			expect.objectContaining({
				integrationId: 'acme_key',
				connectionParameters: { base_url: 'https://api.acme.example' }
			})
		);
		expect(create).not.toHaveBeenCalled();

		await screen.getByTestId('test-unsaved-connection').click();
		await expect
			.element(screen.getByTestId('test-result-error'))
			.toHaveTextContent('Acme is tested once it is saved: save it, then test it on its page.');
		await screen.unmount();
	});

	it('offers no test before saving for a type runtara tests only once it is saved (SYN-981)', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=pg');
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [
				{
					integrationId: 'pg',
					displayName: 'PostgreSQL',
					testable: true,
					testableBeforeSave: false,
					formDefinition: {
						fields: { host: { type: 'string', label: 'Host', required: true } }
					}
				}
			],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const screen = await render(ConnectView);
		await expect.element(screen.getByTestId('field-host')).toBeVisible();
		expect(screen.container.querySelector('[data-testid="test-unsaved-connection"]')).toBeNull();
		await screen.unmount();
	});

	it('offers Back to the workflow when Connect was opened from one (SYN-982)', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?return=%2Fworkflows%2Fwf_1%2Fedit');
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [STRIPE],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const screen = await render(ConnectView);
		const back = screen.getByTestId('connect-cancel');
		await expect.element(back).toHaveTextContent('Back');
		await expect.element(back).toHaveAttribute('href', '/workflows/wf_1/edit');
		await screen.unmount();
	});

	it('evaluates MCP FormConditions AST and seals extra_headers under offer.fields alongside tool_hints', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=mcp&space=sp_fin');
		const mcpType: ConnectionType = {
			integrationId: 'mcp',
			displayName: 'MCP Server',
			category: 'AI',
			formDefinition: {
				fields: {
					url: { type: 'string', label: 'Server URL', required: true, order: 0 },
					auth_mode: {
						type: 'string',
						label: 'Auth Mode',
						default: 'none',
						order: 1,
						control: {
							kind: 'select',
							options: [
								{ value: 'none', label: 'None' },
								{ value: 'bearer', label: 'Bearer' },
								{ value: 'api_key', label: 'Api Key' }
							]
						}
					},
					bearer_token: {
						type: 'string',
						label: 'Bearer Token',
						secret: true,
						order: 2,
						conditions: {
							visible: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_mode' },
									{ valueType: 'immediate', value: 'bearer' }
								]
							},
							required: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_mode' },
									{ valueType: 'immediate', value: 'bearer' }
								]
							}
						}
					},
					api_key_header: {
						type: 'string',
						label: 'API Key Header',
						order: 3,
						conditions: {
							visible: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_mode' },
									{ valueType: 'immediate', value: 'api_key' }
								]
							}
						}
					},
					api_key_value: {
						type: 'string',
						label: 'API Key',
						secret: true,
						order: 4,
						conditions: {
							visible: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_mode' },
									{ valueType: 'immediate', value: 'api_key' }
								]
							},
							required: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_mode' },
									{ valueType: 'immediate', value: 'api_key' }
								]
							}
						}
					},
					extra_headers: {
						type: 'object',
						label: 'Extra Headers',
						order: 5
					},
					tool_hints: {
						type: 'object',
						label: 'Tool Hints',
						order: 6
					}
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [mcpType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const sealedInputs: Record<string, string>[] = [];
		installSealer((_offer, secrets) => {
			sealedInputs.push(secrets);
			return Promise.resolve({ sealed: 'mcp-blob' });
		});
		const offerSpy = vi.spyOn(core, 'connectionOffer').mockResolvedValue({
			connectionId: 'cn_mcp_1',
			fields: {
				'extra_headers.X-Team': 'xh_team_mapped',
				bearer_token: 'bearer_token'
			},
			notAfter: null,
			offer: {
				kid: 'k1',
				keyset: 'ks1',
				item: 'cn_mcp_1',
				field: 'f',
				public_key: 'pk',
				policy: {}
			}
		});
		const createSpy = vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_mcp_1',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);
		// With auth_mode = "none", credential fields are hidden.
		await expect.element(screen.getByTestId('field-bearer_token')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('field-api_key_header')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('field-api_key_value')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('object-field-extra_headers')).toBeVisible();
		await expect.element(screen.getByTestId('object-field-tool_hints')).toBeVisible();

		// Switching to api_key shows api_key_header and api_key_value only.
		await screen.getByTestId('field-auth_mode').selectOptions('api_key');
		await expect.element(screen.getByTestId('field-api_key_header')).toBeVisible();
		await expect.element(screen.getByTestId('field-api_key_value')).toBeVisible();
		await expect.element(screen.getByTestId('field-bearer_token')).not.toBeInTheDocument();

		// Switching to bearer shows bearer_token only.
		await screen.getByTestId('field-auth_mode').selectOptions('bearer');
		await expect.element(screen.getByTestId('field-bearer_token')).toBeVisible();
		await expect.element(screen.getByTestId('field-api_key_value')).not.toBeInTheDocument();

		await screen.getByTestId('field-url').fill('https://mcp.example.com/jsonrpc');
		await screen.getByTestId('field-bearer_token').fill('tok_123');
		await screen.getByTestId('object-add-extra_headers').click();
		await screen.getByTestId('object-key-extra_headers').fill('X-Team');
		await screen.getByTestId('object-value-extra_headers').fill('team-secret');
		await screen.getByTestId('object-add-tool_hints').click();
		await screen.getByTestId('object-key-tool_hints').fill('search_docs');
		await screen.getByTestId('object-value-tool_hints').fill('Searches documentation');

		await screen.getByTestId('save-connection').click();
		await expect.poll(() => createSpy.mock.calls.length).toBe(1);

		expect(offerSpy.mock.calls[0]?.[0]).toMatchObject({
			integrationId: 'mcp',
			connectionParameters: {
				url: 'https://mcp.example.com/jsonrpc',
				auth_mode: 'bearer',
				bearer_token: { $entered: true },
				extra_headers: { 'X-Team': { $entered: true } },
				tool_hints: { search_docs: 'Searches documentation' }
			}
		});
		expect(sealedInputs).toEqual([
			{
				bearer_token: 'tok_123',
				xh_team_mapped: 'team-secret'
			}
		]);
		expect(createSpy.mock.calls[0]?.[0]).toMatchObject({
			connectionId: 'cn_mcp_1',
			sealedSecrets: { sealed: 'mcp-blob' }
		});
		await screen.unmount();
	});

	it('evaluates SFTP ConditionExpression AST nodes (private_key vs password)', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=sftp&space=sp_fin');
		const sftpAstType: ConnectionType = {
			integrationId: 'sftp',
			displayName: 'SFTP',
			sealedFields: ['private_key', 'password'],
			formDefinition: {
				fields: {
					host: { type: 'string', label: 'Host', required: true, order: 0 },
					auth_method: {
						type: 'string',
						label: 'Auth Method',
						default: 'private_key',
						order: 1,
						control: {
							kind: 'select',
							options: [
								{ value: 'private_key', label: 'Private Key' },
								{ value: 'password', label: 'Password' }
							]
						}
					},
					private_key: {
						type: 'string',
						label: 'Private Key',
						secret: true,
						order: 2,
						conditions: {
							visible: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_method' },
									{ valueType: 'immediate', value: 'private_key' }
								]
							},
							required: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_method' },
									{ valueType: 'immediate', value: 'private_key' }
								]
							}
						}
					},
					password: {
						type: 'string',
						label: 'Password',
						secret: true,
						order: 3,
						conditions: {
							visible: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_method' },
									{ valueType: 'immediate', value: 'password' }
								]
							},
							required: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'auth_method' },
									{ valueType: 'immediate', value: 'password' }
								]
							}
						}
					}
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [sftpAstType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});

		const screen = await render(ConnectView);
		await expect.element(screen.getByTestId('field-private_key')).toBeVisible();
		await expect.element(screen.getByTestId('field-password')).not.toBeInTheDocument();

		await screen.getByTestId('field-auth_method').selectOptions('password');
		await expect.element(screen.getByTestId('field-password')).toBeVisible();
		await expect.element(screen.getByTestId('field-private_key')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('checks offer.notAfter and fetches a fresh offer when stale before sealing', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=secret-app&space=sp_fin');
		const secretApp: ConnectionType = {
			integrationId: 'secret-app',
			displayName: 'Secret App',
			formDefinition: {
				fields: {
					token: { type: 'string', label: 'API token', required: true, secret: true }
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [secretApp],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		installSealer((_offer, secrets) => Promise.resolve({ sealed: secrets }));
		const nowSec = Math.floor(Date.now() / 1000);
		const offerSpy = vi
			.spyOn(core, 'connectionOffer')
			.mockResolvedValueOnce({
				connectionId: 'cn_stale',
				fields: { token: 'token' },
				notAfter: nowSec - 10,
				offer: {
					kid: 'old',
					keyset: 'ks1',
					item: 'cn_stale',
					field: 'token',
					public_key: 'pk',
					policy: {}
				}
			})
			.mockResolvedValueOnce({
				connectionId: 'cn_fresh',
				fields: { token: 'token' },
				notAfter: nowSec + 600,
				offer: {
					kid: 'new',
					keyset: 'ks1',
					item: 'cn_fresh',
					field: 'token',
					public_key: 'pk',
					policy: {}
				}
			});
		const createSpy = vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_fresh',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);
		await screen.getByTestId('field-token').fill('tok_abc');
		await screen.getByTestId('save-connection').click();

		await expect.poll(() => createSpy.mock.calls.length).toBe(1);
		expect(offerSpy).toHaveBeenCalledTimes(2);
		expect(createSpy.mock.calls[0]?.[0]).toMatchObject({ connectionId: 'cn_fresh' });
		await screen.unmount();
	});

	it('retries once on 409 OFFER_STALE with a fresh offer and does not retry 409 duplicate_title', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=secret-app&space=sp_fin');
		const secretApp: ConnectionType = {
			integrationId: 'secret-app',
			displayName: 'Secret App',
			formDefinition: {
				fields: {
					token: { type: 'string', label: 'API token', required: true, secret: true }
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [secretApp],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		installSealer((offer, secrets) => Promise.resolve({ kid: offer.kid, secrets }));
		const offerSpy = vi
			.spyOn(core, 'connectionOffer')
			.mockResolvedValueOnce({
				connectionId: 'cn_1',
				fields: { token: 'token' },
				notAfter: null,
				offer: {
					kid: 'k1',
					keyset: 'ks1',
					item: 'cn_1',
					field: 'token',
					public_key: 'pk',
					policy: {}
				}
			})
			.mockResolvedValueOnce({
				connectionId: 'cn_2',
				fields: { token: 'token' },
				notAfter: null,
				offer: {
					kid: 'k2',
					keyset: 'ks1',
					item: 'cn_2',
					field: 'token',
					public_key: 'pk',
					policy: {}
				}
			})
			.mockResolvedValueOnce({
				connectionId: 'cn_3',
				fields: { token: 'token' },
				notAfter: null,
				offer: {
					kid: 'k3',
					keyset: 'ks1',
					item: 'cn_3',
					field: 'token',
					public_key: 'pk',
					policy: {}
				}
			});
		const createSpy = vi
			.spyOn(core, 'createConnection')
			.mockRejectedValueOnce(new ApiRequestError(409, 'OFFER_STALE', 'Offer expired'))
			.mockResolvedValueOnce({
				connectionId: 'cn_2',
				message: 'ok',
				success: true
			})
			.mockRejectedValueOnce(
				new ApiRequestError(
					409,
					'duplicate_title',
					'A connection named "Secret App" already exists.'
				)
			);

		const screen = await render(ConnectView);
		await screen.getByTestId('field-token').fill('tok_retry');
		await screen.getByTestId('save-connection').click();

		await expect.poll(() => mockGoto.mock.calls.length).toBe(1);
		expect(offerSpy).toHaveBeenCalledTimes(2);
		expect(createSpy).toHaveBeenCalledTimes(2);
		expect(createSpy.mock.calls[1]?.[0]).toMatchObject({
			connectionId: 'cn_2',
			sealedSecrets: { kid: 'k2', secrets: { token: 'tok_retry' } }
		});

		// Now test 409 duplicate_title: must NOT retry, and displays the server error message.
		await screen.getByTestId('field-token').fill('tok_dup');
		await screen.getByTestId('save-connection').click();
		const alert = screen.getByRole('alert');
		await expect
			.element(alert)
			.toHaveTextContent('A connection named "Secret App" already exists.');
		expect(offerSpy).toHaveBeenCalledTimes(3);
		expect(createSpy).toHaveBeenCalledTimes(3);
		await screen.unmount();
	});

	it('renders safe iconUrl images, rejects javascript:/data: URLs, and hides broken images on error', async () => {
		const urlBox = $state({ current: new URL('http://localhost/connect') });
		mockPageUrl.getUrl = () => urlBox.current;
		mockGoto.mockImplementation((u) => {
			if (u instanceof URL) urlBox.current = u;
			return Promise.resolve();
		});
		const safeApp: ConnectionType = {
			integrationId: 'safe_app',
			displayName: 'Safe App',
			iconUrl: '/logo-icon.png',
			formDefinition: { fields: {} }
		};
		const cdnApp: ConnectionType = {
			integrationId: 'cdn_app',
			displayName: 'CDN App',
			iconUrl: 'https://cdn.example.com/nonexistent-icon.png',
			formDefinition: { fields: {} }
		};
		const xssApp: ConnectionType = {
			integrationId: 'xss_app',
			displayName: 'XSS App',
			iconUrl: 'javascript:alert(1)',
			formDefinition: { fields: {} }
		};
		const dataApp: ConnectionType = {
			integrationId: 'data_app',
			displayName: 'Data App',
			iconUrl: 'data:image/svg+xml,<svg></svg>',
			formDefinition: { fields: {} }
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [safeApp, cdnApp, xssApp, dataApp],
			count: 4,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});

		const screen = await render(ConnectView);
		await expect.element(screen.getByTestId('app-picker')).toBeVisible();
		const icons = [
			...screen.container.querySelectorAll<HTMLImageElement>('[data-testid="app-icon"]')
		];
		// Only safeApp (/logo-icon.png) and cdnApp (https://...) should render <img>; javascript:/data: are rejected.
		expect(icons.map((img) => img.getAttribute('src'))).toEqual([
			'/logo-icon.png',
			'https://cdn.example.com/nonexistent-icon.png'
		]);

		// Simulate CSP/network error on cdnApp image -> hides cleanly
		const cdnImg = icons[1];
		cdnImg.dispatchEvent(new Event('error'));
		await expect
			.poll(() => screen.container.querySelectorAll('[data-testid="app-icon"]').length)
			.toBe(1);

		// Selecting safeApp shows the icon in the header as well
		await screen.getByTestId('app').first().click();
		await expect
			.element(screen.getByTestId('selected-app-icon'))
			.toHaveAttribute('src', '/logo-icon.png');
		await screen.unmount();
	});

	it('renders sections in order with unsectioned fields first, collapsible advanced sections, and FormConditions.enabled', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=sectioned&space=sp_fin');
		const sectionedType: ConnectionType = {
			integrationId: 'sectioned',
			displayName: 'Sectioned App',
			formDefinition: {
				sections: [
					{
						id: 'advanced_sec',
						label: 'Advanced tuning',
						description: 'Rarely changed settings',
						order: 20,
						advanced: true
					},
					{
						id: 'primary_sec',
						label: 'Primary setup',
						description: 'Core connection settings',
						order: 10
					},
					{
						id: 'conditional_sec',
						label: 'Enterprise only',
						order: 15,
						conditions: {
							visible: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'enable_custom' },
									{ valueType: 'immediate', value: true }
								]
							}
						}
					}
				],
				fields: {
					unsectioned_first: { type: 'string', label: 'Unsectioned Field', order: 1 },
					enable_custom: {
						type: 'boolean',
						label: 'Enable custom endpoint',
						default: false,
						order: 2,
						section: 'primary_sec',
						control: { kind: 'toggle' }
					},
					custom_url: {
						type: 'string',
						label: 'Custom URL',
						required: true,
						order: 3,
						section: 'primary_sec',
						conditions: {
							enabled: {
								type: 'operation',
								op: 'EQ',
								arguments: [
									{ valueType: 'reference', value: 'enable_custom' },
									{ valueType: 'immediate', value: true }
								]
							}
						}
					},
					ent_code: {
						type: 'string',
						label: 'Enterprise Code',
						required: true,
						order: 4,
						section: 'conditional_sec'
					},
					timeout_ms: {
						type: 'number',
						label: 'Timeout (ms)',
						default: 5000,
						order: 5,
						section: 'advanced_sec',
						control: { kind: 'number' }
					}
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [sectionedType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const createSpy = vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_sec',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);

		// Unsectioned field comes before primary_sec, and advanced_sec comes after primary_sec in a closed <details>.
		const fieldOrder = [...screen.container.querySelectorAll('[data-field]')].map((el) =>
			el.getAttribute('data-field')
		);
		expect(fieldOrder).toEqual(['unsectioned_first', 'enable_custom', 'custom_url', 'timeout_ms']);
		const advEl = screen.getByTestId('form-section-advanced_sec').element() as HTMLDetailsElement;
		expect(advEl.tagName).toBe('DETAILS');
		expect(advEl.open).toBe(false);
		expect(
			screen.container.querySelector('[data-testid="form-section-conditional_sec"]')
		).toBeNull();

		// custom_url is required: true, but disabled because enable_custom is false -> Save is enabled!
		await expect.element(screen.getByTestId('field-custom_url')).toBeDisabled();
		await expect.element(screen.getByTestId('save-connection')).toBeEnabled();

		// Enabling enable_custom enables custom_url and reveals conditional_sec (both now required -> Save disabled).
		await screen.getByTestId('field-enable_custom').click();
		await expect.element(screen.getByTestId('field-custom_url')).toBeEnabled();
		await expect.element(screen.getByTestId('form-section-conditional_sec')).toBeVisible();
		await expect.element(screen.getByTestId('save-connection')).toBeDisabled();

		await screen.getByTestId('field-custom_url').fill('https://custom.example');
		await screen.getByTestId('field-ent_code').fill('ENT-9');
		await expect.element(screen.getByTestId('save-connection')).toBeEnabled();

		await screen.getByTestId('save-connection').click();
		await expect.poll(() => createSpy.mock.calls.length).toBe(1);
		expect(createSpy.mock.calls[0]?.[0]).toMatchObject({
			connectionParameters: {
				enable_custom: true,
				custom_url: 'https://custom.example',
				ent_code: 'ENT-9',
				timeout_ms: 5000
			}
		});
		await screen.unmount();
	});

	it('renders and submits all ControlKind variants, validUntil, and optional rateLimitConfig', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=controls&space=sp_fin');
		const allControlsType: ConnectionType = {
			integrationId: 'controls',
			displayName: 'All Controls',
			defaultRateLimitConfig: {
				requestsPerSecond: 15,
				burstSize: 30,
				retryOnLimit: true,
				maxRetries: 4,
				maxWaitMs: 25000
			},
			formDefinition: {
				fields: {
					env_radio: {
						type: 'string',
						label: 'Environment',
						order: 1,
						required: true,
						control: {
							kind: 'radio',
							options: [
								{ value: 'sandbox', label: 'Sandbox' },
								{ value: 'prod', label: 'Production' }
							]
						}
					},
					scopes: {
						type: 'array',
						label: 'Scopes',
						order: 2,
						required: true,
						control: {
							kind: 'multi_select',
							options: [
								{ value: 'read', label: 'Read' },
								{ value: 'write', label: 'Write' }
							]
						}
					},
					labels: {
						type: 'array',
						label: 'Labels',
						order: 3,
						control: { kind: 'tags' }
					},
					sync_date: {
						type: 'string',
						label: 'Sync Date',
						order: 4,
						control: { kind: 'date' }
					},
					sync_datetime: {
						type: 'string',
						label: 'Sync Datetime',
						order: 5,
						control: { kind: 'datetime' }
					},
					window_dates: {
						type: 'array',
						label: 'Date Window',
						order: 6,
						control: { kind: 'date_range' }
					},
					port_bounds: {
						type: 'array',
						label: 'Port Bounds',
						order: 7,
						control: { kind: 'number_range' }
					},
					region_lookup: {
						type: 'string',
						label: 'Region',
						order: 8,
						control: {
							kind: 'lookup',
							options: [
								{ value: 'us', label: 'US East' },
								{ value: 'eu', label: 'EU West' }
							]
						}
					},
					config_file: {
						type: 'file',
						label: 'Config File',
						order: 9,
						control: { kind: 'file' }
					}
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [allControlsType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const createSpy = vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_ctrl',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);
		await expect.element(screen.getByTestId('save-connection')).toBeDisabled();

		await screen.getByTestId('field-env_radio-prod').click();
		await screen.getByTestId('field-scopes-read').click();
		await screen.getByTestId('field-scopes-write').click();
		await screen.getByTestId('field-labels').fill('team-a, team-b');
		await screen.getByTestId('field-sync_date').fill('2026-10-01');
		await screen.getByTestId('field-sync_datetime').fill('2026-10-01T14:30');
		await screen.getByTestId('field-window_dates-start').fill('2026-01-01');
		await screen.getByTestId('field-window_dates-end').fill('2026-12-31');
		await screen.getByTestId('field-port_bounds-min').fill('8000');
		await screen.getByTestId('field-port_bounds-max').fill('8100');
		await screen.getByTestId('field-region_lookup').selectOptions('eu');
		await screen.getByTestId('field-config_file').fill('{"blobId":"bl_99"}');
		await screen.getByTestId('connection-valid-until').fill('2027-06-01T12:00');

		// First submit without enabling custom rate limit -> rateLimitConfig must be omitted
		await screen.getByTestId('save-connection').click();
		await expect.poll(() => createSpy.mock.calls.length).toBe(1);
		const firstPayload = createSpy.mock.calls[0]?.[0];
		expect(firstPayload?.rateLimitConfig).toBeUndefined();
		expect(firstPayload?.validUntil).toMatch(/^2027-06-01T\d{2}:00:00\.000Z$/);
		expect(firstPayload?.connectionParameters).toEqual({
			env_radio: 'prod',
			scopes: ['read', 'write'],
			labels: ['team-a', 'team-b'],
			sync_date: '2026-10-01',
			sync_datetime: '2026-10-01T14:30',
			window_dates: ['2026-01-01', '2026-12-31'],
			port_bounds: [8000, 8100],
			region_lookup: 'eu',
			config_file: { blobId: 'bl_99' }
		});
		await screen.unmount();

		// Re-render and enable custom rate limit + leave validUntil blank -> omits validUntil, includes rateLimitConfig
		mockGoto.mockClear();
		const screen2 = await render(ConnectView);
		await screen2.getByTestId('field-env_radio-sandbox').click();
		await screen2.getByTestId('field-scopes-read').click();
		const detailsEl = screen2.getByTestId('rate-limit-section').element() as HTMLDetailsElement;
		detailsEl.open = true;
		await screen2.getByTestId('rate-limit-enabled').click();
		await screen2.getByTestId('rate-limit-rps').fill('20');
		await screen2.getByTestId('save-connection').click();

		await expect.poll(() => createSpy.mock.calls.length).toBe(2);
		const secondPayload = createSpy.mock.calls[1]?.[0];
		expect(secondPayload?.validUntil).toBeUndefined();
		expect(secondPayload?.rateLimitConfig).toEqual({
			requestsPerSecond: 20,
			burstSize: 30,
			retryOnLimit: true,
			maxRetries: 4,
			maxWaitMs: 25000
		});
		await screen2.unmount();
	});

	it('emits no leading whitespace in app card textContent when iconUrl is absent (E2E /^Stripe/ match)', async () => {
		mockPageUrl.current = new URL('http://localhost/connect');
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [STRIPE],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});

		const screen = await render(ConnectView);
		const appBtn = screen.getByTestId('app').first();
		await expect.element(appBtn).toBeVisible();
		expect(appBtn.element().textContent).toMatch(/^Stripe/);
		await screen.unmount();
	});

	it('initializes and submits false for a required toggle field with no default', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=toggle_req&space=sp_fin');
		const toggleReqType: ConnectionType = {
			integrationId: 'toggle_req',
			displayName: 'Toggle Required',
			formDefinition: {
				fields: {
					verify_tls: {
						type: 'boolean',
						label: 'Verify TLS',
						required: true,
						control: { kind: 'toggle' }
					}
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [toggleReqType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const createSpy = vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_tog',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);
		const toggle = screen.getByTestId('field-verify_tls');
		await expect.element(toggle).not.toBeChecked();
		await expect.element(screen.getByTestId('save-connection')).toBeEnabled();

		await screen.getByTestId('save-connection').click();
		await expect.poll(() => createSpy.mock.calls.length).toBe(1);
		expect(createSpy.mock.calls[0]?.[0]).toMatchObject({
			integrationId: 'toggle_req',
			connectionParameters: {
				verify_tls: false
			}
		});
		await screen.unmount();
	});

	it('toggles http_api_key send_in between header and query, swapping visible/required fields and omitting hidden defaults on submit', async () => {
		mockPageUrl.current = new URL('http://localhost/connect?app=http_api_key&space=sp_fin');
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
						order: 0
					},
					send_in: {
						type: 'string',
						label: 'Send In',
						default: 'header',
						enumValues: ['header', 'query'],
						required: true,
						order: 1
					},
					header_name: {
						type: 'string',
						label: 'Header Name',
						default: 'X-API-Key',
						required: true,
						order: 2,
						conditions: { visible: sendInNotQuery }
					},
					value_format: {
						type: 'string',
						label: 'Value Format',
						required: false,
						order: 3,
						conditions: { visible: sendInNotQuery }
					},
					query_param: {
						type: 'string',
						label: 'Query Parameter',
						placeholder: 'api_key',
						required: false,
						order: 4,
						conditions: { visible: sendInIsQuery, required: sendInIsQuery }
					},
					base_url: {
						type: 'string',
						label: 'Base URL',
						required: true,
						order: 5
					}
				}
			}
		};
		vi.spyOn(core, 'connectionTypes').mockResolvedValue({
			connectionTypes: [httpApiKeyType],
			count: 1,
			success: true
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const sealedInputs: Record<string, string>[] = [];
		installSealer((_offer, secrets) => {
			sealedInputs.push(secrets);
			return Promise.resolve({ sealed: 'query-key-blob' });
		});
		const offerSpy = vi.spyOn(core, 'connectionOffer').mockResolvedValue({
			connectionId: 'cn_qkey',
			fields: { api_key: 'api_key' },
			notAfter: null,
			offer: {
				kid: 'k1',
				keyset: 'ks1',
				item: 'cn_qkey',
				field: 'secrets',
				public_key: 'pk',
				policy: {}
			}
		});
		const createSpy = vi.spyOn(core, 'createConnection').mockResolvedValue({
			connectionId: 'cn_qkey',
			message: 'ok',
			success: true
		});

		const screen = await render(ConnectView);

		// Default header mode: header_name (default X-API-Key) & value_format visible; query_param hidden.
		await expect.element(screen.getByTestId('field-send_in')).toHaveValue('header');
		await expect.element(screen.getByTestId('field-header_name')).toBeVisible();
		await expect.element(screen.getByTestId('field-header_name')).toHaveValue('X-API-Key');
		await expect.element(screen.getByTestId('field-value_format')).toBeVisible();
		await expect.element(screen.getByTestId('field-query_param')).not.toBeInTheDocument();

		await screen.getByTestId('field-api_key').fill('  sk_query_secret  ');
		await screen.getByTestId('field-base_url').fill('https://api.example.com');
		await expect.element(screen.getByTestId('save-connection')).toBeEnabled();

		// Switch to query mode: header_name & value_format hide; query_param appears as required and blocks save while empty.
		await screen.getByTestId('field-send_in').selectOptions('query');
		await expect.element(screen.getByTestId('field-header_name')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('field-value_format')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('field-query_param')).toBeVisible();
		await expect
			.element(screen.getByTestId('field-query_param'))
			.toHaveAttribute('aria-required', 'true');
		await expect.element(screen.getByTestId('save-connection')).toBeDisabled();

		// Toggle back to header mode: header fields reappear and save is enabled without query_param.
		await screen.getByTestId('field-send_in').selectOptions('header');
		await expect.element(screen.getByTestId('field-header_name')).toBeVisible();
		await expect.element(screen.getByTestId('field-value_format')).toBeVisible();
		await expect.element(screen.getByTestId('field-query_param')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('save-connection')).toBeEnabled();

		// Switch to query mode, fill query_param, and submit.
		await screen.getByTestId('field-send_in').selectOptions('query');
		await screen.getByTestId('field-query_param').fill('  api_key  ');
		await expect.element(screen.getByTestId('save-connection')).toBeEnabled();

		await screen.getByTestId('save-connection').click();
		await expect.poll(() => createSpy.mock.calls.length).toBe(1);

		expect(offerSpy.mock.calls[0]?.[0]).toMatchObject({
			integrationId: 'http_api_key',
			connectionParameters: {
				api_key: { $entered: true },
				send_in: 'query',
				query_param: 'api_key',
				base_url: 'https://api.example.com'
			}
		});
		expect(offerSpy.mock.calls[0]?.[0].connectionParameters).not.toHaveProperty('header_name');
		expect(offerSpy.mock.calls[0]?.[0].connectionParameters).not.toHaveProperty('value_format');
		expect(sealedInputs).toEqual([{ api_key: 'sk_query_secret' }]);
		expect(createSpy.mock.calls[0]?.[0]).toMatchObject({
			connectionId: 'cn_qkey',
			sealedSecrets: { sealed: 'query-key-blob' }
		});
		await screen.unmount();
	});
});
