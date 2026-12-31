import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiRequestError, core } from '#lib/api/client.js';
import type {
	ConnectionDetail,
	ConnectionEditProjection,
	ConnectionType,
	SealOffer
} from '#lib/api/types.js';
import {
	buildUpdate,
	DEFAULT_RATE_LIMIT_CONFIG,
	editFields,
	fieldOfError,
	initialValues,
	isConflict,
	isFieldEnabled,
	missingFields,
	saveUpdate,
	settingsOf,
	toDatetimeLocal,
	toRfc3339,
	visibleFields,
	type EditDraft
} from './update-connection';

// The http_basic and s3_compatible types as the server describes them.
const BASIC: ConnectionType = {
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
				access: 'write',
				control: { kind: 'password' }
			},
			base_url: {
				type: 'string',
				label: 'Base URL',
				required: true,
				order: 2,
				access: 'read_write'
			},
			port: { type: 'number', label: 'Port', order: 3, access: 'read_write' },
			hosts: { type: 'array', label: 'Hosts', order: 4, access: 'read_write' },
			verify: { type: 'boolean', label: 'Verify TLS', order: 5, access: 'read_write' },
			token: { type: 'string', label: 'Token', order: 6, secret: true, access: 'write' },
			account: { type: 'string', label: 'Account', order: 7, access: 'read' }
		}
	},
	sealedFields: ['password', 'token'],
	trimmedFields: ['token']
};

const PROJECTION: ConnectionEditProjection = {
	values: {
		username: 'runtara',
		base_url: 'https://mail.example',
		port: 8026,
		hosts: ['a.example', 'b.example'],
		verify: true,
		account: 'acme'
	},
	secretState: {
		password: { configured: true, clearable: false },
		token: { configured: true, clearable: true }
	},
	version: '2026-12-17T17:40:55.003721+00:00'
};

function draft(over: Partial<EditDraft> = {}): EditDraft {
	const fields = editFields(BASIC);
	const original = initialValues(fields, PROJECTION);
	return {
		version: PROJECTION.version,
		title: 'Demo mailbox',
		originalTitle: 'Demo mailbox',
		fields,
		original,
		values: { ...original },
		secrets: {},
		clearing: [],
		secretState: PROJECTION.secretState,
		...over
	};
}

const offer = (notAfter: number | null = null) => ({
	connectionId: 'c1',
	fields: { password: 'password', token: 'token' },
	notAfter,
	offer: {
		public_key: 'pk',
		kid: 'k',
		keyset: 'ks',
		item: 'i',
		field: 'f',
		policy: {}
	} as SealOffer
});

const saved: ConnectionDetail = {
	id: 'c1',
	title: 'Demo mailbox',
	status: 'ACTIVE',
	updatedAt: 'later'
};

describe('editFields', () => {
	it('treats sealed and write-only fields as secrets, read fields as shown only', () => {
		const kinds = Object.fromEntries(editFields(BASIC).map((f) => [f.name, [f.kind, f.control]]));
		expect(kinds).toEqual({
			username: ['value', 'text'],
			password: ['secret', 'password'],
			base_url: ['value', 'text'],
			port: ['value', 'number'],
			hosts: ['value', 'textarea'],
			verify: ['value', 'checkbox'],
			token: ['secret', 'password'],
			account: ['shown', 'text']
		});
	});

	it('prefills what is not secret, and never a secret', () => {
		expect(initialValues(editFields(BASIC), PROJECTION)).toEqual({
			username: 'runtara',
			base_url: 'https://mail.example',
			port: '8026',
			hosts: 'a.example\nb.example',
			verify: true,
			account: 'acme'
		});
	});
});

describe('buildUpdate: the request shape', () => {
	it('sends nothing but the version when nothing changed', () => {
		const b = buildUpdate(draft());
		expect(b.changes).toBe(false);
		expect(b.request).toEqual({ version: PROJECTION.version });
	});

	it('puts only $entered markers under write, never a secret’s value', () => {
		const b = buildUpdate(draft({ secrets: { password: 'new-pass' } }));
		expect(b.request).toEqual({
			version: PROJECTION.version,
			connectionParameterPatch: { write: { password: { $entered: true } } }
		});
		expect(JSON.stringify(b.request)).not.toContain('new-pass');
		expect(b.request.sealedSecrets).toBeUndefined();
		expect(b.toSeal).toEqual(['password']);
	});

	it('leaves untouched and blank secrets out: they keep their value', () => {
		const b = buildUpdate(draft({ secrets: { password: '', token: '   ' } }));
		expect(b.request.connectionParameterPatch).toBeUndefined();
		expect(b.toSeal).toEqual([]);
	});

	it('sets only the values that changed, typed as the connection stores them', () => {
		const d = draft();
		d.values = {
			...d.values,
			base_url: ' https://mail2.example ',
			port: '9000',
			hosts: 'a.example\n\nc.example',
			verify: false
		};
		expect(buildUpdate(d).request.connectionParameterPatch).toEqual({
			set: {
				base_url: 'https://mail2.example',
				port: 9000,
				hosts: ['a.example', 'c.example'],
				verify: false
			}
		});
	});

	it('clears only a secret the person cleared, and only when it is clearable', () => {
		expect(
			buildUpdate(draft({ clearing: ['token', 'password'] })).request.connectionParameterPatch
		).toEqual({ clear: ['token'] });
	});

	it('renames when the name changed', () => {
		expect(buildUpdate(draft({ title: ' Mailbox ' })).request).toEqual({
			version: PROJECTION.version,
			title: 'Mailbox'
		});
	});
});

describe('missingFields', () => {
	it('accepts a required secret that is already set, and flags one being cleared', () => {
		expect(missingFields(draft())).toEqual([]);
		const d = draft({ clearing: ['password'] });
		expect(missingFields(d)).toEqual(['password']);
		d.values = { ...d.values, username: '' };
		expect(missingFields(d)).toEqual(['username', 'password']);
	});
});

describe('saveUpdate: offer, seal, save', () => {
	afterEach(() => vi.restoreAllMocks());

	it('asks for the offer, seals, then saves the same request with sealedSecrets', async () => {
		const order: string[] = [];
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer').mockImplementation(() => {
			order.push('offer');
			return Promise.resolve(offer());
		});
		const putSpy = vi.spyOn(core, 'updateConnection').mockImplementation(() => {
			order.push('save');
			return Promise.resolve({ connection: saved, success: true });
		});
		const seal = vi.fn((_o: SealOffer, secrets: Record<string, string>) => {
			order.push('seal');
			return Promise.resolve({ sealed: Object.keys(secrets) });
		});
		const built = buildUpdate(draft({ secrets: { password: 'p', token: ' t ' } }));

		const out = await saveUpdate('c1', built, (n) => ({ password: 'p', token: 't' })[n]!, {
			seal
		});

		expect(out).toEqual(saved);
		expect(order).toEqual(['offer', 'seal', 'save']);
		const offerReq = offerSpy.mock.calls[0][1];
		expect(offerReq.sealedSecrets).toBeUndefined();
		expect(seal).toHaveBeenCalledWith(offer().offer, { password: 'p', token: 't' });
		const putReq = putSpy.mock.calls[0][1];
		expect(putReq).toEqual({ ...offerReq, sealedSecrets: { sealed: ['password', 'token'] } });
	});

	it('saves without an offer when no secret is entered', async () => {
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer');
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockResolvedValue({ connection: saved, success: true });
		const built = buildUpdate(draft({ title: 'Renamed' }));
		await saveUpdate('c1', built, () => '');
		expect(offerSpy).not.toHaveBeenCalled();
		expect(putSpy.mock.calls[0][1]).toEqual({ version: PROJECTION.version, title: 'Renamed' });
		expect(putSpy.mock.calls[0][1].sealedSecrets).toBeUndefined();
	});

	it('asks for a fresh offer when the first has already expired', async () => {
		const now = 1_800_000_000_000;
		const offerSpy = vi
			.spyOn(core, 'connectionUpdateOffer')
			.mockResolvedValueOnce(offer(now / 1000 - 1))
			.mockResolvedValueOnce(offer(now / 1000 + 600));
		vi.spyOn(core, 'updateConnection').mockResolvedValue({ connection: saved, success: true });
		await saveUpdate('c1', buildUpdate(draft({ secrets: { password: 'p' } })), () => 'p', {
			now: () => now,
			seal: () => Promise.resolve({ s: 1 })
		});
		expect(offerSpy).toHaveBeenCalledTimes(2);
	});

	it('starts over once when the save says the offer expired', async () => {
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue(offer());
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockRejectedValueOnce(new ApiRequestError(400, 'offer_expired', 'The seal offer expired'))
			.mockResolvedValueOnce({ connection: saved, success: true });
		const seal = vi.fn(() => Promise.resolve({ s: 1 }));
		await saveUpdate('c1', buildUpdate(draft({ secrets: { password: 'p' } })), () => 'p', {
			seal
		});
		expect(offerSpy).toHaveBeenCalledTimes(2);
		expect(seal).toHaveBeenCalledTimes(2);
		expect(putSpy).toHaveBeenCalledTimes(2);
	});

	it('passes a version conflict through untouched', async () => {
		vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue(offer());
		vi.spyOn(core, 'updateConnection').mockRejectedValue(
			new ApiRequestError(409, 'version_conflict', 'Connection changed since it was opened')
		);
		const err = await saveUpdate(
			'c1',
			buildUpdate(draft({ secrets: { password: 'p' } })),
			() => 'p',
			{ seal: () => Promise.resolve({}) }
		).catch((e: unknown) => e);
		expect(isConflict(err)).toBe(true);
	});

	it('starts over once when the save returns 409 OFFER_STALE', async () => {
		const offerSpy = vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue(offer());
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockRejectedValueOnce(new ApiRequestError(409, 'OFFER_STALE', 'The offer no longer stands'))
			.mockResolvedValueOnce({ connection: saved, success: true });
		const seal = vi.fn(() => Promise.resolve({ s: 1 }));
		const out = await saveUpdate(
			'c1',
			buildUpdate(draft({ secrets: { password: 'p' } })),
			() => 'p',
			{
				seal
			}
		);
		expect(out).toEqual(saved);
		expect(offerSpy).toHaveBeenCalledTimes(2);
		expect(seal).toHaveBeenCalledTimes(2);
		expect(putSpy).toHaveBeenCalledTimes(2);
	});
});

describe('isConflict', () => {
	it('returns true only for 409 version_conflict, never OFFER_STALE or duplicate_title', () => {
		expect(
			isConflict(new ApiRequestError(409, 'version_conflict', 'Connection changed since opened'))
		).toBe(true);
		expect(isConflict(new ApiRequestError(409, 'OFFER_STALE', 'Stale offer'))).toBe(false);
		expect(isConflict(new ApiRequestError(409, 'duplicate_title', 'Title taken'))).toBe(false);
		expect(isConflict(new ApiRequestError(409, 'conflict', 'Generic conflict'))).toBe(false);
		expect(isConflict(new ApiRequestError(422, 'version_conflict', 'Wrong status'))).toBe(false);
	});
});

describe('fieldOfError', () => {
	it('finds the field a validation message names, by name or label', () => {
		const fields = editFields(BASIC);
		expect(fieldOfError('base_url must be https', fields)).toBe('base_url');
		expect(fieldOfError('Base URL is not valid', fields)).toBe('base_url');
		expect(fieldOfError('Something else went wrong', fields)).toBeNull();
	});
});

describe('settingsOf (SYN-981)', () => {
	it('lists the settings in order, secrets only as Set or Not set', () => {
		const lines = settingsOf(editFields(BASIC), {
			...PROJECTION,
			secretState: { ...PROJECTION.secretState, token: { configured: false, clearable: true } }
		});
		expect(lines.map((l) => [l.label, l.value, l.secret])).toEqual([
			['Username', 'runtara', false],
			['Password', 'Set', true],
			['Base URL', 'https://mail.example', false],
			['Port', '8026', false],
			['Hosts', 'a.example, b.example', false],
			['Verify TLS', 'Yes', false],
			['Token', 'Not set', true],
			['Account', 'acme', false]
		]);
	});

	it('leaves out empty values and never carries a secret value', () => {
		const lines = settingsOf(editFields(BASIC), {
			values: { base_url: 'https://httpbin.org', password: 'leaked?' },
			secretState: { password: { configured: true, clearable: false } },
			version: 'v'
		});
		expect(lines.map((l) => l.name)).toEqual(['password', 'base_url', 'verify', 'token']);
		expect(lines.find((l) => l.name === 'password')?.value).toBe('Set');
		expect(JSON.stringify(lines)).not.toContain('leaked?');
	});
});

describe('object/map fields (MCP extra_headers and tool_hints)', () => {
	const MCP: ConnectionType = {
		integrationId: 'mcp',
		displayName: 'MCP Server',
		formDefinition: {
			fields: {
				url: {
					type: 'string',
					label: 'Server URL',
					required: true,
					order: 0,
					access: 'read_write'
				},
				extra_headers: {
					type: 'object',
					label: 'Extra Headers',
					order: 1,
					access: 'read_write'
				},
				tool_hints: {
					type: 'object',
					label: 'Tool Hints',
					order: 2,
					access: 'read_write'
				}
			}
		}
	};

	const MCP_PROJECTION: ConnectionEditProjection = {
		values: {
			url: 'https://mcp.example.com/jsonrpc',
			extra_headers: { 'X-Team': '', 'X-Region': '' },
			tool_hints: { search_docs: 'Find docs' }
		},
		secretState: {},
		version: 'v1'
	};

	function mcpDraft(over: Partial<EditDraft> = {}): EditDraft {
		const fields = editFields(MCP);
		const original = initialValues(fields, MCP_PROJECTION);
		return {
			version: MCP_PROJECTION.version,
			title: 'MCP Prod',
			originalTitle: 'MCP Prod',
			integrationId: 'mcp',
			fields,
			original,
			values: {
				...original,
				extra_headers: { ...(original.extra_headers as Record<string, string>) },
				tool_hints: { ...(original.tool_hints as Record<string, string>) }
			},
			secrets: {},
			clearing: [],
			secretState: MCP_PROJECTION.secretState,
			...over
		};
	}

	afterEach(() => vi.restoreAllMocks());

	it('marks object fields as object control and sets secretMap on MCP extra_headers', () => {
		const fields = editFields(MCP);
		const extraHeaders = fields.find((f) => f.name === 'extra_headers');
		const toolHints = fields.find((f) => f.name === 'tool_hints');
		expect(extraHeaders?.control).toBe('object');
		expect(extraHeaders?.secretMap).toBe(true);
		expect(toolHints?.control).toBe('object');
		expect(toolHints?.secretMap).toBeUndefined();
	});

	it('formats MCP extra_headers in settingsOf as headerName: Set without leaking values', () => {
		const lines = settingsOf(editFields(MCP), {
			...MCP_PROJECTION,
			values: {
				...MCP_PROJECTION.values,
				extra_headers: { 'X-Team': 'leaked-secret', 'X-Region': '' }
			}
		});
		const headersLine = lines.find((l) => l.name === 'extra_headers');
		const hintsLine = lines.find((l) => l.name === 'tool_hints');
		expect(headersLine).toEqual({
			name: 'extra_headers',
			label: 'Extra Headers',
			value: 'X-Team: Set\nX-Region: Set',
			secret: true
		});
		expect(hintsLine).toEqual({
			name: 'tool_hints',
			label: 'Tool Hints',
			value: 'search_docs: Find docs',
			secret: false
		});
		expect(JSON.stringify(lines)).not.toContain('leaked-secret');
	});

	it('ignores newly added blank extra_headers rows without triggering a spurious patch', () => {
		const d = mcpDraft();
		d.values = {
			...d.values,
			extra_headers: { 'X-Team': '', 'X-Region': '', 'X-Unfinished': '   ' }
		};
		const built = buildUpdate(d);
		expect(built.changes).toBe(false);
		expect(built.request).toEqual({ version: 'v1' });
		expect(built.toSeal).toEqual([]);
	});

	it('keeps unchanged extra_headers as "" and marks added/replaced headers with $entered', () => {
		const d = mcpDraft();
		d.values = {
			...d.values,
			extra_headers: { 'X-Team': '', 'X-New': 'new-secret' }
		};
		const built = buildUpdate(d);
		expect(built.changes).toBe(true);
		expect(built.toSeal).toEqual(['extra_headers.X-New']);
		expect(built.request).toEqual({
			version: 'v1',
			connectionParameterPatch: {
				set: {
					extra_headers: {
						'X-Team': '',
						'X-New': { $entered: true }
					}
				}
			}
		});
	});

	it('sends empty object when all extra_headers are removed', () => {
		const d = mcpDraft();
		d.values = { ...d.values, extra_headers: {} };
		const built = buildUpdate(d);
		expect(built.changes).toBe(true);
		expect(built.toSeal).toEqual([]);
		expect(built.request.connectionParameterPatch).toEqual({
			set: { extra_headers: {} }
		});
	});

	it('seals extra_headers entries under offer.fields mapped names during saveUpdate', async () => {
		const d = mcpDraft();
		d.values = {
			...d.values,
			extra_headers: { 'X-Team': '', 'X-Region': 'eu-secret', 'X-New': 'new-secret' }
		};
		const built = buildUpdate(d);
		vi.spyOn(core, 'connectionUpdateOffer').mockResolvedValue({
			connectionId: 'cn_mcp',
			fields: {
				'extra_headers.X-Region': 'xh_region_hash',
				'extra_headers.X-New': 'xh_new_hash'
			},
			notAfter: null,
			offer: offer().offer
		});
		const putSpy = vi
			.spyOn(core, 'updateConnection')
			.mockResolvedValue({ connection: saved, success: true });
		const seal = vi.fn((_o: SealOffer, secrets: Record<string, string>) =>
			Promise.resolve({ sealedKeys: Object.keys(secrets) })
		);

		await saveUpdate(
			'cn_mcp',
			built,
			(key) =>
				({ 'extra_headers.X-Region': 'eu-secret', 'extra_headers.X-New': 'new-secret' })[key] ?? '',
			{ seal }
		);

		expect(seal).toHaveBeenCalledWith(offer().offer, {
			xh_region_hash: 'eu-secret',
			xh_new_hash: 'new-secret'
		});
		expect(putSpy.mock.calls[0][1].sealedSecrets).toEqual({
			sealedKeys: ['xh_region_hash', 'xh_new_hash']
		});
	});

	it('sends changed tool_hints under set and checks required object fields in missingFields', () => {
		const d = mcpDraft();
		d.values = {
			...d.values,
			tool_hints: { search_docs: 'Updated hint', fetch_item: 'Fetch by ID' }
		};
		const built = buildUpdate(d);
		expect(built.changes).toBe(true);
		expect(built.request.connectionParameterPatch).toEqual({
			set: {
				tool_hints: { search_docs: 'Updated hint', fetch_item: 'Fetch by ID' }
			}
		});

		const reqType: ConnectionType = {
			integrationId: 'custom',
			displayName: 'Custom',
			formDefinition: {
				fields: {
					headers: { type: 'object', label: 'Headers', required: true, access: 'read_write' }
				}
			}
		};
		const reqFields = editFields(reqType);
		const emptyDraft: EditDraft = {
			version: 'v1',
			title: 'C',
			originalTitle: 'C',
			fields: reqFields,
			original: { headers: {} },
			values: { headers: {} },
			secrets: {},
			clearing: [],
			secretState: {}
		};
		expect(missingFields(emptyDraft)).toEqual(['headers']);
		emptyDraft.values = { headers: { Authorization: 'token' } };
		expect(missingFields(emptyDraft)).toEqual([]);
	});
});

describe('M2c schema extras: ControlKind variants, enabled, sections, validUntil, rateLimitConfig', () => {
	const RICH_TYPE: ConnectionType = {
		integrationId: 'rich_app',
		displayName: 'Rich App',
		formDefinition: {
			sections: [
				{ id: 'general', label: 'General', order: 10 },
				{
					id: 'hidden_sec',
					label: 'Hidden',
					order: 20,
					conditions: {
						visible: {
							type: 'operation',
							op: 'EQ',
							arguments: [
								{ valueType: 'reference', value: 'mode' },
								{ valueType: 'immediate', value: 'enterprise' }
							]
						}
					}
				}
			],
			fields: {
				mode: {
					type: 'string',
					label: 'Mode',
					order: 1,
					section: 'general',
					control: {
						kind: 'radio',
						options: [
							{ value: 'standard', label: 'Standard' },
							{ value: 'enterprise', label: 'Enterprise' }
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
				tags: {
					type: 'array',
					label: 'Tags',
					order: 3,
					control: { kind: 'tags' }
				},
				window_dates: {
					type: 'array',
					label: 'Active Dates',
					order: 4,
					control: { kind: 'date_range' }
				},
				port_range: {
					type: 'array',
					label: 'Port Range',
					order: 5,
					control: { kind: 'number_range' }
				},
				sync_date: {
					type: 'string',
					label: 'Sync Date',
					order: 6,
					control: { kind: 'date' }
				},
				sync_at: {
					type: 'string',
					label: 'Sync At',
					order: 7,
					control: { kind: 'datetime' }
				},
				org_lookup: {
					type: 'string',
					label: 'Organization',
					order: 8,
					control: {
						kind: 'lookup',
						options: [{ value: 'org_1', label: 'Acme Corp' }]
					}
				},
				cert_file: {
					type: 'file',
					label: 'Certificate',
					order: 9,
					control: { kind: 'file' }
				},
				kv_meta: {
					type: 'object',
					label: 'Metadata',
					order: 10,
					control: { kind: 'key_value' }
				},
				enterprise_key: {
					type: 'string',
					label: 'Enterprise Key',
					order: 11,
					required: true,
					section: 'hidden_sec',
					conditions: {
						enabled: {
							type: 'operation',
							op: 'EQ',
							arguments: [
								{ valueType: 'reference', value: 'mode' },
								{ valueType: 'immediate', value: 'enterprise' }
							]
						}
					}
				}
			}
		}
	};

	const RICH_PROJECTION: ConnectionEditProjection = {
		values: {
			mode: 'standard',
			scopes: ['read'],
			tags: ['alpha', 'beta'],
			window_dates: ['2026-01-01', '2026-01-31'],
			port_range: [8000, 9000],
			sync_date: '2026-05-01',
			sync_at: '2026-05-01T10:30',
			org_lookup: 'org_1',
			cert_file: { blobId: 'bl_1' },
			kv_meta: { env: 'prod' }
		},
		secretState: {},
		version: 'v1'
	};

	it('maps all ControlKind variants, initializes drafts, and formats settingsOf cleanly', () => {
		const fields = editFields(RICH_TYPE);
		expect(Object.fromEntries(fields.map((f) => [f.name, f.control]))).toEqual({
			mode: 'radio',
			scopes: 'multi_select',
			tags: 'tags',
			window_dates: 'date_range',
			port_range: 'number_range',
			sync_date: 'date',
			sync_at: 'datetime',
			org_lookup: 'lookup',
			cert_file: 'file',
			kv_meta: 'object',
			enterprise_key: 'text'
		});

		const init = initialValues(fields, RICH_PROJECTION);
		expect(init.scopes).toEqual(['read']);
		expect(init.tags).toEqual(['alpha', 'beta']);
		expect(init.window_dates).toEqual(['2026-01-01', '2026-01-31']);
		expect(init.port_range).toEqual(['8000', '9000']);
		expect(init.cert_file).toContain('"blobId": "bl_1"');

		const lines = settingsOf(fields, RICH_PROJECTION, RICH_TYPE.formDefinition.sections);
		expect(lines.find((l) => l.name === 'mode')?.value).toBe('Standard');
		expect(lines.find((l) => l.name === 'scopes')?.value).toBe('Read');
		expect(lines.find((l) => l.name === 'tags')?.value).toBe('alpha, beta');
		expect(lines.find((l) => l.name === 'window_dates')?.value).toBe('2026-01-01 – 2026-01-31');
		expect(lines.find((l) => l.name === 'port_range')?.value).toBe('8000 – 9000');
		expect(lines.find((l) => l.name === 'org_lookup')?.value).toBe('Acme Corp');
		// Field inside hidden_sec is excluded by section visibility
		expect(lines.find((l) => l.name === 'enterprise_key')).toBeUndefined();
	});

	it('skips disabled required fields in missingFields and respects section visibility', () => {
		const fields = editFields(RICH_TYPE);
		const original = initialValues(fields, RICH_PROJECTION);
		const d: EditDraft = {
			version: 'v1',
			title: 'Rich App',
			originalTitle: 'Rich App',
			sections: RICH_TYPE.formDefinition.sections,
			fields,
			original,
			values: { ...original, mode: 'standard', enterprise_key: '' },
			secrets: {},
			clearing: [],
			secretState: {}
		};
		expect(
			visibleFields(fields, d.values, d.sections).some((f) => f.name === 'enterprise_key')
		).toBe(false);
		expect(
			isFieldEnabled(
				fields.find((f) => f.name === 'enterprise_key')!,
				d.values
			)
		).toBe(false);
		expect(missingFields(d)).toEqual([]);

		// Even if visible, a disabled required field does not fail missingFields
		const noSectionHidden: EditDraft = { ...d, sections: undefined };
		expect(missingFields(noSectionHidden)).toEqual([]);

		// Once enabled, missing required field is reported
		noSectionHidden.values = { ...noSectionHidden.values, mode: 'enterprise' };
		expect(missingFields(noSectionHidden)).toEqual(['enterprise_key']);
	});

	it('serializes updated multi_select, tags, number_range, date_range, file, validUntil, and rateLimitConfig', () => {
		const fields = editFields(RICH_TYPE);
		const original = initialValues(fields, RICH_PROJECTION);
		const d: EditDraft = {
			version: 'v1',
			title: 'Rich App',
			originalTitle: 'Rich App',
			sections: RICH_TYPE.formDefinition.sections,
			fields,
			original,
			values: {
				...original,
				scopes: ['read', 'write'],
				tags: ['alpha', 'gamma'],
				port_range: ['8080', '9090'],
				window_dates: ['2026-02-01', '2026-02-28'],
				cert_file: '{"blobId":"bl_2"}'
			},
			secrets: {},
			clearing: [],
			secretState: {}
		};
		const built = buildUpdate(d);
		expect(built.changes).toBe(true);
		expect(built.request.connectionParameterPatch?.set).toEqual({
			scopes: ['read', 'write'],
			tags: ['alpha', 'gamma'],
			port_range: [8080, 9090],
			window_dates: ['2026-02-01', '2026-02-28'],
			cert_file: { blobId: 'bl_2' }
		});
	});

	it('sets buildUpdate.changes when only validUntil or rateLimitConfig changes and never sends empty validUntil', () => {
		const dEmpty = draft({ validUntil: '', originalValidUntil: '' });
		expect(buildUpdate(dEmpty).changes).toBe(false);
		expect(buildUpdate(dEmpty).request.validUntil).toBeUndefined();

		const dCleared = draft({ validUntil: '', originalValidUntil: '2026-12-31T12:00' });
		expect(buildUpdate(dCleared).request.validUntil).toBeUndefined();
		expect(buildUpdate(dCleared).changes).toBe(false);

		const dValidUntil = draft({ validUntil: '2027-06-15T14:30', originalValidUntil: '' });
		const bValid = buildUpdate(dValidUntil);
		expect(bValid.changes).toBe(true);
		expect(bValid.request.validUntil).toBe(toRfc3339('2027-06-15T14:30'));

		const dRateLimit = draft({
			rateLimitConfig: { ...DEFAULT_RATE_LIMIT_CONFIG, requestsPerSecond: 25 },
			originalRateLimitConfig: { ...DEFAULT_RATE_LIMIT_CONFIG }
		});
		const bRate = buildUpdate(dRateLimit);
		expect(bRate.changes).toBe(true);
		expect(bRate.request.rateLimitConfig).toEqual({
			...DEFAULT_RATE_LIMIT_CONFIG,
			requestsPerSecond: 25
		});

		const dRateUnchanged = draft({
			rateLimitConfig: { ...DEFAULT_RATE_LIMIT_CONFIG },
			originalRateLimitConfig: { ...DEFAULT_RATE_LIMIT_CONFIG }
		});
		expect(buildUpdate(dRateUnchanged).changes).toBe(false);
		expect(buildUpdate(dRateUnchanged).request.rateLimitConfig).toBeUndefined();
	});

	it('converts timestamps between RFC3339 and datetime-local safely', () => {
		expect(toRfc3339('')).toBeUndefined();
		expect(toRfc3339('   ')).toBeUndefined();
		expect(toRfc3339('2027-01-01')).toBe('2027-01-01T00:00:00.000Z');
		expect(toDatetimeLocal('')).toBe('');
		expect(toDatetimeLocal(null)).toBe('');
		expect(toDatetimeLocal('2027-01-01T09:15')).toBe('2027-01-01T09:15');
		expect(toDatetimeLocal('2027-01-01T09:15:00Z')).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/);
	});

	it('includes spaceId and tags in buildUpdate only when placement changed', () => {
		const unchanged = draft({
			spaceId: 'sp_top',
			originalSpaceId: 'sp_top',
			tags: ['sp_eu'],
			originalTags: ['sp_eu']
		});
		expect(buildUpdate(unchanged).changes).toBe(false);
		expect(buildUpdate(unchanged).request.spaceId).toBeUndefined();
		expect(buildUpdate(unchanged).request.tags).toBeUndefined();

		const moved = draft({
			spaceId: 'sp_gtm',
			originalSpaceId: 'sp_top',
			tags: ['sp_eu'],
			originalTags: ['sp_eu']
		});
		const bMoved = buildUpdate(moved);
		expect(bMoved.changes).toBe(true);
		expect(bMoved.request.spaceId).toBe('sp_gtm');
		expect(bMoved.request.tags).toBeUndefined();

		const retagged = draft({
			spaceId: 'sp_top',
			originalSpaceId: 'sp_top',
			tags: [],
			originalTags: ['sp_eu']
		});
		const bRetagged = buildUpdate(retagged);
		expect(bRetagged.changes).toBe(true);
		expect(bRetagged.request.spaceId).toBeUndefined();
		expect(bRetagged.request.tags).toEqual([]);
	});
});

describe('http_api_key send_in header/query mode', () => {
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

	const HTTP_API_KEY: ConnectionType = {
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

	const LEGACY_PROJECTION: ConnectionEditProjection = {
		values: {
			send_in: 'header',
			header_name: 'X-API-Key',
			base_url: 'https://api.example.com'
		},
		secretState: {
			api_key: { configured: true, clearable: false }
		},
		version: 'v1'
	};

	function apiKeyDraft(
		projection: ConnectionEditProjection = LEGACY_PROJECTION,
		over: Partial<EditDraft> = {}
	): EditDraft {
		const fields = editFields(HTTP_API_KEY);
		const original = initialValues(fields, projection);
		return {
			version: projection.version,
			title: 'Example API',
			originalTitle: 'Example API',
			integrationId: 'http_api_key',
			fields,
			original,
			values: { ...original },
			secrets: {},
			clearing: [],
			secretState: projection.secretState,
			...over
		};
	}

	it('projects legacy header connections cleanly with no spurious diff', () => {
		const d = apiKeyDraft();
		expect(d.values.send_in).toBe('header');
		expect(visibleFields(d.fields, d.values).map((f) => f.name)).toEqual([
			'api_key',
			'send_in',
			'header_name',
			'value_format',
			'base_url'
		]);
		expect(missingFields(d)).toEqual([]);
		const built = buildUpdate(d);
		expect(built.changes).toBe(false);
		expect(built.request).toEqual({ version: 'v1' });
		expect(built.toSeal).toEqual([]);

		// Even if send_in were absent in a raw projection, NOT(EQ(send_in, "query")) keeps header fields visible with no spurious diff.
		const rawProjection: ConnectionEditProjection = {
			values: { header_name: 'X-API-Key', base_url: 'https://api.example.com' },
			secretState: { api_key: { configured: true, clearable: false } },
			version: 'v1'
		};
		const dRaw = apiKeyDraft(rawProjection);
		expect(visibleFields(dRaw.fields, dRaw.values).map((f) => f.name)).toEqual([
			'api_key',
			'send_in',
			'header_name',
			'value_format',
			'base_url'
		]);
		expect(buildUpdate(dRaw).changes).toBe(false);
	});

	it('switches header -> query: requires query_param, omits hidden header fields, and builds set + write patch', () => {
		const d = apiKeyDraft();
		// Even if header_name was touched before switching modes, switching to query hides it and excludes it from set.
		d.values = {
			...d.values,
			header_name: 'X-Custom-Unused',
			send_in: 'query'
		};
		expect(visibleFields(d.fields, d.values).map((f) => f.name)).toEqual([
			'api_key',
			'send_in',
			'query_param',
			'base_url'
		]);
		expect(missingFields(d)).toEqual(['query_param']);

		d.values = { ...d.values, query_param: '  api_key  ' };
		d.secrets = { api_key: 'sk_new_query_key' };
		expect(missingFields(d)).toEqual([]);

		const built = buildUpdate(d);
		expect(built.changes).toBe(true);
		expect(built.toSeal).toEqual(['api_key']);
		expect(built.request).toEqual({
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
		});
		expect(JSON.stringify(built.request)).not.toContain('sk_new_query_key');
		expect(built.request.connectionParameterPatch?.set).not.toHaveProperty('header_name');
		expect(built.request.connectionParameterPatch?.set).not.toHaveProperty('value_format');
	});
});
