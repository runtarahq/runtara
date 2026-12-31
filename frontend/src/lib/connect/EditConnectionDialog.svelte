<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type {
		ConnectionDetail,
		ConnectionStatus,
		ConnectionType,
		Id,
		RateLimitConfigDto,
		SshKeyscanKey
	} from '#lib/api/types.js';
	import { hasTree, spaceTree } from '#lib/app/app.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import { evalCondition, primitiveStr, strVal } from './form-conditions';
	import ObjectMapField from './ObjectMapField.svelte';
	import { appendTrustedHostKey, fetchSshHostKeys, parseHostKeyLines } from './ssh-keyscan';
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
		toDatetimeLocal,
		visibleFields,
		type EditDraft,
		type EditDraftValue,
		type EditField
	} from './update-connection';

	// Editing a connection in place (connection-credentials brief): its name, its settings, and
	// a new key for any secret. The id stays, so every workflow bound to it keeps it. A secret is
	// never shown, only whether it is set; a new one is typed only when it is replaced.
	let {
		open = $bindable(false),
		connectionId,
		reconnect = false,
		onsaved
	}: {
		open: boolean;
		connectionId: string;
		/** Opened from Reconnect: its secrets start ready to be replaced. */
		reconnect?: boolean;
		/** After a save, with the connection as the server now has it. */
		onsaved?: (saved: ConnectionDetail, before: ConnectionStatus) => void;
	} = $props();

	type Values = Record<string, EditDraftValue>;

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

	function cloneValues(src: Values): Values {
		const out: Values = {};
		for (const [k, v] of Object.entries(src)) {
			if (Array.isArray(v)) out[k] = [...v];
			else if (v && typeof v === 'object') out[k] = { ...v };
			else out[k] = v;
		}
		return out;
	}

	let loading = $state(false);
	let loadError = $state(false);
	let detail = $state<ConnectionDetail | null>(null);
	let type = $state<ConnectionType | null>(null);
	let fields = $state<EditField[]>([]);
	let title = $state('');
	let values = $state<Values>({});
	let original = $state<Values>({});
	let tagDrafts = $state<Record<string, string>>({});
	let validUntil = $state('');
	let originalValidUntil = $state('');
	let hasExistingRateLimit = $state(false);
	let rateLimitEnabled = $state(false);
	let rateLimitConfig = $state<RateLimitConfigDto>({ ...DEFAULT_RATE_LIMIT_CONFIG });
	let originalRateLimitConfig = $state<RateLimitConfigDto | null>(null);
	let spaceId = $state<Id>('');
	let originalSpaceId = $state<Id>('');
	let spaceTags = $state<Id[]>([]);
	let originalSpaceTags = $state<Id[]>([]);
	// New secrets live here only until they are sealed; then they are dropped.
	let secrets = $state<Record<string, string>>({});
	let replacing = $state<string[]>([]);
	let clearing = $state<string[]>([]);
	let fieldErrors = $state<Record<string, string>>({});
	let error = $state<string | null>(null);
	let conflict = $state(false);
	let saving = $state(false);
	let keyscanBusy = $state(false);
	let keyscanError = $state<string | null>(null);
	let scannedKeys = $state<SshKeyscanKey[]>([]);
	const OWN_APP_FIELDS = new Set(['client_id', 'client_secret']);

	async function load() {
		loading = true;
		loadError = false;
		try {
			const [c, t] = await Promise.all([core.connection(connectionId), core.connectionTypes()]);
			const d = c.connection;
			const ty = t.connectionTypes.find((x) => x.integrationId === d.integrationId) ?? null;
			detail = d;
			type = ty;
			const projection = d.editProjection ?? { values: {}, secretState: {}, version: d.updatedAt };
			const usingManagedApp = Boolean(ty?.oauthConfig && projection.values?.oauth_app);
			const rawFields = ty ? editFields(ty) : [];
			fields = usingManagedApp ? rawFields.filter((f) => !OWN_APP_FIELDS.has(f.name)) : rawFields;
			title = d.title;
			original = initialValues(fields, projection);
			values = cloneValues(original);
			tagDrafts = {};
			validUntil = toDatetimeLocal(d.validUntil);
			originalValidUntil = validUntil;
			hasExistingRateLimit = Boolean(d.rateLimitConfig);
			rateLimitEnabled = hasExistingRateLimit;
			originalRateLimitConfig = d.rateLimitConfig ? { ...d.rateLimitConfig } : null;
			rateLimitConfig = d.rateLimitConfig
				? { ...d.rateLimitConfig }
				: ty?.defaultRateLimitConfig
					? { ...ty.defaultRateLimitConfig }
					: { ...DEFAULT_RATE_LIMIT_CONFIG };
			const resolvedSpace = d.spaceId ?? (hasTree() ? spaceTree().top.id : '');
			spaceId = resolvedSpace;
			originalSpaceId = resolvedSpace;
			spaceTags = [...(d.tags ?? [])];
			originalSpaceTags = [...(d.tags ?? [])];
			secrets = {};
			clearing = [];
			fieldErrors = {};
			keyscanBusy = false;
			keyscanError = null;
			scannedKeys = [];
			// Reconnect: the secrets that are set start open, ready for the new key.
			replacing = reconnect
				? fields.filter((f) => f.kind === 'secret').map((f) => f.name)
				: fields
						.filter((f) => f.kind === 'secret' && !projection.secretState[f.name]?.configured)
						.map((f) => f.name);
		} catch {
			loadError = true;
		} finally {
			loading = false;
		}
	}

	let opened = false;
	$effect(() => {
		if (open && !opened) {
			opened = true;
			error = null;
			conflict = false;
			void load();
		}
		if (!open) {
			opened = false;
			secrets = {};
			keyscanError = null;
			scannedKeys = [];
		}
	});

	const projection = $derived(detail?.editProjection ?? null);
	const definedSections = $derived(type?.formDefinition.sections ?? []);
	const sectionById = $derived(new Map(definedSections.map((s) => [s.id, s])));
	const visibleSections = $derived(
		definedSections
			.filter((s) => evalCondition(s.conditions?.visible, values))
			.sort((a, b) => (a.order ?? 0) - (b.order ?? 0) || a.id.localeCompare(b.id))
	);
	const shown = $derived(visibleFields(fields, values, definedSections));
	const hasSections = $derived(definedSections.length > 0);
	const unsectionedShown = $derived(
		shown.filter((f) => !f.field.section || !sectionById.has(f.field.section))
	);
	const sectionedGroups = $derived(
		visibleSections
			.map((sec) => ({
				section: sec,
				fields: shown.filter((f) => f.field.section === sec.id)
			}))
			.filter((group) => group.fields.length > 0)
	);
	const editable = $derived(!!type && !!projection);
	const placementTree = $derived(hasTree() ? spaceTree() : null);
	const firstDimension = $derived(placementTree?.firstDimension() ?? null);
	const secondaryDimension = $derived(
		placementTree?.dimensions.find((d) => d.id !== firstDimension?.id) ?? null
	);
	const placementHomes = $derived(
		placementTree
			? [
					placementTree.top,
					...placementTree.spaces
						.filter((s) => s.parentId !== null && s.dimensionId === (firstDimension?.id ?? null))
						.sort((a, b) =>
							placementTree.fullPath(a.id).localeCompare(placementTree.fullPath(b.id))
						)
				]
			: []
	);
	const placementTagSpaces = $derived(
		placementTree && secondaryDimension
			? placementTree.spaces
					.filter((s) => s.parentId !== null && s.dimensionId === secondaryDimension.id)
					.sort((a, b) => placementTree.fullPath(a.id).localeCompare(placementTree.fullPath(b.id)))
			: []
	);

	function toggleSpaceTag(id: Id, on: boolean) {
		spaceTags = on ? [...spaceTags, id] : spaceTags.filter((t) => t !== id);
		edited('__spaceTags');
	}

	function setRangePart(name: string, index: 0 | 1, part: string) {
		const [a, b] = rangePair(values[name]);
		values[name] = index === 0 ? [part, b] : [a, part];
		edited(name);
	}

	function toggleMultiSelectOption(name: string, optionValue: string, checked: boolean) {
		const current = arrayVal(values[name]);
		if (checked) {
			if (!current.includes(optionValue)) values[name] = [...current, optionValue];
		} else {
			values[name] = current.filter((item) => item !== optionValue);
		}
		edited(name);
	}

	function commitTagDraft(name: string) {
		const draft = (tagDrafts[name] ?? '').trim();
		if (!draft) {
			tagDrafts[name] = '';
			return;
		}
		const extras = draft
			.split(',')
			.map((s) => s.trim())
			.filter(Boolean);
		const out = [...arrayVal(values[name])];
		for (const tag of extras) {
			if (!out.includes(tag)) out.push(tag);
		}
		values[name] = out;
		tagDrafts[name] = '';
		edited(name);
	}

	function removeTag(name: string, tag: string) {
		values[name] = arrayVal(values[name]).filter((item) => item !== tag);
		edited(name);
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
		edited('host_keys');
	}

	function draft(): EditDraft {
		return {
			version: projection?.version ?? detail?.updatedAt ?? '',
			title,
			originalTitle: detail?.title ?? '',
			integrationId: detail?.integrationId ?? null,
			sections: definedSections,
			fields,
			original,
			values,
			secrets,
			clearing,
			secretState: projection?.secretState ?? {},
			validUntil,
			originalValidUntil,
			rateLimitConfig: rateLimitEnabled ? rateLimitConfig : null,
			originalRateLimitConfig,
			spaceId,
			originalSpaceId,
			tags: spaceTags,
			originalTags: originalSpaceTags
		};
	}

	/** `rec` without `key`. */
	function without<T>(rec: Record<string, T>, key: string): Record<string, T> {
		return Object.fromEntries(Object.entries(rec).filter(([k]) => k !== key));
	}

	function edited(name: string) {
		error = null;
		if (fieldErrors[name]) {
			fieldErrors = without(fieldErrors, name);
		}
	}

	function replace(name: string) {
		replacing = [...replacing, name];
		clearing = clearing.filter((n) => n !== name);
		queueMicrotask(() => document.getElementById(`edit-field-${name}`)?.focus());
	}
	function keep(name: string) {
		replacing = replacing.filter((n) => n !== name);
		clearing = clearing.filter((n) => n !== name);
		secrets = without(secrets, name);
		edited(name);
	}
	function clearSecret(name: string) {
		clearing = [...clearing, name];
		replacing = replacing.filter((n) => n !== name);
		secrets = without(secrets, name);
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!detail || !editable || saving) return;
		error = null;
		conflict = false;
		for (const f of shown) {
			if (
				(f.control === 'tags' || f.control === 'multi_select') &&
				(tagDrafts[f.name] ?? '').trim()
			) {
				commitTagDraft(f.name);
			}
		}
		const d = draft();
		if (!d.title.trim()) {
			fieldErrors = { ...fieldErrors, __title: 'Give it a name.' };
			return;
		}
		const missing = missingFields(d);
		if (missing.length) {
			fieldErrors = Object.fromEntries(missing.map((n) => [n, 'Fill this in.']));
			document.getElementById(`edit-field-${missing[0]}`)?.focus();
			return;
		}
		const built = buildUpdate(d);
		if (!built.changes) {
			open = false;
			return;
		}
		const before = detail.status;
		const typed = { ...secrets };
		const typedMapSecrets: Record<string, string> = {};
		for (const f of fields) {
			if (f.control !== 'object') continue;
			if (!(f.secretMap || (detail.integrationId === 'mcp' && f.name === 'extra_headers')))
				continue;
			const map = objectVal(values[f.name]);
			const origKeys = new Set(Object.keys(objectVal(original[f.name])));
			const clearedMap: Record<string, string> = {};
			for (const [k, v] of Object.entries(map)) {
				const key = k.trim();
				if (!key) continue;
				if (v.trim() !== '') {
					typedMapSecrets[`${f.name}.${key}`] = v;
					clearedMap[key] = '';
				} else if (origKeys.has(key)) {
					clearedMap[key] = '';
				}
			}
			values[f.name] = clearedMap;
		}
		// Typed secrets leave the form as soon as they are handed to the save.
		secrets = {};
		saving = true;
		try {
			const saved = await saveUpdate(connectionId, built, (n) => {
				if (Object.prototype.hasOwnProperty.call(typedMapSecrets, n)) {
					return typedMapSecrets[n];
				}
				const f = fields.find((x) => x.name === n);
				const v = typed[n] ?? '';
				return f?.trimmed ? v.trim() : v;
			});
			open = false;
			onsaved?.(saved, before);
		} catch (err) {
			if (isConflict(err)) {
				// Someone saved first. Start again from what they saved; sealed keys can't be reused.
				await load();
				conflict = true;
			} else if (
				err instanceof ApiRequestError &&
				(err.status === 400 || err.status === 409 || err.status === 422)
			) {
				const name = err.status === 409 ? null : fieldOfError(err.message, fields);
				if (name) fieldErrors = { ...fieldErrors, [name]: err.message };
				else error = err.message;
				if (built.toSeal.length)
					error = `${error ? `${error} ` : ''}Enter the new key again: it is not kept after a try.`;
			} else {
				error =
					err instanceof ApiRequestError && err.status === 403
						? 'Your role does not let you change connections.'
						: 'The connection could not be saved. Try again in a moment.';
			}
		} finally {
			saving = false;
		}
	}

	const input =
		'h-9 w-full rounded-control border bg-white px-3 text-body focus:border-border-focus disabled:bg-tint disabled:text-secondary';
	const border = (name: string) => (fieldErrors[name] ? 'border-failed' : 'border-hairline');
</script>

{#snippet renderEditField(f: EditField, currentDetail: ConnectionDetail)}
	{@const label = f.field.label ?? f.name}
	{@const state = projection?.secretState[f.name]}
	{@const isEnabled = isFieldEnabled(f, values, definedSections)}
	<div class="flex flex-col gap-1.5" data-field={f.name}>
		{#if f.control === 'checkbox'}
			<label class="flex items-center gap-2 text-support">
				<input
					id="edit-field-{f.name}"
					type="checkbox"
					class="size-4 accent-ink"
					checked={values[f.name] === true}
					disabled={f.kind === 'shown' || !isEnabled}
					onchange={(e) => {
						values[f.name] = e.currentTarget.checked;
						edited(f.name);
					}}
				/>
				<span class="font-medium">{label}</span>
			</label>
		{:else}
			<label id="edit-label-{f.name}" for="edit-field-{f.name}" class="text-support font-medium">
				{label}
			</label>
			{#if f.kind === 'shown'}
				<p id="edit-field-{f.name}" class="text-support text-secondary">
					{#if f.control === 'object'}
						{Object.entries(objectVal(values[f.name]))
							.map(([k, v]) => `${k}: ${v}`)
							.join(', ') || '—'}
					{:else if f.control === 'multi_select' || f.control === 'tags'}
						{arrayVal(values[f.name]).join(', ') || '—'}
					{:else if f.control === 'date_range' || f.control === 'number_range'}
						{@const pair = rangePair(values[f.name])}
						{pair[0] || pair[1] ? `${pair[0]} – ${pair[1]}` : '—'}
					{:else}
						{strVal(values[f.name]) || '—'}
					{/if}
				</p>
			{:else if f.control === 'object'}
				<ObjectMapField
					id="edit-field-{f.name}"
					name={f.name}
					value={objectVal(values[f.name])}
					disabled={!isEnabled}
					secretEntries={Boolean(
						f.secretMap || (currentDetail.integrationId === 'mcp' && f.name === 'extra_headers')
					)}
					existingKeys={Object.keys(objectVal(original[f.name]))}
					invalid={!!fieldErrors[f.name]}
					onchange={(next: Record<string, string>) => {
						values[f.name] = next;
						edited(f.name);
					}}
				/>
				{#if f.secretMap || (currentDetail.integrationId === 'mcp' && f.name === 'extra_headers')}
					<span class="text-meta text-muted"> Sealed in your browser before it is sent. </span>
				{/if}
			{:else if f.kind === 'secret' && clearing.includes(f.name)}
				<p class="flex items-center gap-3 text-support" data-testid="secret-clearing">
					<span class="text-failed-text">Will be cleared</span>
					<button type="button" class="link" disabled={!isEnabled} onclick={() => keep(f.name)}>
						Undo
					</button>
				</p>
			{:else if f.kind === 'secret' && state?.configured && !replacing.includes(f.name)}
				<p class="flex items-center gap-3 text-support" data-testid="secret-set">
					<span class="text-secondary">Set</span>
					<button
						type="button"
						class="link disabled:opacity-50"
						disabled={!isEnabled}
						onclick={() => replace(f.name)}
						data-testid="replace-{f.name}"
					>
						Replace
					</button>
					{#if state.clearable}
						<button
							type="button"
							class="link text-failed-text disabled:opacity-50"
							disabled={!isEnabled}
							onclick={() => clearSecret(f.name)}
						>
							Clear
						</button>
					{/if}
				</p>
			{:else if f.kind === 'secret'}
				{#if f.control === 'textarea'}
					<textarea
						id="edit-field-{f.name}"
						class="w-full rounded-control border bg-white px-3 py-2 mono text-body disabled:bg-tint disabled:text-secondary {border(
							f.name
						)}"
						rows="5"
						autocomplete="off"
						spellcheck="false"
						disabled={!isEnabled}
						placeholder={state?.configured ? 'Paste the new value' : (f.field.placeholder ?? '')}
						value={secrets[f.name] ?? ''}
						oninput={(e) => {
							secrets[f.name] = e.currentTarget.value;
							edited(f.name);
						}}></textarea>
				{:else}
					<input
						id="edit-field-{f.name}"
						class="{input} mono {border(f.name)}"
						type="password"
						autocomplete="new-password"
						disabled={!isEnabled}
						placeholder={state?.configured ? 'Type the new value' : (f.field.placeholder ?? '')}
						value={secrets[f.name] ?? ''}
						oninput={(e) => {
							secrets[f.name] = e.currentTarget.value;
							edited(f.name);
						}}
						data-testid="secret-{f.name}"
					/>
				{/if}
				<span class="flex flex-wrap items-center gap-3 text-meta text-muted">
					Sealed in your browser before it is sent.
					{#if state?.configured}
						<button type="button" class="link" onclick={() => keep(f.name)}>
							Keep the current one
						</button>
					{/if}
				</span>
			{:else if f.control === 'select' || (f.control === 'lookup' && f.options.length > 0)}
				<select
					id="edit-field-{f.name}"
					class="{input} {border(f.name)}"
					disabled={!isEnabled}
					value={strVal(values[f.name])}
					onchange={(e) => {
						values[f.name] = e.currentTarget.value;
						edited(f.name);
					}}
				>
					{#each f.options as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
				</select>
			{:else if f.control === 'radio'}
				<div
					role="radiogroup"
					aria-labelledby="edit-label-{f.name}"
					class="flex flex-col gap-2"
					data-testid="edit-field-{f.name}"
				>
					{#each f.options as o (o.value)}
						<label class="flex items-center gap-2 text-support">
							<input
								type="radio"
								name="edit-field-{f.name}"
								value={o.value}
								checked={strVal(values[f.name]) === o.value}
								disabled={!isEnabled}
								onchange={() => {
									values[f.name] = o.value;
									edited(f.name);
								}}
								data-testid="edit-field-{f.name}-{o.value}"
							/>
							<span>{o.label}</span>
						</label>
					{/each}
				</div>
			{:else if f.control === 'multi_select' && f.options.length > 0}
				<div
					role="group"
					aria-labelledby="edit-label-{f.name}"
					class="flex flex-col gap-2"
					data-testid="edit-field-{f.name}"
				>
					{#each f.options as o (o.value)}
						<label class="flex items-center gap-2 text-support">
							<input
								type="checkbox"
								class="size-4 accent-ink"
								checked={arrayVal(values[f.name]).includes(o.value)}
								disabled={!isEnabled}
								onchange={(e) => toggleMultiSelectOption(f.name, o.value, e.currentTarget.checked)}
								data-testid="edit-field-{f.name}-{o.value}"
							/>
							<span>{o.label}</span>
						</label>
					{/each}
				</div>
			{:else if f.control === 'tags' || f.control === 'multi_select'}
				{@const tags = arrayVal(values[f.name])}
				<div class="flex flex-col gap-2" data-testid="edit-field-{f.name}-tags">
					{#if tags.length > 0}
						<div class="flex flex-wrap gap-1.5">
							{#each tags as tag (tag)}
								<span
									class="inline-flex items-center gap-1 rounded-full border border-hairline bg-tint px-2.5 py-0.5 text-meta"
								>
									<span>{tag}</span>
									<button
										type="button"
										class="text-muted hover:text-ink disabled:opacity-50"
										aria-label="Remove {tag}"
										disabled={!isEnabled}
										onclick={() => removeTag(f.name, tag)}
									>
										×
									</button>
								</span>
							{/each}
						</div>
					{/if}
					<div class="flex gap-2">
						<input
							id="edit-field-{f.name}"
							class="{input} {border(f.name)}"
							type="text"
							autocomplete="off"
							disabled={!isEnabled}
							placeholder={f.field.placeholder ?? 'Add item and press Enter'}
							value={tagDrafts[f.name] ?? ''}
							oninput={(e) => {
								const raw = e.currentTarget.value;
								if (raw.includes(',')) {
									tagDrafts[f.name] = raw;
									commitTagDraft(f.name);
								} else {
									tagDrafts[f.name] = raw;
								}
							}}
							onkeydown={(e) => {
								if (e.key === 'Enter' && !e.isComposing) {
									e.preventDefault();
									commitTagDraft(f.name);
								}
							}}
							onblur={() => commitTagDraft(f.name)}
							data-testid="edit-field-{f.name}"
						/>
						<Button
							variant="secondary"
							type="button"
							disabled={!isEnabled || !(tagDrafts[f.name] ?? '').trim()}
							onclick={() => commitTagDraft(f.name)}
						>
							Add
						</Button>
					</div>
				</div>
			{:else if f.control === 'date_range'}
				{@const pair = rangePair(values[f.name])}
				<div class="grid grid-cols-1 gap-2 sm:grid-cols-2" data-testid="edit-field-{f.name}">
					<input
						id="edit-field-{f.name}"
						type="date"
						class="{input} {border(f.name)}"
						aria-label="{label} start"
						disabled={!isEnabled}
						value={pair[0]}
						oninput={(e) => setRangePart(f.name, 0, e.currentTarget.value)}
						data-testid="edit-field-{f.name}-start"
					/>
					<input
						type="date"
						class="{input} {border(f.name)}"
						aria-label="{label} end"
						disabled={!isEnabled}
						value={pair[1]}
						oninput={(e) => setRangePart(f.name, 1, e.currentTarget.value)}
						data-testid="edit-field-{f.name}-end"
					/>
				</div>
			{:else if f.control === 'number_range'}
				{@const pair = rangePair(values[f.name])}
				<div class="grid grid-cols-1 gap-2 sm:grid-cols-2" data-testid="edit-field-{f.name}">
					<input
						id="edit-field-{f.name}"
						type="number"
						class="{input} {border(f.name)}"
						placeholder="Min"
						aria-label="{label} minimum"
						disabled={!isEnabled}
						value={pair[0]}
						oninput={(e) => setRangePart(f.name, 0, e.currentTarget.value)}
						data-testid="edit-field-{f.name}-min"
					/>
					<input
						type="number"
						class="{input} {border(f.name)}"
						placeholder="Max"
						aria-label="{label} maximum"
						disabled={!isEnabled}
						value={pair[1]}
						oninput={(e) => setRangePart(f.name, 1, e.currentTarget.value)}
						data-testid="edit-field-{f.name}-max"
					/>
				</div>
			{:else if f.control === 'textarea' || f.control === 'file'}
				<textarea
					id="edit-field-{f.name}"
					class="w-full rounded-control border bg-white px-3 py-2 text-body disabled:bg-tint disabled:text-secondary {f
						.field.type === 'array' || f.control === 'file'
						? 'mono'
						: ''} {border(f.name)}"
					rows="3"
					spellcheck="false"
					disabled={!isEnabled}
					placeholder={f.field.placeholder ?? ''}
					value={strVal(values[f.name])}
					oninput={(e) => {
						values[f.name] = e.currentTarget.value;
						edited(f.name);
					}}></textarea>
			{:else}
				<input
					id="edit-field-{f.name}"
					class="{input} {f.control === 'password' ? 'mono' : ''} {border(f.name)}"
					type={f.control === 'number'
						? 'number'
						: f.control === 'password'
							? 'password'
							: f.control === 'date'
								? 'date'
								: f.control === 'datetime'
									? 'datetime-local'
									: 'text'}
					step={f.control === 'number' && f.field.type === 'integer'
						? '1'
						: f.control === 'number'
							? 'any'
							: undefined}
					autocomplete={f.control === 'password' ? 'new-password' : 'off'}
					disabled={!isEnabled}
					placeholder={f.field.placeholder ?? ''}
					value={strVal(values[f.name])}
					oninput={(e) => {
						values[f.name] = e.currentTarget.value;
						edited(f.name);
					}}
				/>
			{/if}
			{#if currentDetail.integrationId === 'sftp' && f.name === 'host_keys' && f.kind !== 'shown'}
				<div class="mt-1 flex flex-col gap-2">
					<div class="flex flex-wrap items-center gap-2">
						<Button
							variant="secondary"
							type="button"
							disabled={!isEnabled || !strVal(values.host).trim() || keyscanBusy}
							onclick={() => void scanSshHostKey()}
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
								{@const trusted = parseHostKeyLines(strVal(values.host_keys)).includes(k.publicKey)}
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
		{/if}
		{#if fieldErrors[f.name]}
			<p class="text-meta text-failed-text" data-testid="edit-field-error">
				{fieldErrors[f.name]}
			</p>
		{:else if (f.field.summary || f.field.description) && f.kind !== 'secret'}
			<p class="text-meta text-muted">{f.field.summary || f.field.description}</p>
		{/if}
	</div>
{/snippet}

<Dialog
	bind:open
	title={detail ? `${reconnect ? 'Reconnect' : 'Edit'} ${detail.title}` : 'Edit connection'}
	width={520}
>
	{#if loading && !detail}
		<p class="mt-4 text-support text-muted">Opening the connection…</p>
	{:else if loadError}
		<div class="mt-4 flex items-center gap-3">
			<p class="text-support text-failed-text" role="alert">The connection could not be opened.</p>
			<Button variant="secondary" onclick={() => void load()}>Try again</Button>
		</div>
	{:else if detail && !editable}
		<p class="mt-4 text-support text-secondary">This connection can't be edited here.</p>
	{:else if detail}
		<form class="mt-4 flex flex-col gap-4" onsubmit={save} novalidate data-testid="edit-connection">
			<p class="text-support text-secondary">
				{reconnect
					? 'Enter the new key. Workflows that use this connection keep it, and use the new key from their next run.'
					: 'Changes apply to every workflow that uses this connection, from its next run.'}
			</p>
			{#if conflict}
				<p
					class="rounded-control bg-waiting-surface px-3 py-2 text-support text-waiting-text"
					role="alert"
					data-testid="edit-conflict"
				>
					Someone else saved this connection while you had it open. It now shows what they saved.
					Make your change again, and enter any new key again.
				</p>
			{/if}

			<div class="flex flex-col gap-1.5">
				<label for="edit-field-__title" class="text-support font-medium">Name</label>
				<input
					id="edit-field-__title"
					class="{input} {border('__title')}"
					maxlength={60}
					bind:value={title}
					oninput={() => edited('__title')}
					data-testid="edit-title"
				/>
				{#if fieldErrors.__title}<p class="text-meta text-failed-text">
						{fieldErrors.__title}
					</p>{/if}
			</div>

			{#if placementTree && placementHomes.length > 0}
				<div class="flex flex-col gap-1.5">
					<label for="edit-field-__spaceId" class="text-support font-medium">Lives in</label>
					<select
						id="edit-field-__spaceId"
						class="h-9 rounded-control border border-hairline bg-white px-2.5 text-body"
						bind:value={spaceId}
						onchange={() => edited('__spaceId')}
						data-testid="edit-connection-space"
					>
						{#each placementHomes as s (s.id)}
							<option value={s.id}>
								{s.id === placementTree.top.id
									? placementTree.top.name
									: placementTree.fullPath(s.id)}
							</option>
						{/each}
					</select>
				</div>
				{#if secondaryDimension && placementTagSpaces.length > 0}
					<fieldset class="flex min-w-0 flex-col gap-1" data-testid="edit-connection-tags">
						<legend class="mb-1.5 text-support font-medium">
							Also in these {secondaryDimension.name.toLowerCase()}s
						</legend>
						<div class="max-h-40 overflow-y-auto rounded-control border border-hairline p-1">
							{#each placementTagSpaces as v (v.id)}
								<label
									class="flex min-h-8 items-center gap-2 rounded-control px-2 py-1 hover:bg-tint"
								>
									<input
										type="checkbox"
										checked={spaceTags.includes(v.id)}
										onchange={(e) => toggleSpaceTag(v.id, e.currentTarget.checked)}
									/>
									<span class="min-w-0 truncate">{placementTree.fullPath(v.id)}</span>
								</label>
							{/each}
						</div>
					</fieldset>
				{/if}
			{/if}

			{#if hasSections}
				{#each unsectionedShown as f (f.name)}
					{@render renderEditField(f, detail)}
				{/each}
				{#each sectionedGroups as group (group.section.id)}
					{@const sec = group.section}
					{#if sec.advanced}
						<details
							class="rounded-control border border-hairline px-3 py-2"
							data-testid="edit-form-section-{sec.id}"
						>
							<summary class="cursor-pointer py-1 text-support font-medium select-none">
								{sec.label}
							</summary>
							<div class="mt-3 flex flex-col gap-4">
								{#if sec.description}
									<p class="text-meta text-muted">{sec.description}</p>
								{/if}
								{#each group.fields as f (f.name)}
									{@render renderEditField(f, detail)}
								{/each}
							</div>
						</details>
					{:else}
						<fieldset
							class="flex flex-col gap-4 border-t border-row pt-4"
							data-testid="edit-form-section-{sec.id}"
						>
							<legend class="text-support font-semibold text-ink">{sec.label}</legend>
							{#if sec.description}
								<p class="text-meta text-muted">{sec.description}</p>
							{/if}
							{#each group.fields as f (f.name)}
								{@render renderEditField(f, detail)}
							{/each}
						</fieldset>
					{/if}
				{/each}
			{:else}
				{#each shown as f (f.name)}
					{@render renderEditField(f, detail)}
				{/each}
			{/if}

			<div class="flex flex-col gap-1.5">
				<label for="edit-field-__validUntil" class="text-support font-medium">Valid until</label>
				<input
					id="edit-field-__validUntil"
					type="datetime-local"
					class="{input} {border('__validUntil')}"
					bind:value={validUntil}
					oninput={() => edited('__validUntil')}
					data-testid="edit-valid-until"
				/>
				<p class="text-meta text-muted">
					Optional expiry date and time after which workflows stop using this connection.
				</p>
			</div>

			<details
				class="rounded-control border border-hairline px-3 py-2"
				data-testid="edit-rate-limit-section"
			>
				<summary class="cursor-pointer py-1 text-support font-medium select-none">
					Rate limit
				</summary>
				<div class="mt-3 flex flex-col gap-3">
					{#if !hasExistingRateLimit}
						<label class="flex items-center gap-2 text-support">
							<input
								type="checkbox"
								class="size-4 accent-ink"
								bind:checked={rateLimitEnabled}
								data-testid="edit-rate-limit-enabled"
							/>
							<span class="font-medium">Configure custom rate limit</span>
						</label>
					{/if}
					<div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
						<label class="flex flex-col gap-1 text-support">
							<span class="font-medium">Requests / sec</span>
							<input
								type="number"
								min={1}
								class="{input} border-hairline"
								disabled={!rateLimitEnabled}
								bind:value={rateLimitConfig.requestsPerSecond}
								data-testid="edit-rate-limit-rps"
							/>
						</label>
						<label class="flex flex-col gap-1 text-support">
							<span class="font-medium">Burst size</span>
							<input
								type="number"
								min={1}
								class="{input} border-hairline"
								disabled={!rateLimitEnabled}
								bind:value={rateLimitConfig.burstSize}
								data-testid="edit-rate-limit-burst"
							/>
						</label>
					</div>
					<label class="flex items-center gap-2 text-support">
						<input
							type="checkbox"
							class="size-4 accent-ink"
							disabled={!rateLimitEnabled}
							bind:checked={rateLimitConfig.retryOnLimit}
							data-testid="edit-rate-limit-retry"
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
								class="{input} border-hairline"
								disabled={!rateLimitEnabled || !rateLimitConfig.retryOnLimit}
								bind:value={rateLimitConfig.maxRetries}
								data-testid="edit-rate-limit-max-retries"
							/>
						</label>
						<label class="flex flex-col gap-1 text-support">
							<span class="font-medium">Max wait (ms)</span>
							<input
								type="number"
								min={0}
								max={3600000}
								class="{input} border-hairline"
								disabled={!rateLimitEnabled || !rateLimitConfig.retryOnLimit}
								bind:value={rateLimitConfig.maxWaitMs}
								data-testid="edit-rate-limit-max-wait"
							/>
						</label>
					</div>
				</div>
			</details>

			{#if error}
				<p class="text-support text-failed-text" role="alert" data-testid="edit-error">{error}</p>
			{/if}
			<div class="flex justify-end gap-2 border-t border-row pt-3">
				<Button variant="text" onclick={() => (open = false)}>Cancel</Button>
				<Button variant="primary" type="submit" disabled={saving} testid="edit-save">
					{saving ? 'Saving…' : 'Save'}
				</Button>
			</div>
		</form>
	{/if}
</Dialog>
