<script lang="ts">
	import Button from '#lib/ui/Button.svelte';

	interface MapRow {
		id: number;
		key: string;
		val: string;
	}

	let {
		id,
		name,
		value = {},
		secretEntries = false,
		existingKeys = [],
		disabled = false,
		invalid = false,
		keyPlaceholder = 'Key',
		valuePlaceholder = 'Value',
		onchange
	}: {
		id?: string;
		name: string;
		value?: Record<string, string>;
		secretEntries?: boolean;
		existingKeys?: string[];
		disabled?: boolean;
		invalid?: boolean;
		keyPlaceholder?: string;
		valuePlaceholder?: string;
		onchange?: (next: Record<string, string>) => void;
	} = $props();

	let nextId = 1;
	let rows = $state<MapRow[]>([]);
	let lastEmittedJson = '';

	function normalizeExternal(rec: Record<string, string> | undefined): Record<string, string> {
		const out: Record<string, string> = {};
		if (!rec || typeof rec !== 'object' || Array.isArray(rec)) return out;
		for (const [k, v] of Object.entries(rec)) {
			if (k.trim()) out[k] = typeof v === 'string' ? v : String(v ?? '');
		}
		return out;
	}

	function rowsToRecord(list: MapRow[]): Record<string, string> {
		const out: Record<string, string> = {};
		for (const row of list) {
			const k = row.key.trim();
			if (!k) continue;
			out[k] = row.val;
		}
		return out;
	}

	$effect(() => {
		const external = normalizeExternal(value);
		const json = JSON.stringify(external);
		if (json === lastEmittedJson) return;
		lastEmittedJson = json;
		rows = Object.entries(external).map(([key, val]) => ({
			id: nextId++,
			key,
			val
		}));
	});

	function emit() {
		const next = rowsToRecord(rows);
		lastEmittedJson = JSON.stringify(next);
		onchange?.(next);
	}

	function addRow() {
		rows = [...rows, { id: nextId++, key: '', val: '' }];
		emit();
	}

	function removeRow(rowId: number) {
		rows = rows.filter((r) => r.id !== rowId);
		emit();
	}

	function updateKey(rowId: number, key: string) {
		rows = rows.map((r) => (r.id === rowId ? { ...r, key } : r));
		emit();
	}

	function updateVal(rowId: number, val: string) {
		rows = rows.map((r) => (r.id === rowId ? { ...r, val } : r));
		emit();
	}

	function isExistingConfigured(row: MapRow): boolean {
		const k = row.key.trim();
		return secretEntries && k.length > 0 && existingKeys.includes(k);
	}

	const inputClass = $derived(
		`h-9 w-full rounded-control border bg-white px-3 text-body focus:border-border-focus disabled:bg-tint ${
			invalid ? 'border-failed' : 'border-hairline'
		}`
	);
</script>

<div class="flex flex-col gap-2" data-testid="object-field-{name}">
	{#if rows.length > 0}
		<div class="flex flex-col gap-2">
			{#each rows as row, index (row.id)}
				{@const configured = isExistingConfigured(row)}
				<div
					class="flex flex-wrap items-center gap-2 sm:flex-nowrap"
					data-testid="object-row-{name}"
				>
					<input
						id={index === 0 ? id : undefined}
						class="{inputClass} min-w-0 flex-1 mono"
						type="text"
						autocomplete="off"
						spellcheck="false"
						placeholder={keyPlaceholder}
						aria-label="{name} key {index + 1}"
						{disabled}
						value={row.key}
						oninput={(e) => updateKey(row.id, e.currentTarget.value)}
						data-testid="object-key-{name}"
					/>
					<div class="flex min-w-0 flex-1 items-center gap-2">
						<input
							class="{inputClass} {secretEntries ? 'mono' : ''}"
							type={secretEntries ? 'password' : 'text'}
							autocomplete={secretEntries ? 'new-password' : 'off'}
							spellcheck="false"
							placeholder={configured
								? 'Leave blank to keep current value, or enter new value'
								: valuePlaceholder}
							aria-label="{name} value {index + 1}"
							{disabled}
							value={row.val}
							oninput={(e) => updateVal(row.id, e.currentTarget.value)}
							data-testid="object-value-{name}"
						/>
						{#if configured && !row.val}
							<span class="shrink-0 text-meta text-secondary" data-testid="object-set-{name}">
								Set
							</span>
						{/if}
					</div>
					<Button
						variant="text"
						type="button"
						class="shrink-0"
						{disabled}
						onclick={() => removeRow(row.id)}
						testid="object-remove-{name}"
					>
						Remove
					</Button>
				</div>
			{/each}
		</div>
	{/if}
	<div>
		<Button
			id={rows.length === 0 ? id : undefined}
			variant="secondary"
			type="button"
			{disabled}
			onclick={addRow}
			testid="object-add-{name}"
		>
			Add entry
		</Button>
	</div>
</div>
