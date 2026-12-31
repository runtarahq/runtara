<script lang="ts">
	import type { SchemaField } from '#lib/api/types.js';
	import { hasTree, spaceTree } from '#lib/app/app.svelte.js';
	import BlobUploadField from '#lib/blobs/BlobUploadField.svelte';
	import {
		blankValueForField,
		humanise,
		initialFormValues,
		isRequired,
		isStructuredArrayField,
		isStructuredObjectField,
		isVisible,
		normalizeFormSchema,
		type FormSchemaInput
	} from '#lib/domain/decisions.js';
	import {
		loadConnectionOptions,
		usesConnections,
		type ConnectionOption
	} from '#lib/run/connection-options.js';

	// An answer that is not a single choice: a form generated from the wait step's responseSchema.
	let {
		schema,
		values = $bindable<Record<string, unknown>>({}),
		errors = {},
		disabled = false,
		showErrors = false,
		connections
	}: {
		schema: FormSchemaInput;
		values: Record<string, unknown>;
		errors?: Record<string, string>;
		disabled?: boolean;
		showErrors?: boolean;
		connections?: ConnectionOption[];
	} = $props();

	let touched = $state<Record<string, boolean>>({});
	let lastSchemaSig: string | null = null;
	let loadedConnections = $state<ConnectionOption[]>([]);

	const normalizedSchema = $derived(normalizeFormSchema(schema));

	function orderedEntries(map: Record<string, SchemaField>): [string, SchemaField][] {
		return Object.entries(map).sort(
			([a, x], [b, y]) => (x.order ?? 0) - (y.order ?? 0) || a.localeCompare(b)
		);
	}

	function isPlainObject(v: unknown): v is Record<string, unknown> {
		return typeof v === 'object' && v !== null && !Array.isArray(v);
	}

	$effect.pre(() => {
		const sig = JSON.stringify(normalizedSchema);
		if (lastSchemaSig !== sig) {
			lastSchemaSig = sig;
			const defs = initialFormValues(normalizedSchema);
			for (const [k, v] of Object.entries(defs)) {
				if (values[k] === undefined) values[k] = v;
			}
			touched = {};
		}
		// Ensure structured objects always have an object container before nested bindings mount.
		for (const [k, f] of Object.entries(normalizedSchema)) {
			if (isStructuredObjectField(f) && !isPlainObject(values[k])) {
				values[k] = initialFormValues(f.properties!);
			}
		}
	});

	$effect(() => {
		if (connections !== undefined) return;
		if (!usesConnections(normalizedSchema) || !hasTree()) {
			loadedConnections = [];
			return;
		}
		let cancelled = false;
		void loadConnectionOptions(spaceTree().top.id)
			.then((list) => {
				if (!cancelled) loadedConnections = list;
			})
			.catch(() => {
				if (!cancelled) loadedConnections = [];
			});
		return () => {
			cancelled = true;
		};
	});

	const availableConnections = $derived(connections ?? loadedConnections);
	const fields = $derived(orderedEntries(normalizedSchema));

	function fittingConnections(f: SchemaField): ConnectionOption[] {
		return f.integration
			? availableConnections.filter((c) => c.integrationId === f.integration)
			: availableConnections;
	}
</script>

{#snippet fieldControl(
	key: string,
	f: SchemaField,
	container: Record<string, unknown>,
	path: string,
	needed: boolean,
	overrideLabel?: string
)}
	{@const labelText = overrideLabel ?? f.label ?? humanise(key)}
	{@const fieldError =
		showErrors || touched[path] || (f.requiredWhen && needed) ? errors[path] : undefined}
	{#if f.type === 'file'}
		<div class="flex flex-col gap-1.5 text-support">
			<label for={`decision-field-${path}`} class="font-medium">
				{labelText}{needed ? '' : ' (optional)'}
			</label>
			{#if f.description}<span class="text-muted">{f.description}</span>{/if}
			<BlobUploadField
				id={`decision-field-${path}`}
				bind:value={container[key]}
				{disabled}
				required={needed}
				invalid={Boolean(fieldError)}
				onblur={() => (touched[path] = true)}
			/>
			{#if fieldError}
				<span class="text-meta text-failed-text" role="alert">{fieldError}</span>
			{/if}
		</div>
	{:else if isStructuredObjectField(f)}
		{@const obj = isPlainObject(container[key]) ? container[key] : {}}
		<fieldset
			class="flex flex-col gap-3 rounded-control border border-hairline p-3"
			data-testid={`decision-object-${path}`}
		>
			<legend class="px-1 text-support font-medium">
				{labelText}{needed ? '' : ' (optional)'}
			</legend>
			{#if f.description}<span class="text-meta text-muted">{f.description}</span>{/if}
			{#each orderedEntries(f.properties ?? {}).filter( ([, sf]) => isVisible(sf, obj) ) as [subKey, subField] (subKey)}
				{@render fieldControl(
					subKey,
					subField,
					obj,
					`${path}.${subKey}`,
					isRequired(subField, obj)
				)}
			{/each}
			{#if fieldError}
				<span class="text-meta text-failed-text" role="alert">{fieldError}</span>
			{/if}
		</fieldset>
	{:else if isStructuredArrayField(f)}
		{@const items = Array.isArray(container[key]) ? (container[key] as unknown[]) : []}
		{@const itemField = f.items!}
		{@const itemNoun = itemField.label?.trim() || 'Item'}
		<fieldset
			class="flex flex-col gap-2 rounded-control border border-hairline p-3"
			data-testid={`decision-array-${path}`}
		>
			<legend class="px-1 text-support font-medium">
				{labelText}{needed ? '' : ' (optional)'}
			</legend>
			{#if f.description}<span class="text-meta text-muted">{f.description}</span>{/if}
			{#each items.entries() as [idx] (idx)}
				<div class="flex items-start gap-2" data-testid={`decision-array-item-${path}-${idx}`}>
					<div class="min-w-0 flex-1">
						{@render fieldControl(
							String(idx),
							itemField,
							items as unknown as Record<string, unknown>,
							`${path}.${idx}`,
							true,
							`${itemNoun} ${idx + 1}`
						)}
					</div>
					<button
						type="button"
						class="mt-6 h-9 shrink-0 rounded-control border border-hairline bg-white px-2.5 text-meta text-secondary hover:bg-tint hover:text-ink disabled:text-muted"
						aria-label={`Remove ${itemNoun} ${idx + 1}`}
						{disabled}
						onclick={() => {
							container[key] = items.filter((_, j) => j !== idx);
							touched[path] = true;
						}}
					>
						Remove
					</button>
				</div>
			{/each}
			<div>
				<button
					type="button"
					class="inline-flex h-8 items-center rounded-control border border-dashed border-hairline px-3 text-support text-secondary hover:bg-tint hover:text-ink disabled:text-muted"
					{disabled}
					onclick={() => {
						container[key] = [...items, blankValueForField(itemField)];
						touched[path] = true;
					}}
					data-testid={`decision-array-add-${path}`}
				>
					+ Add {itemNoun.toLowerCase()}
				</button>
			</div>
			{#if fieldError}
				<span class="text-meta text-failed-text" role="alert">{fieldError}</span>
			{/if}
		</fieldset>
	{:else}
		{@const controlId = `decision-field-${path}`}
		{@const errorId = `decision-field-${path}-error`}
		<div class="flex flex-col gap-1.5 text-support">
			<label for={controlId} class="font-medium">
				{labelText}{needed ? '' : ' (optional)'}
			</label>
			{#if f.description}<span class="text-muted">{f.description}</span>{/if}
			{#if f.enum}
				<select
					id={controlId}
					class="h-9 rounded-control border border-hairline bg-white px-2.5 disabled:bg-tint disabled:text-secondary"
					{disabled}
					aria-required={needed ? 'true' : undefined}
					aria-invalid={fieldError ? 'true' : undefined}
					aria-describedby={fieldError ? errorId : undefined}
					bind:value={container[key]}
					onblur={() => (touched[path] = true)}
				>
					{#if f.default === undefined || f.default === null}
						<option value={undefined} disabled={needed}>
							{needed ? 'Select…' : 'None'}
						</option>
					{/if}
					{#each f.enum as v (String(v))}<option value={v}>
							{f.enumOptions?.find((o) => o.value === v)?.label ?? humanise(v)}
						</option>{/each}
				</select>
			{:else if f.type === 'connection'}
				{@const fitting = fittingConnections(f)}
				{#if fitting.length > 0}
					<select
						id={controlId}
						class="h-9 rounded-control border border-hairline bg-white px-2.5 disabled:bg-tint disabled:text-secondary"
						{disabled}
						aria-required={needed ? 'true' : undefined}
						aria-invalid={fieldError ? 'true' : undefined}
						aria-describedby={fieldError ? errorId : undefined}
						bind:value={container[key]}
						onblur={() => (touched[path] = true)}
						data-testid={`decision-connection-${path}`}
					>
						<option value="" disabled={needed}>
							{needed ? 'Select a connection…' : 'None'}
						</option>
						{#each fitting as conn (conn.id)}
							<option value={conn.id}>{conn.title} · {conn.app}</option>
						{/each}
					</select>
				{:else}
					<input
						id={controlId}
						class="h-9 rounded-control border border-hairline px-3 disabled:bg-tint disabled:text-secondary"
						placeholder={f.placeholder ?? 'Connection ID'}
						{disabled}
						aria-required={needed ? 'true' : undefined}
						aria-invalid={fieldError ? 'true' : undefined}
						aria-describedby={fieldError ? errorId : undefined}
						bind:value={container[key]}
						onblur={() => (touched[path] = true)}
						data-testid={`decision-connection-${path}`}
					/>
					<span class="text-meta text-muted">
						{f.integration
							? `No ${f.integration} connections found. Enter a connection ID.`
							: 'No connections found. Enter a connection ID.'}
					</span>
				{/if}
			{:else if f.type === 'boolean'}
				<input
					id={controlId}
					type="checkbox"
					class="size-4"
					{disabled}
					aria-required={needed ? 'true' : undefined}
					aria-invalid={fieldError ? 'true' : undefined}
					aria-describedby={fieldError ? errorId : undefined}
					bind:checked={container[key] as boolean}
					onblur={() => (touched[path] = true)}
				/>
			{:else if f.type === 'number' || f.type === 'integer'}
				<input
					id={controlId}
					type="number"
					step={f.type === 'integer' ? '1' : 'any'}
					class="h-9 rounded-control border border-hairline px-3 disabled:bg-tint disabled:text-secondary"
					placeholder={f.placeholder ?? ''}
					{disabled}
					aria-required={needed ? 'true' : undefined}
					aria-invalid={fieldError ? 'true' : undefined}
					aria-describedby={fieldError ? errorId : undefined}
					bind:value={container[key]}
					onblur={() => (touched[path] = true)}
				/>
			{:else if f.type === 'object' || f.type === 'array'}
				<textarea
					id={controlId}
					rows={3}
					spellcheck="false"
					class="min-h-20 rounded-control border border-hairline px-3 py-2 mono text-meta disabled:bg-tint disabled:text-secondary"
					placeholder={f.placeholder ??
						(f.type === 'array' ? '["item1", "item2"]' : '{"key": "value"}')}
					{disabled}
					aria-required={needed ? 'true' : undefined}
					aria-invalid={fieldError ? 'true' : undefined}
					aria-describedby={fieldError ? errorId : undefined}
					value={typeof container[key] === 'string'
						? container[key]
						: container[key] !== undefined && container[key] !== null
							? JSON.stringify(container[key], null, 2)
							: ''}
					oninput={(e) => (container[key] = e.currentTarget.value)}
					onblur={() => (touched[path] = true)}
					data-testid={`decision-json-${f.type}-${path}`}></textarea>
				{#if !fieldError}
					<span class="text-meta text-muted">
						{f.type === 'array' ? 'JSON array in [ ]' : 'JSON object in { }'}
					</span>
				{/if}
			{:else if f.format === 'date' || f.format === 'datetime'}
				<input
					id={controlId}
					type={f.format === 'datetime' ? 'datetime-local' : 'date'}
					class="h-9 rounded-control border border-hairline px-3 disabled:bg-tint disabled:text-secondary"
					{disabled}
					aria-required={needed ? 'true' : undefined}
					aria-invalid={fieldError ? 'true' : undefined}
					aria-describedby={fieldError ? errorId : undefined}
					bind:value={container[key]}
					onblur={() => (touched[path] = true)}
				/>
			{:else if f.format === 'textarea'}
				<textarea
					id={controlId}
					class="min-h-16 rounded-control border border-hairline px-3 py-2 disabled:bg-tint disabled:text-secondary"
					placeholder={f.placeholder ?? ''}
					{disabled}
					aria-required={needed ? 'true' : undefined}
					aria-invalid={fieldError ? 'true' : undefined}
					aria-describedby={fieldError ? errorId : undefined}
					bind:value={container[key]}
					onblur={() => (touched[path] = true)}></textarea>
			{:else}
				<input
					id={controlId}
					class="h-9 rounded-control border border-hairline px-3 disabled:bg-tint disabled:text-secondary"
					placeholder={f.placeholder ?? ''}
					{disabled}
					aria-required={needed ? 'true' : undefined}
					aria-invalid={fieldError ? 'true' : undefined}
					aria-describedby={fieldError ? errorId : undefined}
					bind:value={container[key]}
					onblur={() => (touched[path] = true)}
				/>
			{/if}
			{#if fieldError}
				<span id={errorId} class="text-meta text-failed-text" role="alert">{fieldError}</span>
			{/if}
		</div>
	{/if}
{/snippet}

<div class="mt-2 flex flex-col gap-3" data-testid="decision-form">
	{#each fields.filter(([, x]) => isVisible(x, values)) as [key, f] (key)}
		{@render fieldControl(key, f, values, key, isRequired(f, values))}
	{/each}
</div>
