<script lang="ts">
	import type { KvEntry } from './inspector-helpers';

	let {
		label,
		entries = $bindable<KvEntry[]>([]),
		readonly = false,
		keyPlaceholder = 'key',
		valuePlaceholder = 'value',
		suggestions = [],
		addLabel = '+ Add',
		emptyText = 'None yet',
		onchange,
		oncommit
	}: {
		label: string;
		entries: KvEntry[];
		readonly?: boolean;
		keyPlaceholder?: string;
		valuePlaceholder?: string;
		suggestions?: string[];
		addLabel?: string;
		emptyText?: string;
		/** Every keystroke: the form schedules an apply. */
		onchange?: () => void;
		/** Blur, add or remove: the form applies now. */
		oncommit?: () => void;
	} = $props();

	const listId = `kv-suggestions-${Math.random().toString(36).slice(2, 8)}`;

	function addEntry() {
		entries = [...entries, { key: '', value: '' }];
		onchange?.();
	}

	function removeEntry(index: number) {
		entries = entries.filter((_, i) => i !== index);
		onchange?.();
		oncommit?.();
	}

	function updateKey(index: number, nextKey: string) {
		entries = entries.map((e, i) => (i === index ? { ...e, key: nextKey } : e));
		onchange?.();
	}

	function updateValue(index: number, nextVal: string) {
		entries = entries.map((e, i) => (i === index ? { ...e, value: nextVal } : e));
		onchange?.();
	}
</script>

<div class="space-y-1.5">
	<div class="flex items-center justify-between">
		<span class="text-meta text-secondary">{label}</span>
		{#if !readonly}
			<button
				type="button"
				class="text-meta font-medium text-link hover:text-link-hover"
				onclick={addEntry}
			>
				{addLabel}
			</button>
		{/if}
	</div>

	{#if suggestions.length > 0}
		<datalist id={listId}>
			{#each suggestions as item (item)}
				<option value={item}></option>
			{/each}
		</datalist>
	{/if}

	{#if entries.length === 0}
		<div class="text-meta text-muted">{emptyText}</div>
	{:else}
		<div class="space-y-1.5">
			{#each entries as entry, idx (idx)}
				<div class="flex items-center gap-1.5">
					<input
						type="text"
						aria-label={`${label} key ${idx + 1}`}
						placeholder={keyPlaceholder}
						disabled={readonly}
						value={entry.key}
						oninput={(e) => updateKey(idx, e.currentTarget.value)}
						onblur={() => oncommit?.()}
						class="h-8 min-w-0 flex-1 rounded-control border border-line bg-white px-2 mono text-support text-ink disabled:bg-tint disabled:text-muted"
					/>
					<input
						type="text"
						aria-label={`${label} value ${idx + 1}`}
						placeholder={valuePlaceholder}
						list={suggestions.length > 0 ? listId : undefined}
						disabled={readonly}
						value={entry.value}
						oninput={(e) => updateValue(idx, e.currentTarget.value)}
						onblur={() => oncommit?.()}
						class="h-8 min-w-0 flex-1 rounded-control border border-line bg-white px-2 mono text-support text-ink disabled:bg-tint disabled:text-muted"
					/>
					{#if !readonly}
						<button
							type="button"
							aria-label={`Remove ${label} ${idx + 1}`}
							class="flex size-8 shrink-0 items-center justify-center rounded-control border border-hairline text-support text-muted hover:bg-tint hover:text-failed-text"
							onclick={() => removeEntry(idx)}
						>
							×
						</button>
					{/if}
				</div>
			{/each}
		</div>
	{/if}
</div>
