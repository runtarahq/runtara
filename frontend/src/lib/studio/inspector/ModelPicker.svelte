<script lang="ts">
	import type { LlmModelInfo } from '#lib/api/types.js';
	import {
		detectModelProviderMismatch,
		getCachedLlmModels,
		isOpenAiCompatibleProvider,
		loadLlmModels,
		modelBadgeList,
		modelCapabilitiesLine,
		partitionLlmModels,
		providerDisplayName,
		providerForConnectionType
	} from '#lib/domain/llm-models.js';
	import { normalizeStringInputExpr } from './inspector-helpers';
	import { literalText, textLiteral } from './panel-words';

	let {
		id = 'model-picker',
		label = 'Model',
		value = $bindable(''),
		provider = null,
		lispExpr = false,
		suggestions = [],
		placeholder = 'Pick or type a model id…',
		disabled = false,
		required = false,
		invalid = false,
		describedBy,
		onchange,
		oncommit
	}: {
		id?: string;
		label?: string | null;
		value: string;
		provider?: string | null;
		lispExpr?: boolean;
		suggestions?: string[];
		placeholder?: string;
		disabled?: boolean;
		required?: boolean;
		invalid?: boolean;
		describedBy?: string;
		onchange?: (next: string) => void;
		oncommit?: () => void;
	} = $props();

	let models = $state.raw<LlmModelInfo[]>([]);
	let catalogSource = $state('');
	let loading = $state(false);
	let open = $state(false);
	let searchText = $state('');
	let filtering = $state(false);
	let activeIndex = $state(-1);
	let rootEl = $state<HTMLDivElement | null>(null);

	const canonicalProvider = $derived(provider ? providerForConnectionType(provider) : null);
	const isCompatibleEndpoint = $derived(isOpenAiCompatibleProvider(provider));

	const parsedLiteral = $derived(lispExpr ? literalText(value) : value);
	const isExpression = $derived(lispExpr && parsedLiteral === null && value.trim() !== '');
	const displayValue = $derived(
		filtering ? searchText : isExpression ? value : (parsedLiteral ?? '')
	);

	const catalogLabel = $derived.by(() => {
		if (isCompatibleEndpoint) return 'Custom endpoint';
		if (canonicalProvider) return `${providerDisplayName(canonicalProvider)} catalog`;
		if (models.length > 0 && models[0]?.provider) {
			return `${providerDisplayName(models[0].provider)} catalog`;
		}
		if (catalogSource) return 'Model catalog';
		return '';
	});

	$effect(() => {
		const p = provider?.trim() || undefined;
		if (isOpenAiCompatibleProvider(p)) {
			models = [];
			catalogSource = 'OpenAI-compatible API';
			loading = false;
			return;
		}
		const cached = getCachedLlmModels(p);
		if (cached) {
			models = cached.models;
			catalogSource = cached.source;
			loading = false;
			return;
		}
		let stale = false;
		loading = true;
		void loadLlmModels(p)
			.then((res) => {
				if (stale) return;
				models = res.models ?? [];
				catalogSource = res.source ?? '';
			})
			.catch(() => {
				if (stale) return;
				models = [];
				catalogSource = '';
			})
			.finally(() => {
				if (!stale) loading = false;
			});
		return () => {
			stale = true;
		};
	});

	const partitioned = $derived(
		partitionLlmModels(models, filtering && !isExpression ? searchText : '')
	);
	const flatOptions = $derived([...partitioned.recommended, ...partitioned.other]);
	const matchedModel = $derived.by(() => {
		if (isExpression) return null;
		const needle = (parsedLiteral ?? '').trim();
		if (!needle) return null;
		return models.find((m) => m.modelId === needle) ?? null;
	});
	const capabilitiesSummary = $derived(modelCapabilitiesLine(matchedModel));
	const mismatch = $derived(
		!isExpression && canonicalProvider
			? detectModelProviderMismatch(parsedLiteral, canonicalProvider, models)
			: null
	);

	const listId = $derived(`${id}-listbox`);
	const activeOptionId = $derived(
		activeIndex >= 0 && activeIndex < flatOptions.length ? `${id}-opt-${activeIndex}` : undefined
	);

	function emitValue(nextRaw: string, commitNow = false) {
		value = nextRaw;
		onchange?.(nextRaw);
		if (commitNow) oncommit?.();
	}

	function selectModel(modelId: string) {
		const encoded = lispExpr ? textLiteral(modelId) : modelId;
		filtering = false;
		searchText = modelId;
		open = false;
		activeIndex = -1;
		emitValue(encoded, true);
	}

	function handleInput(raw: string) {
		filtering = true;
		searchText = raw;
		open = !isCompatibleEndpoint && (models.length > 0 || (lispExpr && suggestions.length > 0));
		activeIndex = -1;
		const encoded = lispExpr ? normalizeStringInputExpr(raw) : raw;
		emitValue(encoded, false);
	}

	function handleKeydown(e: KeyboardEvent) {
		if (disabled) return;
		if (e.key === 'ArrowDown') {
			if (!open && flatOptions.length > 0) {
				e.preventDefault();
				open = true;
				activeIndex = 0;
				return;
			}
			if (open && flatOptions.length > 0) {
				e.preventDefault();
				activeIndex = activeIndex < flatOptions.length - 1 ? activeIndex + 1 : 0;
			}
		} else if (e.key === 'ArrowUp') {
			if (open && flatOptions.length > 0) {
				e.preventDefault();
				activeIndex = activeIndex > 0 ? activeIndex - 1 : flatOptions.length - 1;
			}
		} else if (e.key === 'Enter' && open && activeIndex >= 0 && activeIndex < flatOptions.length) {
			e.preventDefault();
			selectModel(flatOptions[activeIndex].modelId);
		} else if (e.key === 'Escape' && open) {
			e.preventDefault();
			open = false;
			filtering = false;
			activeIndex = -1;
		} else if (e.key === 'Home' && open && flatOptions.length > 0) {
			activeIndex = 0;
		} else if (e.key === 'End' && open && flatOptions.length > 0) {
			activeIndex = flatOptions.length - 1;
		}
	}

	function handleFocusOut(e: FocusEvent) {
		const nextTarget = e.relatedTarget as Node | null;
		if (nextTarget && rootEl?.contains(nextTarget)) return;
		open = false;
		filtering = false;
		activeIndex = -1;
		oncommit?.();
	}
</script>

<div bind:this={rootEl} class="relative" onfocusout={handleFocusOut} data-testid="model-picker">
	{#if label !== null}
		<div class="mb-1 flex items-baseline justify-between gap-3 text-meta">
			<label for={id} class="shrink-0 font-medium text-secondary">
				{label}
				{#if required}
					<span class="text-failed-text" aria-label="required">*</span>
				{/if}
			</label>
			{#if catalogLabel}
				<span
					class="max-w-40 truncate text-right text-muted"
					title={catalogSource || undefined}
					data-testid="model-catalog-label"
				>
					{catalogLabel}
				</span>
			{/if}
		</div>
	{/if}

	<div class="relative flex items-center">
		<input
			{id}
			type="text"
			role="combobox"
			aria-autocomplete="list"
			aria-expanded={open}
			aria-controls={listId}
			aria-activedescendant={activeOptionId}
			aria-required={required ? 'true' : undefined}
			aria-invalid={invalid ? 'true' : undefined}
			aria-describedby={describedBy}
			autocomplete="off"
			spellcheck="false"
			{disabled}
			placeholder={isCompatibleEndpoint ? 'e.g. Qwen/Qwen3-32B' : placeholder}
			value={displayValue}
			onfocus={() => {
				if (!disabled && !isCompatibleEndpoint && models.length > 0) {
					open = true;
				}
			}}
			oninput={(e) => handleInput(e.currentTarget.value)}
			onkeydown={handleKeydown}
			class="h-8 w-full rounded-control border bg-white pr-8 pl-2.5 text-support text-ink disabled:bg-tint disabled:text-muted {invalid
				? 'border-failed focus:border-failed'
				: 'border-line focus:border-border-focus'} {isExpression ? 'mono' : ''}"
			data-testid="model-picker-input"
		/>
		{#if !isCompatibleEndpoint && (models.length > 0 || loading)}
			<button
				type="button"
				tabindex={-1}
				aria-label="Toggle model catalog"
				{disabled}
				onclick={() => {
					filtering = false;
					open = !open;
				}}
				class="absolute right-1 flex size-6 items-center justify-center rounded-control text-muted hover:text-ink disabled:opacity-40"
				data-testid="model-picker-toggle"
			>
				<svg
					viewBox="0 0 24 24"
					fill="none"
					stroke="currentColor"
					stroke-width="2"
					stroke-linecap="round"
					stroke-linejoin="round"
					class="size-3.5"
					aria-hidden="true"
				>
					<path d="m6 9 6 6 6-6" />
				</svg>
			</button>
		{/if}
	</div>

	{#if open && (flatOptions.length > 0 || (lispExpr && suggestions.length > 0))}
		<div
			id={listId}
			role="listbox"
			aria-label="LLM models"
			class="absolute z-30 mt-1 max-h-64 w-full overflow-y-auto rounded-container border border-hairline bg-white py-1 shadow-popover"
			data-testid="model-picker-listbox"
		>
			{#if partitioned.recommended.length > 0}
				<div
					class="px-3 pt-1.5 pb-1 text-2xs font-semibold tracking-eyebrow text-muted"
					role="presentation"
				>
					RECOMMENDED
				</div>
				{#each partitioned.recommended as model, idx (model.modelId)}
					{@const badges = modelBadgeList(model)}
					{@const selected = parsedLiteral === model.modelId}
					<button
						id="{id}-opt-{idx}"
						type="button"
						role="option"
						aria-selected={selected}
						onmousedown={(e) => e.preventDefault()}
						onclick={() => selectModel(model.modelId)}
						class="flex w-full flex-col gap-0.5 px-3 py-1.5 text-left transition-colors {activeIndex ===
						idx
							? 'bg-selected'
							: 'hover:bg-tint'}"
						data-testid="model-option"
						data-model-id={model.modelId}
					>
						<div class="flex items-center justify-between gap-2">
							<span class="truncate text-support font-medium text-ink">{model.modelName}</span>
							{#if badges.length > 0}
								<span class="shrink-0 text-2xs text-muted">{badges.join(' · ')}</span>
							{/if}
						</div>
						<span class="truncate mono text-2xs text-muted">{model.modelId}</span>
					</button>
				{/each}
			{/if}

			{#if partitioned.other.length > 0}
				<div
					class="px-3 pt-2 pb-1 text-2xs font-semibold tracking-eyebrow text-muted {partitioned
						.recommended.length > 0
						? 'mt-1 border-t border-row'
						: ''}"
					role="presentation"
				>
					OTHER MODELS
				</div>
				{#each partitioned.other as model, rawIdx (model.modelId)}
					{@const idx = partitioned.recommended.length + rawIdx}
					{@const badges = modelBadgeList(model)}
					{@const selected = parsedLiteral === model.modelId}
					<button
						id="{id}-opt-{idx}"
						type="button"
						role="option"
						aria-selected={selected}
						onmousedown={(e) => e.preventDefault()}
						onclick={() => selectModel(model.modelId)}
						class="flex w-full flex-col gap-0.5 px-3 py-1.5 text-left transition-colors {activeIndex ===
						idx
							? 'bg-selected'
							: 'hover:bg-tint'}"
						data-testid="model-option"
						data-model-id={model.modelId}
					>
						<div class="flex items-center justify-between gap-2">
							<span class="truncate text-support font-medium text-ink">{model.modelName}</span>
							{#if badges.length > 0}
								<span class="shrink-0 text-2xs text-muted">{badges.join(' · ')}</span>
							{/if}
						</div>
						<span class="truncate mono text-2xs text-muted">{model.modelId}</span>
					</button>
				{/each}
			{/if}

			{#if lispExpr && suggestions.length > 0 && filtering && searchText.startsWith('(')}
				<div
					class="mt-1 border-t border-row px-3 pt-2 pb-1 text-2xs font-semibold tracking-eyebrow text-muted"
					role="presentation"
				>
					EXPRESSIONS
				</div>
				{#each suggestions.slice(0, 6) as expr (expr)}
					<button
						type="button"
						role="option"
						aria-selected={value === expr}
						onmousedown={(e) => e.preventDefault()}
						onclick={() => {
							filtering = false;
							open = false;
							emitValue(expr, true);
						}}
						class="flex w-full items-center px-3 py-1.5 text-left mono text-meta text-ink hover:bg-tint"
					>
						{expr}
					</button>
				{/each}
			{/if}
		</div>
	{/if}

	{#if capabilitiesSummary}
		<p class="mt-1 text-meta text-muted" data-testid="model-capabilities">
			{capabilitiesSummary}
		</p>
	{:else if isCompatibleEndpoint}
		<p class="mt-1 text-meta text-muted" data-testid="model-compatible-hint">
			Enter the model identifier served by your endpoint.
		</p>
	{:else if isExpression}
		<p class="mt-1 text-meta text-muted" data-testid="model-expression-hint">
			Chosen from an expression when the step runs.
		</p>
	{/if}

	{#if mismatch}
		<p class="mt-1 text-meta text-waiting-text" data-testid="model-provider-mismatch">
			This model belongs to {mismatch.expectedProviderName} — pick a {mismatch.selectedProviderName}
			model.
		</p>
	{/if}
</div>
