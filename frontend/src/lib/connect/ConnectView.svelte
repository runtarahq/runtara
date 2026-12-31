<script lang="ts">
	import { goto } from '$app/navigation';
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type {
		ConnectionFormField,
		ConnectionSummary,
		ConnectionTestResult,
		ConnectionType,
		CreateConnectionRequest,
		RateLimitConfigDto,
		SshKeyscanKey
	} from '#lib/api/types.js';
	import { safePath } from '#lib/app/access.js';
	import { spaceHref, spaceTree } from '#lib/app/app.svelte.js';
	import { notify } from '#lib/app/notices.svelte.js';
	import { can } from '#lib/app/session.svelte.js';
	import SectionHead from '#lib/items/SectionHead.svelte';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Status from '#lib/ui/Status.svelte';
	import { evalCondition, primitiveStr, strVal } from './form-conditions';
	import ObjectMapField from './ObjectMapField.svelte';
	import { sealSecrets } from './seal';
	import { appendTrustedHostKey, fetchSshHostKeys, parseHostKeyLines } from './ssh-keyscan';
	import SignInNotes from './SignInNotes.svelte';
	import TestResultNote from './TestResultNote.svelte';
	import { openSignInWindow, SignInFlow } from './sign-in.svelte';
	import { DEFAULT_RATE_LIMIT_CONFIG, stale, toRfc3339 } from './update-connection';

	// Connecting an app (08, "Connect an app"): pick the app, use a connection the workspace
	// already has, or make a new one. Keys are sealed in the browser before they are sent.
	setPage({ plain: [{ label: 'Connect an app' }] });
	const tree = $derived(spaceTree());
	const allowed = $derived(can('connection:create'));

	let types = $state<ConnectionType[] | null>(null);
	let existing = $state<ConnectionSummary[]>([]);
	let loadError = $state(false);
	function load() {
		loadError = false;
		Promise.all([
			core.connectionTypes(),
			core.connections({ spaceId: tree.top.id, deep: true, size: 200 })
		]).then(
			([t, c]) => {
				types = t.connectionTypes;
				existing = c.data.content;
			},
			() => (loadError = true)
		);
	}
	load();

	// ?app= names the app (an integration id or its name, as a "Connect" button gives it).
	const wanted = $derived(page.url.searchParams.get('app'));
	const returnTo = $derived(safePath(page.url.searchParams.get('return')));
	// Cancel (SYN-982): back to where Connect was opened from, else the connections of the space
	// it was opened for (the workspace's when none).
	const cancelHref = $derived.by(() => {
		if (returnTo) return returnTo;
		const tree = spaceTree();
		const asked = page.url.searchParams.get('space');
		const sid = asked && tree.get(asked) ? asked : tree.top.id;
		return spaceHref(sid, 'library', undefined, 'connections');
	});
	const type = $derived(
		types?.find(
			(t) => t.integrationId === wanted || t.displayName.toLowerCase() === wanted?.toLowerCase()
		) ?? null
	);
	function choose(t: ConnectionType | null) {
		const u = new URL(page.url.href);
		if (t) u.searchParams.set('app', t.integrationId);
		else u.searchParams.delete('app');
		void goto(u);
	}

	let search = $state('');
	let category = $state<string | null>(null);
	const categories = $derived.by(() => {
		const out: string[] = [];
		for (const t of types ?? []) {
			const c = t.category?.trim();
			if (c && !out.includes(c)) out.push(c);
		}
		return out.sort((a, b) => a.localeCompare(b));
	});
	const shown = $derived(
		(types ?? []).filter((t) => {
			if (category && (t.category?.trim() ?? '') !== category) return false;
			return `${t.displayName} ${t.category ?? ''} ${t.summary ?? ''} ${t.description ?? ''}`
				.toLowerCase()
				.includes(search.trim().toLowerCase());
		})
	);
	const have = $derived(
		type
			? existing.filter(
					(c) =>
						c.app.toLowerCase() === type.displayName.toLowerCase() ||
						c.app.toLowerCase() === type.integrationId.toLowerCase()
				)
			: []
	);
	// A type connected by signing in to the app (OAuth): saved, then signed in to (SYN-982).
	const signsIn = $derived(!!type?.oauthConfig);
	const managedApps = $derived(type?.managedApps ?? []);
	/** The platform's app to sign in with, or null for the workspace's own app's id and secret. */
	let managedApp = $state<string | null>(null);
	// A platform app stands in for the client id and secret of one's own.
	const OWN_APP_FIELDS = new Set(['client_id', 'client_secret']);
	const allFields = $derived(
		Object.entries(type?.formDefinition.fields ?? {}).sort(
			([, a], [, b]) => (a.order ?? Number.MAX_SAFE_INTEGER) - (b.order ?? Number.MAX_SAFE_INTEGER)
		)
	);

	type FormValue = string | number | boolean | string[] | Record<string, string>;

	let title = $state('');
	let spaceId = $state('');
	let values = $state<Record<string, FormValue>>({});
	let tagDrafts = $state<Record<string, string>>({});
	let validUntil = $state('');
	let rateLimitEnabled = $state(false);
	let rateLimitConfig = $state<RateLimitConfigDto>({ ...DEFAULT_RATE_LIMIT_CONFIG });
	let brokenIcons = $state<Record<string, boolean>>({});
	let saving = $state(false);
	let error = $state<string | null>(null);

	// SFTP host-key scan state (inspect fingerprints before trusting into host_keys).
	let keyscanBusy = $state(false);
	let keyscanError = $state<string | null>(null);
	let scannedKeys = $state<SshKeyscanKey[]>([]);

	function safeIconUrl(url: string | null | undefined): string | null {
		const trimmed = url?.trim();
		if (!trimmed) return null;
		if (trimmed.startsWith('/') && !trimmed.startsWith('//')) return trimmed;
		try {
			const parsed = new URL(trimmed);
			if (parsed.protocol === 'https:' || parsed.protocol === 'http:') return trimmed;
		} catch {
			return null;
		}
		return null;
	}

	function fieldOptions(f: ConnectionFormField): Array<{ value: string; label: string }> {
		if (f.control?.options?.length) {
			return f.control.options.map((opt) => ({
				value: primitiveStr(opt.value),
				label: opt.label
			}));
		}
		if (f.enumValues?.length) {
			return f.enumValues.map((v) => {
				const text = primitiveStr(v);
				return { value: text, label: text };
			});
		}
		return [];
	}

	type ResolvedControlKind =
		| 'text'
		| 'textarea'
		| 'secret_textarea'
		| 'password'
		| 'number'
		| 'toggle'
		| 'select'
		| 'multi_select'
		| 'radio'
		| 'date'
		| 'datetime'
		| 'date_range'
		| 'number_range'
		| 'tags'
		| 'key_value'
		| 'lookup'
		| 'file';

	function controlKindOf(f: ConnectionFormField): ResolvedControlKind {
		const declared = f.control?.kind;
		const options = fieldOptions(f);
		switch (declared) {
			case 'text':
				return options.length ? 'select' : 'text';
			case 'textarea':
				return 'textarea';
			case 'secret_textarea':
				return 'secret_textarea';
			case 'password':
				return 'password';
			case 'number':
				return 'number';
			case 'toggle':
				return 'toggle';
			case 'select':
				return 'select';
			case 'multi_select':
				return 'multi_select';
			case 'radio':
				return 'radio';
			case 'date':
				return 'date';
			case 'datetime':
				return 'datetime';
			case 'date_range':
				return 'date_range';
			case 'number_range':
				return 'number_range';
			case 'tags':
				return 'tags';
			case 'key_value':
				return 'key_value';
			case 'lookup':
				return 'lookup';
			case 'file':
				return 'file';
			default:
				if (options.length) return 'select';
				if (f.type === 'boolean') return 'toggle';
				if (f.type === 'object') return 'key_value';
				if (f.type === 'array') return 'textarea';
				if (f.type === 'number' || f.type === 'integer') return 'number';
				if (f.format === 'date') return 'date';
				if (f.format === 'datetime') return 'datetime';
				return f.secret ? 'password' : 'text';
		}
	}

	const definedSections = $derived(type?.formDefinition.sections ?? []);
	const sectionById = $derived(new Map(definedSections.map((s) => [s.id, s])));
	const visibleSections = $derived(
		definedSections
			.filter((s) => evalCondition(s.conditions?.visible, values))
			.sort((a, b) => (a.order ?? 0) - (b.order ?? 0) || a.id.localeCompare(b.id))
	);

	function isFieldVisible(name: string, f: ConnectionFormField): boolean {
		if (managedApp && OWN_APP_FIELDS.has(nOrName(name))) return false;
		if (f.section) {
			const sec = sectionById.get(f.section);
			if (sec && !evalCondition(sec.conditions?.visible, values)) return false;
		}
		return evalCondition(f.conditions?.visible, values);
	}

	function nOrName(name: string): string {
		return name;
	}

	function isFieldEnabled(f: ConnectionFormField): boolean {
		if (f.section) {
			const sec = sectionById.get(f.section);
			if (sec && !evalCondition(sec.conditions?.enabled, values)) return false;
		}
		return evalCondition(f.conditions?.enabled, values);
	}

	const fields = $derived(allFields.filter(([n, f]) => isFieldVisible(n, f)));
	const hasSections = $derived(definedSections.length > 0);
	const unsectionedFields = $derived(
		fields.filter(([, f]) => !f.section || !sectionById.has(f.section))
	);
	const sectionedGroups = $derived(
		visibleSections
			.map((sec) => ({
				section: sec,
				fields: fields.filter(([, f]) => f.section === sec.id)
			}))
			.filter((group) => group.fields.length > 0)
	);

	const fieldRequired = (f: ConnectionFormField): boolean =>
		isFieldEnabled(f) &&
		(!!f.required || (!!f.conditions?.required && evalCondition(f.conditions.required, values)));

	const allSealedSet = $derived(
		new Set(type?.sealedFields ?? allFields.filter(([, f]) => f.secret).map(([n]) => n))
	);
	const trimmedSet = $derived(new Set(type?.trimmedFields ?? []));
	const firstDimension = $derived(tree.firstDimension());
	const spaces = $derived(
		tree.spaces.filter(
			(s) => s.parentId !== null && s.dimensionId === (firstDimension?.id ?? s.dimensionId)
		)
	);

	// A fresh form for each app; only reset when the picked app changes (never on background SSE space updates).
	let initializedFor = '';
	$effect(() => {
		const currentType = type;
		if (!currentType) {
			initializedFor = '';
			return;
		}
		if (initializedFor === currentType.integrationId) return;
		initializedFor = currentType.integrationId;
		untrack(() => {
			const base = currentType.displayName;
			const taken = (n: string) => existing.some((c) => c.title.toLowerCase() === n.toLowerCase());
			let n = base;
			for (let i = 2; taken(n); i++) n = `${base} ${i}`;
			title = n;
			const requestedSpace = page.url.searchParams.get('space');
			spaceId =
				requestedSpace && spaces.some((s) => s.id === requestedSpace)
					? requestedSpace
					: tree.top.id;
			const defaults: Record<string, FormValue> = {};
			for (const [fieldName, f] of Object.entries(currentType.formDefinition.fields ?? {})) {
				const kind = controlKindOf(f);
				if (kind === 'key_value') {
					const obj: Record<string, string> = {};
					if (f.default && typeof f.default === 'object' && !Array.isArray(f.default)) {
						for (const [k, v] of Object.entries(f.default as Record<string, unknown>)) {
							const trimmedKey = k.trim();
							if (trimmedKey) obj[trimmedKey] = primitiveStr(v);
						}
					}
					defaults[fieldName] = obj;
				} else if (kind === 'multi_select' || kind === 'tags') {
					if (Array.isArray(f.default)) {
						defaults[fieldName] = f.default.map(primitiveStr).filter(Boolean);
					} else if (typeof f.default === 'string' && f.default.trim()) {
						defaults[fieldName] = f.default
							.split(',')
							.map((s) => s.trim())
							.filter(Boolean);
					} else {
						defaults[fieldName] = [];
					}
				} else if (kind === 'date_range' || kind === 'number_range') {
					defaults[fieldName] = Array.isArray(f.default)
						? [primitiveStr(f.default[0]), primitiveStr(f.default[1])]
						: ['', ''];
				} else if (kind === 'toggle') {
					defaults[fieldName] = f.default === true || f.default === 'true';
				} else if (f.default !== undefined && f.default !== null) {
					defaults[fieldName] = Array.isArray(f.default)
						? f.default.map(primitiveStr).filter(Boolean).join('\n')
						: primitiveStr(f.default);
				}
			}
			values = defaults;
			tagDrafts = {};
			validUntil = '';
			rateLimitEnabled = false;
			rateLimitConfig = currentType.defaultRateLimitConfig
				? { ...currentType.defaultRateLimitConfig }
				: { ...DEFAULT_RATE_LIMIT_CONFIG };
			managedApp = currentType.managedApps?.[0]?.id ?? null;
			tested = null;
			testError = null;
			created = null;
			signIn.error = null;
			signIn.stopped = false;
			error = null;
			keyscanError = null;
			scannedKeys = [];
		});
	});
	function objectVal(v: unknown): Record<string, string> {
		if (!v || typeof v !== 'object' || Array.isArray(v)) return {};
		return v as Record<string, string>;
	}

	function arrayVal(v: unknown): string[] {
		if (!Array.isArray(v)) return [];
		return v.map(primitiveStr).filter(Boolean);
	}

	function rangePair(v: unknown): [string, string] {
		if (!Array.isArray(v)) return ['', ''];
		return [primitiveStr(v[0]), primitiveStr(v[1])];
	}

	function setRangePart(name: string, index: 0 | 1, part: string) {
		const [a, b] = rangePair(values[name]);
		values[name] = index === 0 ? [part, b] : [a, part];
	}

	function toggleMultiSelectOption(name: string, optionValue: string, checked: boolean) {
		const current = arrayVal(values[name]);
		if (checked) {
			if (!current.includes(optionValue)) values[name] = [...current, optionValue];
		} else {
			values[name] = current.filter((item) => item !== optionValue);
		}
	}

	function effectiveTags(name: string): string[] {
		const base = arrayVal(values[name]);
		const draft = (tagDrafts[name] ?? '').trim();
		if (!draft) return base;
		const extras = draft
			.split(',')
			.map((s) => s.trim())
			.filter(Boolean);
		const out = [...base];
		for (const tag of extras) {
			if (!out.includes(tag)) out.push(tag);
		}
		return out;
	}

	function commitTagDraft(name: string) {
		const draft = (tagDrafts[name] ?? '').trim();
		if (!draft) {
			tagDrafts[name] = '';
			return;
		}
		values[name] = effectiveTags(name);
		tagDrafts[name] = '';
	}

	function removeTag(name: string, tag: string) {
		values[name] = arrayVal(values[name]).filter((item) => item !== tag);
	}

	function hasObjectEntry(v: unknown): boolean {
		const map = objectVal(v);
		return Object.entries(map).some(
			([k, val]) => k.trim().length > 0 && primitiveStr(val).trim().length > 0
		);
	}

	const missing = $derived(
		!title.trim() ||
			fields.some(([n, f]) => {
				if (!fieldRequired(f)) return false;
				const kind = controlKindOf(f);
				if (kind === 'toggle') return false;
				if (kind === 'key_value') return !hasObjectEntry(values[n]);
				if (kind === 'multi_select') {
					return fieldOptions(f).length > 0
						? arrayVal(values[n]).length === 0
						: effectiveTags(n).length === 0;
				}
				if (kind === 'tags') return effectiveTags(n).length === 0;
				if (kind === 'date_range' || kind === 'number_range') {
					const [a, b] = rangePair(values[n]);
					return !a.trim() || !b.trim();
				}
				return !strVal(values[n]).trim();
			})
	);

	function parseArrayLines(raw: string): string[] {
		return parseHostKeyLines(raw);
	}

	async function scanSshHostKey() {
		const host = strVal(values.host).trim();
		if (!host || keyscanBusy) return;
		keyscanBusy = true;
		keyscanError = null;
		scannedKeys = [];
		try {
			const res = await fetchSshHostKeys(host, values.port);
			scannedKeys = res.keys;
			keyscanError = res.error;
		} finally {
			keyscanBusy = false;
		}
	}

	function trustScannedKey(publicKey: string) {
		values.host_keys = appendTrustedHostKey(strVal(values.host_keys), publicKey);
	}

	// Signing in after saving (SYN-982): the connection saved, then its app signed in to.
	const signIn = new SignInFlow();
	/** The connection this form saved, still to be signed in to. */
	let created = $state<{ id: string; title: string } | null>(null);

	async function finishSignIn(c: { id: string; title: string }, win: Window | null) {
		const done = await signIn.start(c.id, win);
		if (!done) return;
		created = null;
		values = {};
		notify(
			done.pending
				? {
						tone: 'plain',
						title: `${c.title} is signed in`,
						text: 'A member confirms it on its page before workflows can use it.'
					}
				: { tone: 'plain', title: `${c.title} is connected`, text: 'Workflows can use it now.' }
		);
		await goto(returnTo ?? `/connections/${c.id}`);
	}

	/** The request the form would save, and the fields whose values are to be sealed. */
	function formRequest(t: ConnectionType): {
		req: CreateConnectionRequest;
		secretsToSeal: string[];
	} {
		const connectionParameters: Record<string, unknown> = {};
		if (signsIn && managedApp) connectionParameters.oauth_app = managedApp;
		const secretsToSeal: string[] = [];
		for (const [n, f] of fields) {
			const kind = controlKindOf(f);
			const requiredNow = fieldRequired(f);
			if (kind === 'key_value') {
				const rawMap = objectVal(values[n]);
				if (t.integrationId === 'mcp' && n === 'extra_headers') {
					const headers: Record<string, unknown> = {};
					for (const [rawKey, rawVal] of Object.entries(rawMap)) {
						const key = rawKey.trim();
						if (!key || !rawVal.trim()) continue;
						headers[key] = { $entered: true };
						secretsToSeal.push(`${n}.${key}`);
					}
					if (Object.keys(headers).length || requiredNow) {
						connectionParameters[n] = headers;
					}
				} else {
					const map: Record<string, string> = {};
					for (const [rawKey, rawVal] of Object.entries(rawMap)) {
						const key = rawKey.trim();
						if (!key) continue;
						map[key] = rawVal.trim();
					}
					if (Object.keys(map).length || requiredNow) {
						connectionParameters[n] = map;
					}
				}
				continue;
			}
			if (kind === 'multi_select') {
				const list = fieldOptions(f).length > 0 ? arrayVal(values[n]) : effectiveTags(n);
				if (list.length || requiredNow) connectionParameters[n] = list;
				continue;
			}
			if (kind === 'tags') {
				const list = effectiveTags(n);
				if (list.length || requiredNow) connectionParameters[n] = list;
				continue;
			}
			if (kind === 'date_range') {
				const [a, b] = rangePair(values[n]).map((s) => s.trim());
				if (a || b || requiredNow) connectionParameters[n] = [a, b];
				continue;
			}
			if (kind === 'number_range') {
				const [a, b] = rangePair(values[n]).map((s) => s.trim());
				if (a || b || requiredNow) {
					connectionParameters[n] = [a, b].map((s) => {
						const num = Number(s);
						return s && !Number.isNaN(num) ? num : s;
					});
				}
				continue;
			}
			if (kind === 'toggle') {
				const v = values[n];
				if (typeof v === 'boolean') connectionParameters[n] = v;
				else if (strVal(v)) connectionParameters[n] = strVal(v) === 'true';
				else if (requiredNow) connectionParameters[n] = false;
				continue;
			}
			const raw = strVal(values[n]);
			if (allSealedSet.has(n)) {
				if (raw.length > 0 || requiredNow) {
					connectionParameters[n] = { $entered: true };
					secretsToSeal.push(n);
				}
			} else if (kind === 'file') {
				const trimmed = raw.trim();
				if (trimmed || requiredNow) {
					if (f.type === 'file' && trimmed.startsWith('{')) {
						try {
							const parsed: unknown = JSON.parse(trimmed);
							connectionParameters[n] =
								parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : trimmed;
						} catch {
							connectionParameters[n] = trimmed;
						}
					} else {
						connectionParameters[n] = trimmed;
					}
				}
			} else if (f.type === 'array') {
				const lines = parseArrayLines(raw);
				if (lines.length || requiredNow) {
					connectionParameters[n] = lines;
				}
			} else if (f.type === 'boolean') {
				// A yes/no field is sent as one, not as the text "true".
				if (raw) connectionParameters[n] = raw === 'true';
			} else if (f.type === 'number' || f.type === 'integer') {
				const trimmed = raw.trim();
				if (trimmed) {
					const num = Number(trimmed);
					connectionParameters[n] = Number.isNaN(num) ? trimmed : num;
				}
			} else {
				const trimmed = raw.trim();
				if (trimmed || requiredNow) {
					connectionParameters[n] = trimmed;
				}
			}
		}
		const req: CreateConnectionRequest = {
			title: title.trim(),
			integrationId: t.integrationId,
			connectionParameters,
			spaceId
		};
		const validUntilIso = toRfc3339(validUntil);
		if (validUntilIso) req.validUntil = validUntilIso;
		if (rateLimitEnabled) req.rateLimitConfig = { ...rateLimitConfig };
		return { req, secretsToSeal };
	}

	function lookupSecretValue(key: string): string {
		if (key.includes('.')) {
			const dot = key.indexOf('.');
			const fieldName = key.slice(0, dot);
			const entryKey = key.slice(dot + 1);
			const map = objectVal(values[fieldName]);
			if (Object.prototype.hasOwnProperty.call(map, entryKey)) return map[entryKey];
			for (const [k, v] of Object.entries(map)) {
				if (k.trim() === entryKey) return v;
			}
			return '';
		}
		return strVal(values[key]);
	}

	/** `req` with the secrets entered for it sealed in this browser, under a fresh offer. */
	async function sealedRequest(
		req: CreateConnectionRequest,
		secretsToSeal: string[],
		nowFn: () => number = Date.now
	): Promise<CreateConnectionRequest> {
		if (!secretsToSeal.length) return req;
		let offer = await core.connectionOffer(req);
		if (stale(offer.notAfter, nowFn())) {
			offer = await core.connectionOffer(req);
		}
		if (!offer.offer) {
			throw new Error('The server did not offer a way to seal the connection secrets.');
		}
		const plain = Object.fromEntries(
			secretsToSeal.map((key) => {
				const raw = lookupSecretValue(key);
				return [offer.fields?.[key] ?? key, trimmedSet.has(key) ? raw.trim() : raw];
			})
		);
		return {
			...req,
			connectionId: offer.connectionId,
			sealedSecrets: await sealSecrets(offer.offer, plain)
		};
	}

	async function withOfferRetry<T>(
		req: CreateConnectionRequest,
		secretsToSeal: string[],
		send: (payload: CreateConnectionRequest) => Promise<T>
	): Promise<T> {
		for (let attempt = 0; ; attempt++) {
			const payload = await sealedRequest(req, secretsToSeal);
			try {
				return await send(payload);
			} catch (err) {
				if (
					attempt === 0 &&
					secretsToSeal.length > 0 &&
					err instanceof ApiRequestError &&
					err.status === 409 &&
					err.code === 'OFFER_STALE'
				) {
					continue;
				}
				throw err;
			}
		}
	}

	// Testing before saving (SYN-981): the request Save would send, sealed the same way; nothing
	// is stored.
	let testing = $state(false);
	let tested = $state<ConnectionTestResult | null>(null);
	let testError = $state<string | null>(null);
	async function test() {
		if (!type || missing || testing || saving) return;
		testing = true;
		tested = null;
		testError = null;
		try {
			const { req, secretsToSeal } = formRequest(type);
			tested = await withOfferRetry(req, secretsToSeal, (payload) =>
				core.testUnsavedConnection(payload)
			);
		} catch (err) {
			testError =
				err instanceof ApiRequestError && err.code === 'not_testable'
					? `${type.displayName} is tested once it is saved: save it, then test it on its page.`
					: err instanceof ApiRequestError
						? err.message
						: 'The test could not run.';
		} finally {
			testing = false;
		}
	}

	async function connect(e: SubmitEvent) {
		e.preventDefault();
		if (!type || missing || saving || signIn.busy) return;
		if (created) {
			void finishSignIn(created, openSignInWindow());
			return;
		}
		// Opened now, while the click still counts: the requests below come first.
		const win = signsIn ? openSignInWindow() : null;
		saving = true;
		error = null;
		const { req, secretsToSeal } = formRequest(type);
		try {
			const { connectionId } = await withOfferRetry(req, secretsToSeal, (payload) =>
				core.createConnection(payload)
			);
			if (signsIn) {
				created = { id: connectionId, title: req.title };
				saving = false;
				await finishSignIn(created, win);
				return;
			}
			values = {};
			notify({
				tone: 'plain',
				title: `${req.title} is connected`,
				text: 'Workflows can use it now.'
			});
			await goto(returnTo ?? `/connections/${connectionId}`);
		} catch (err) {
			win?.close();
			error = err instanceof ApiRequestError ? err.message : 'The connection could not be saved.';
		} finally {
			saving = false;
		}
	}
	const field =
		'h-9 w-full rounded-control border border-hairline px-3 text-body focus:border-border-focus disabled:bg-tint disabled:text-secondary';
	const textareaField =
		'w-full rounded-control border border-hairline px-3 py-2 text-body focus:border-border-focus disabled:bg-tint disabled:text-secondary';
	const row = 'grid grid-cols-1 gap-1.5 sm:grid-cols-kv-lg sm:items-start sm:gap-4';
</script>

{#snippet renderField(name: string, f: ConnectionFormField, currentType: ConnectionType)}
	{@const isEnabled = isFieldEnabled(f)}
	{@const isRequired = fieldRequired(f)}
	{@const options = fieldOptions(f)}
	{@const kind = controlKindOf(f)}
	<div class={row} data-field={name}>
		<label id="label-{name}" class="pt-2 text-support font-medium" for="field-{name}">
			{f.label ?? name}{#if isRequired}
				<span class="ml-1 text-failed-text" aria-hidden="true">*</span>{/if}
		</label>
		<span class="flex flex-col gap-1">
			{#if kind === 'toggle'}
				<input
					id="field-{name}"
					type="checkbox"
					class="mt-2.5 size-4 self-start accent-ink"
					checked={values[name] === true || strVal(values[name]) === 'true'}
					disabled={!isEnabled}
					onchange={(e) => (values[name] = e.currentTarget.checked)}
					data-testid="field-{name}"
				/>
			{:else if kind === 'key_value'}
				<ObjectMapField
					id="field-{name}"
					{name}
					value={objectVal(values[name])}
					disabled={!isEnabled}
					secretEntries={currentType.integrationId === 'mcp' && name === 'extra_headers'}
					onchange={(next: Record<string, string>) => {
						values[name] = next;
					}}
				/>
			{:else if kind === 'select' || (kind === 'lookup' && options.length > 0)}
				<select
					id="field-{name}"
					class="{field} bg-white"
					disabled={!isEnabled}
					required={isRequired}
					aria-required={isRequired ? 'true' : undefined}
					bind:value={values[name]}
					data-testid="field-{name}"
				>
					{#each options as opt (opt.value)}
						<option value={opt.value}>{opt.label}</option>
					{/each}
				</select>
			{:else if kind === 'radio'}
				<div
					role="radiogroup"
					aria-labelledby="label-{name}"
					class="flex flex-col gap-2 pt-1.5"
					data-testid="field-{name}"
				>
					{#each options as opt (opt.value)}
						<label class="flex items-center gap-2 text-support">
							<input
								type="radio"
								name="field-{name}"
								value={opt.value}
								checked={strVal(values[name]) === opt.value}
								disabled={!isEnabled}
								required={isRequired}
								onchange={() => (values[name] = opt.value)}
								data-testid="field-{name}-{opt.value}"
							/>
							<span>{opt.label}</span>
						</label>
					{/each}
				</div>
			{:else if kind === 'multi_select' && options.length > 0}
				<div
					role="group"
					aria-labelledby="label-{name}"
					class="flex flex-col gap-2 pt-1.5"
					data-testid="field-{name}"
				>
					{#each options as opt (opt.value)}
						<label class="flex items-center gap-2 text-support">
							<input
								type="checkbox"
								class="size-4 accent-ink"
								checked={arrayVal(values[name]).includes(opt.value)}
								disabled={!isEnabled}
								onchange={(e) => toggleMultiSelectOption(name, opt.value, e.currentTarget.checked)}
								data-testid="field-{name}-{opt.value}"
							/>
							<span>{opt.label}</span>
						</label>
					{/each}
				</div>
			{:else if kind === 'tags' || kind === 'multi_select'}
				{@const tags = arrayVal(values[name])}
				<div class="flex flex-col gap-2" data-testid="field-{name}-tags">
					{#if tags.length > 0}
						<div class="flex flex-wrap gap-1.5">
							{#each tags as tag (tag)}
								<span
									class="inline-flex items-center gap-1 rounded-full border border-hairline bg-tint px-2.5 py-0.5 text-meta"
									data-testid="field-{name}-tag"
								>
									<span>{tag}</span>
									<button
										type="button"
										class="text-muted hover:text-ink disabled:opacity-50"
										aria-label="Remove {tag}"
										disabled={!isEnabled}
										onclick={() => removeTag(name, tag)}
									>
										×
									</button>
								</span>
							{/each}
						</div>
					{/if}
					<div class="flex gap-2">
						<input
							id="field-{name}"
							class={field}
							type="text"
							autocomplete="off"
							placeholder={f.placeholder ?? 'Add item and press Enter'}
							disabled={!isEnabled}
							value={tagDrafts[name] ?? ''}
							oninput={(e) => {
								const raw = e.currentTarget.value;
								if (raw.includes(',')) {
									tagDrafts[name] = raw;
									commitTagDraft(name);
								} else {
									tagDrafts[name] = raw;
								}
							}}
							onkeydown={(e) => {
								if (e.key === 'Enter' && !e.isComposing) {
									e.preventDefault();
									commitTagDraft(name);
								}
							}}
							onblur={() => commitTagDraft(name)}
							data-testid="field-{name}"
						/>
						<Button
							variant="secondary"
							type="button"
							disabled={!isEnabled || !(tagDrafts[name] ?? '').trim()}
							onclick={() => commitTagDraft(name)}
							testid="field-{name}-add"
						>
							Add
						</Button>
					</div>
				</div>
			{:else if kind === 'date_range'}
				{@const pair = rangePair(values[name])}
				<div class="grid grid-cols-1 gap-2 sm:grid-cols-2" data-testid="field-{name}">
					<input
						id="field-{name}"
						type="date"
						class={field}
						aria-label="{f.label ?? name} start"
						disabled={!isEnabled}
						required={isRequired}
						value={pair[0]}
						oninput={(e) => setRangePart(name, 0, e.currentTarget.value)}
						data-testid="field-{name}-start"
					/>
					<input
						type="date"
						class={field}
						aria-label="{f.label ?? name} end"
						disabled={!isEnabled}
						required={isRequired}
						value={pair[1]}
						oninput={(e) => setRangePart(name, 1, e.currentTarget.value)}
						data-testid="field-{name}-end"
					/>
				</div>
			{:else if kind === 'number_range'}
				{@const pair = rangePair(values[name])}
				<div class="grid grid-cols-1 gap-2 sm:grid-cols-2" data-testid="field-{name}">
					<input
						id="field-{name}"
						type="number"
						class={field}
						placeholder="Min"
						aria-label="{f.label ?? name} minimum"
						disabled={!isEnabled}
						required={isRequired}
						value={pair[0]}
						oninput={(e) => setRangePart(name, 0, e.currentTarget.value)}
						data-testid="field-{name}-min"
					/>
					<input
						type="number"
						class={field}
						placeholder="Max"
						aria-label="{f.label ?? name} maximum"
						disabled={!isEnabled}
						required={isRequired}
						value={pair[1]}
						oninput={(e) => setRangePart(name, 1, e.currentTarget.value)}
						data-testid="field-{name}-max"
					/>
				</div>
			{:else if kind === 'textarea' || kind === 'secret_textarea' || kind === 'file' || f.type === 'array'}
				<textarea
					id="field-{name}"
					class="{textareaField} {f.secret || f.type === 'array' || kind === 'file' ? 'mono' : ''}"
					rows={kind === 'secret_textarea' ? 5 : 3}
					autocomplete="off"
					spellcheck="false"
					placeholder={f.placeholder ?? ''}
					disabled={!isEnabled}
					required={isRequired}
					aria-required={isRequired ? 'true' : undefined}
					bind:value={values[name]}
					data-testid="field-{name}"></textarea>
			{:else}
				<input
					id="field-{name}"
					class="{field} {f.secret || kind === 'password' ? 'mono' : ''}"
					type={kind === 'password' || f.secret
						? 'password'
						: kind === 'number'
							? 'number'
							: kind === 'date'
								? 'date'
								: kind === 'datetime'
									? 'datetime-local'
									: 'text'}
					step={kind === 'number' && f.type === 'integer'
						? '1'
						: kind === 'number'
							? 'any'
							: undefined}
					autocomplete={kind === 'password' || f.secret ? 'new-password' : 'off'}
					placeholder={f.placeholder ?? ''}
					disabled={!isEnabled}
					required={isRequired}
					aria-required={isRequired ? 'true' : undefined}
					bind:value={values[name]}
					data-testid="field-{name}"
				/>
			{/if}
			{#if currentType.integrationId === 'sftp' && name === 'host_keys'}
				<div class="mt-1 flex flex-col gap-2">
					<div class="flex flex-wrap items-center gap-2">
						<Button
							variant="secondary"
							type="button"
							disabled={!isEnabled || !strVal(values.host).trim() || keyscanBusy}
							onclick={scanSshHostKey}
							testid="sftp-keyscan-btn"
						>
							{keyscanBusy ? 'Fetching host key…' : 'Fetch host key'}
						</Button>
						<span class="text-meta text-muted">
							Verify the SHA-256 fingerprint out of band before trusting.
						</span>
					</div>
					{#if keyscanError}
						<p class="text-support text-failed-text" role="alert" data-testid="sftp-keyscan-error">
							{keyscanError}
						</p>
					{/if}
					{#if scannedKeys.length}
						<ul
							class="flex flex-col gap-2 rounded-control border border-hairline bg-white p-3"
							data-testid="sftp-keyscan-results"
						>
							{#each scannedKeys as k (k.publicKey)}
								{@const trusted = parseArrayLines(strVal(values.host_keys)).includes(k.publicKey)}
								<li class="flex flex-wrap items-center justify-between gap-2 text-support">
									<span class="flex min-w-0 flex-col">
										<span class="font-medium">{k.algorithm}</span>
										<code class="truncate mono text-meta text-secondary">
											{k.fingerprint}
										</code>
									</span>
									<Button
										variant="secondary"
										type="button"
										disabled={!isEnabled || trusted}
										onclick={() => trustScannedKey(k.publicKey)}
										testid="sftp-trust-key"
									>
										{trusted ? 'Trusted' : 'Trust this host key'}
									</Button>
								</li>
							{/each}
						</ul>
					{/if}
				</div>
			{/if}
			{#if f.summary || f.description}
				<span class="text-support text-muted">{f.summary || f.description}</span>
			{/if}
			{#if f.secret || (currentType.integrationId === 'mcp' && name === 'extra_headers')}
				<span class="text-meta text-muted"> Sealed in your browser before it is sent. </span>
			{/if}
		</span>
	</div>
{/snippet}

<div class="mx-auto max-w-narrow px-4 pt-8 pb-16 sm:px-8" data-testid="connect">
	<div class="flex items-start justify-between gap-4">
		<h1 class="flex items-center gap-3 workspace-heading">
			{#if type}
				{@const selectedIcon = safeIconUrl(type.iconUrl)}
				{#if selectedIcon && !brokenIcons[selectedIcon]}
					<img
						src={selectedIcon}
						alt=""
						class="size-8 shrink-0 rounded object-contain"
						onerror={() => {
							brokenIcons[selectedIcon] = true;
						}}
						data-testid="selected-app-icon"
					/>
					<span>Connect {type.displayName}</span>
				{:else}
					Connect {type.displayName}
				{/if}
			{:else}
				Connect an app
			{/if}
		</h1>
		<a
			href={cancelHref}
			class="inline-flex min-h-7 shrink-0 items-center text-support text-secondary hover:text-ink"
			data-testid="connect-cancel"
		>
			{returnTo ? 'Back' : 'Cancel'}
		</a>
	</div>
	<p class="mt-2 text-secondary">
		Runtara keeps the key sealed: it is used to call the app, and nobody can read it back, you
		included.
	</p>

	{#if loadError}
		<LoadError what="The apps" onretry={load} />
	{:else if types && !type}
		<section class="mt-8" aria-label="Apps" data-testid="app-picker">
			<div class="flex flex-wrap items-center justify-between gap-3">
				<SectionHead title="APPS · {category || search.trim() ? shown.length : types.length}" />
				<input
					class="h-8 w-full rounded-control border border-hairline px-3 text-support focus:border-border-focus sm:w-60"
					placeholder="Find an app"
					aria-label="Find an app"
					bind:value={search}
					data-testid="app-search"
				/>
			</div>
			{#if categories.length > 1}
				<div
					class="mt-3 flex flex-wrap gap-1.5"
					role="group"
					aria-label="Filter by category"
					data-testid="app-categories"
				>
					<button
						type="button"
						aria-pressed={category === null}
						class="h-7 rounded-full border px-2.5 text-meta transition-colors {category === null
							? 'border-ink bg-ink font-medium text-white'
							: 'border-hairline bg-white text-secondary hover:border-border-strong hover:text-ink'}"
						onclick={() => (category = null)}
						data-testid="app-category"
					>
						All
					</button>
					{#each categories as cat (cat)}
						<button
							type="button"
							aria-pressed={category === cat}
							class="h-7 rounded-full border px-2.5 text-meta transition-colors {category === cat
								? 'border-ink bg-ink font-medium text-white'
								: 'border-hairline bg-white text-secondary hover:border-border-strong hover:text-ink'}"
							onclick={() => (category = category === cat ? null : cat)}
							data-testid="app-category"
						>
							{cat}
						</button>
					{/each}
				</div>
			{/if}
			<div class="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
				{#each shown as t (t.integrationId)}
					{@const count = existing.filter((c) => c.app === t.displayName).length}
					{@const iconSrc = safeIconUrl(t.iconUrl)}
					<button
						type="button"
						class="flex flex-col items-start rounded-container border border-hairline bg-white p-4 text-left hover:border-border-strong"
						onclick={() => choose(t)}
						data-testid="app"
					>
						{#if iconSrc && !brokenIcons[iconSrc]}
							<span class="flex items-center gap-2 font-semibold">
								<img
									src={iconSrc}
									alt=""
									class="size-5 shrink-0 rounded object-contain"
									onerror={() => {
										brokenIcons[iconSrc] = true;
									}}
									data-testid="app-icon"
								/>
								<span>{t.displayName}</span>
							</span>
						{:else}
							<span class="font-semibold">{t.displayName}</span>
						{/if}
						<span class="mt-1 text-support text-muted">{t.summary || t.description || ''}</span>
						{#if t.oauthConfig}<span
								class="mt-2 inline-flex rounded-full border border-hairline bg-tint px-2 py-0.5 text-2xs font-medium text-muted"
								data-testid="app-oauth-badge"
							>
								Sign in to connect
							</span>{/if}
						{#if count}<span class="mt-2 text-support text-secondary">
								{count} already connected
							</span>{/if}
					</button>
				{/each}
			</div>
			{#if !shown.length}<p class="mt-3 text-support text-muted">
					No app like that. Try "HTTP API Key" or "HTTP Bearer Token" for any HTTP API that takes a
					key.
				</p>{/if}
		</section>
	{:else if type}
		<p class="mt-3 flex flex-wrap items-center gap-4 text-support">
			<button
				type="button"
				class="inline-flex min-h-7 items-center link"
				onclick={() => choose(null)}
				data-testid="change-app"
			>
				Pick another app
			</button>
			{#if returnTo}
				<a href={returnTo} class="inline-flex min-h-7 items-center link" data-testid="back-return">
					Back to workflow
				</a>
			{/if}
		</p>

		{#if have.length}
			<section class="mt-8" aria-label="Already connected" data-testid="already-have">
				<SectionHead title="ALREADY CONNECTED · {have.length}" />
				<p class="mt-2 text-support text-secondary">
					A connection works for every workflow in the workspace. Use one of these unless this needs
					a different account.
				</p>
				<ul class="mt-2 rounded-container border border-hairline">
					{#each have as c (c.id)}
						<li
							class="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-row px-4 py-2.5 text-support first:border-t-0"
						>
							<a
								class="inline-flex min-h-7 min-w-0 flex-1 items-center truncate font-medium hover:underline"
								href="/connections/{c.id}"
							>
								{c.title}
							</a>
							<span class="text-muted">
								{c.spacePath || tree.top.name} · used by {c.usedBy}
								{c.usedBy === 1 ? 'workflow' : 'workflows'}
							</span>
							<span class="shrink-0 whitespace-nowrap">
								<Status tone={c.health.tone} text={c.health.text} />
							</span>
						</li>
					{/each}
				</ul>
			</section>
		{/if}

		<section class="mt-8" aria-label="New connection" data-testid="new-connection">
			<SectionHead title={have.length ? 'OR A NEW CONNECTION' : 'NEW CONNECTION'} />
			{#if !allowed}
				<p class="mt-3 text-support text-muted">You can see the apps but not connect them.</p>
			{:else}
				<form
					class="mt-2 flex flex-col gap-4 rounded-container border border-hairline p-4"
					onsubmit={connect}
				>
					<label class={row}>
						<span class="pt-2 text-support font-medium">
							Name <span class="text-failed-text" aria-hidden="true">*</span>
						</span>
						<input
							class={field}
							bind:value={title}
							maxlength={60}
							required
							aria-required="true"
							data-testid="connection-title"
						/>
					</label>
					{#if signsIn && managedApps.length}
						<fieldset class={row} data-testid="sign-in-app">
							<legend class="pt-2 text-support font-medium">Sign in with</legend>
							<span class="flex flex-col gap-2 text-support">
								{#each managedApps as a (a.id)}
									<label class="flex items-start gap-2">
										<input
											type="radio"
											name="managed-app"
											class="mt-1"
											checked={managedApp === a.id}
											onchange={() => (managedApp = a.id)}
										/>
										<span>
											<span class="font-medium">{a.displayName}</span>
											<span class="block text-muted">
												Runtara's own app: you only sign in and allow it.
											</span>
										</span>
									</label>
								{/each}
								<label class="flex items-start gap-2">
									<input
										type="radio"
										name="managed-app"
										class="mt-1"
										checked={managedApp === null}
										onchange={() => (managedApp = null)}
									/>
									<span>
										<span class="font-medium">Your own app</span>
										<span class="block text-muted">
											The client ID and secret of an app you registered with {type.displayName}.
										</span>
									</span>
								</label>
							</span>
						</fieldset>
					{/if}
					<label class={row}>
						<span class="pt-2 text-support font-medium">Lives in</span>
						<select class="{field} bg-white" bind:value={spaceId} data-testid="connection-space">
							<option value={tree.top.id}>{tree.top.name} (top level)</option>
							{#each spaces as s (s.id)}
								<option value={s.id}>
									{[...s.path.slice(1).map((p) => p.name), s.name].join(' › ')}
								</option>
							{/each}
						</select>
					</label>
					{#if hasSections}
						{#each unsectionedFields as [name, f] (name)}
							{@render renderField(name, f, type)}
						{/each}
						{#each sectionedGroups as group (group.section.id)}
							{@const sec = group.section}
							{#if sec.advanced}
								<details
									class="rounded-control border border-hairline px-3 py-2"
									data-testid="form-section-{sec.id}"
								>
									<summary class="cursor-pointer py-1 text-support font-medium select-none">
										{sec.label}
									</summary>
									<div class="mt-3 flex flex-col gap-4">
										{#if sec.description}
											<p class="text-meta text-muted">{sec.description}</p>
										{/if}
										{#each group.fields as [name, f] (name)}
											{@render renderField(name, f, type)}
										{/each}
									</div>
								</details>
							{:else}
								<fieldset
									class="flex flex-col gap-4 border-t border-row pt-4"
									data-testid="form-section-{sec.id}"
								>
									<legend class="text-support font-semibold text-ink">{sec.label}</legend>
									{#if sec.description}
										<p class="text-meta text-muted">{sec.description}</p>
									{/if}
									{#each group.fields as [name, f] (name)}
										{@render renderField(name, f, type)}
									{/each}
								</fieldset>
							{/if}
						{/each}
					{:else}
						{#each fields as [name, f] (name)}
							{@render renderField(name, f, type)}
						{/each}
					{/if}

					<div class={row}>
						<label class="pt-2 text-support font-medium" for="connection-valid-until">
							Valid until
						</label>
						<span class="flex flex-col gap-1">
							<input
								id="connection-valid-until"
								type="datetime-local"
								class={field}
								bind:value={validUntil}
								data-testid="connection-valid-until"
							/>
							<span class="text-meta text-muted">
								Optional expiry date and time after which workflows should stop using this
								connection.
							</span>
						</span>
					</div>

					<details
						class="rounded-control border border-hairline px-3 py-2"
						data-testid="rate-limit-section"
					>
						<summary class="cursor-pointer py-1 text-support font-medium select-none">
							Rate limit
						</summary>
						<div class="mt-3 flex flex-col gap-3">
							<label class="flex items-center gap-2 text-support">
								<input
									type="checkbox"
									class="size-4 accent-ink"
									bind:checked={rateLimitEnabled}
									data-testid="rate-limit-enabled"
								/>
								<span class="font-medium">Configure custom rate limit</span>
							</label>
							<div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
								<label class="flex flex-col gap-1 text-support">
									<span class="font-medium">Requests / sec</span>
									<input
										type="number"
										min={1}
										class={field}
										disabled={!rateLimitEnabled}
										bind:value={rateLimitConfig.requestsPerSecond}
										data-testid="rate-limit-rps"
									/>
								</label>
								<label class="flex flex-col gap-1 text-support">
									<span class="font-medium">Burst size</span>
									<input
										type="number"
										min={1}
										class={field}
										disabled={!rateLimitEnabled}
										bind:value={rateLimitConfig.burstSize}
										data-testid="rate-limit-burst"
									/>
								</label>
							</div>
							<label class="flex items-center gap-2 text-support">
								<input
									type="checkbox"
									class="size-4 accent-ink"
									disabled={!rateLimitEnabled}
									bind:checked={rateLimitConfig.retryOnLimit}
									data-testid="rate-limit-retry"
								/>
								<span>Retry automatically when rate limited</span>
							</label>
							<div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
								<label class="flex flex-col gap-1 text-support">
									<span class="font-medium">Max retries</span>
									<input
										type="number"
										min={0}
										max={100}
										class={field}
										disabled={!rateLimitEnabled || !rateLimitConfig.retryOnLimit}
										bind:value={rateLimitConfig.maxRetries}
										data-testid="rate-limit-max-retries"
									/>
								</label>
								<label class="flex flex-col gap-1 text-support">
									<span class="font-medium">Max wait (ms)</span>
									<input
										type="number"
										min={0}
										max={3600000}
										class={field}
										disabled={!rateLimitEnabled || !rateLimitConfig.retryOnLimit}
										bind:value={rateLimitConfig.maxWaitMs}
										data-testid="rate-limit-max-wait"
									/>
								</label>
							</div>
						</div>
					</details>

					{#if error}<p class="text-support text-failed-text" role="alert">{error}</p>{/if}
					{#if signsIn}
						<SignInNotes flow={signIn} saved={created} app={type.displayName} />
					{/if}
					{#if tested || testError}
						<TestResultNote result={tested} error={testError} />
					{/if}
					<div class="flex justify-end gap-2">
						{#if type.testableBeforeSave && !signsIn}
							<Button
								variant="secondary"
								type="button"
								disabled={missing || testing || saving}
								onclick={() => void test()}
								testid="test-unsaved-connection"
							>
								{testing ? 'Testing…' : 'Test'}
							</Button>
						{/if}
						{#if signIn.busy}
							<Button variant="text" type="button" onclick={() => signIn.cancel()}>
								Stop waiting
							</Button>
						{/if}
						<Button
							variant="primary"
							type="submit"
							disabled={missing || saving || signIn.busy}
							testid="save-connection"
						>
							{saving
								? 'Connecting…'
								: signIn.busy
									? 'Signing in…'
									: created
										? `Sign in to ${type.displayName} again`
										: signsIn
											? `Sign in to ${type.displayName}`
											: `Connect ${type.displayName}`}
						</Button>
					</div>
				</form>
			{/if}
		</section>
	{/if}
</div>
