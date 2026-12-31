<script lang="ts">
	import { untrack } from 'svelte';
	import Button from '#lib/ui/Button.svelte';
	import type { Filter, FilterOp } from './filters';
	import { OPERATORS, OP_WORDS, TYPE_NOTES, checkFilter, valueCount } from './filters';
	import type { Column } from './schema';

	// + Filter: field, operator, value (16, "Filters"). A value the field cannot take is caught
	// here, before anything is sent.
	let { columns, onadd }: { columns: Column[]; onadd: (f: Filter) => void } = $props();

	let path = $state(untrack(() => columns[0]?.path ?? ''));
	const col = $derived(columns.find((c) => c.path === path) ?? columns[0]);
	const ops = $derived(col ? OPERATORS[col.kind] : []);
	let op = $state<FilterOp>('is');
	let value = $state('');
	let value2 = $state('');
	let tried = $state(false);

	$effect.pre(() => {
		// A new field starts at its first operator.
		if (col && !OPERATORS[col.kind].includes(op)) op = OPERATORS[col.kind][0];
	});

	const filter = $derived<Filter>({
		path,
		op,
		...(valueCount(op) >= 1 ? { value } : {}),
		...(valueCount(op) === 2 ? { value2 } : {})
	});
	const error = $derived(col ? checkFilter(filter, col) : null);
	const choosing = $derived(col?.kind === 'choice' && (op === 'is' || op === 'isnot'));
	const multiList = $derived(op === 'in' || op === 'notin');

	function add(e: SubmitEvent) {
		e.preventDefault();
		tried = true;
		if (!col || error) return;
		onadd(filter);
		value = '';
		value2 = '';
		tried = false;
	}
	const input =
		'h-8 w-full min-w-0 rounded-control border border-hairline bg-white px-2.5 text-support focus:border-border-focus';
</script>

<form class="flex flex-col gap-2.5" onsubmit={add} data-testid="filter-builder" novalidate>
	<label class="flex flex-col gap-1">
		<span class="text-meta text-muted">Field</span>
		<select
			class={input}
			bind:value={path}
			onchange={() => {
				value = '';
				value2 = '';
				tried = false;
			}}
			data-testid="filter-field"
		>
			{#each columns as c (c.path)}
				<option value={c.path}>{c.parent ? `${c.parent} · ${c.label}` : c.label}</option>
			{/each}
		</select>
	</label>
	<label class="flex flex-col gap-1">
		<span class="text-meta text-muted">Operator</span>
		<select
			class={input}
			bind:value={op}
			onchange={() => {
				if (valueCount(op) < 2) value2 = '';
				if (valueCount(op) === 0) value = '';
				tried = false;
			}}
			data-testid="filter-op"
		>
			{#each ops as o (o)}<option value={o}>{OP_WORDS[o]}</option>{/each}
		</select>
	</label>
	{#if valueCount(op) > 0}
		<div class="flex flex-col gap-1">
			<span class="text-meta text-muted" id="filter-value-label">Value</span>
			<div class="flex items-center gap-2">
				{#if choosing}
					<select
						class={input}
						bind:value
						aria-labelledby="filter-value-label"
						data-testid="filter-value"
					>
						<option value="" disabled>Pick a value…</option>
						{#each col?.options ?? [] as o (o.value)}<option value={o.value}>
								{o.label}
							</option>{/each}
					</select>
				{:else if multiList}
					<textarea
						rows={2}
						class="w-full min-w-0 rounded-control border border-hairline bg-white px-2.5 py-1.5 text-support focus:border-border-focus"
						placeholder={col?.kind === 'number'
							? '100, 200, 300 (comma or newline)'
							: 'val1, val2 (comma or newline)'}
						bind:value
						aria-labelledby="filter-value-label"
						aria-invalid={tried && error ? 'true' : undefined}
						aria-describedby={tried && error ? 'filter-error' : undefined}
						data-testid="filter-value"></textarea>
				{:else}
					<input
						class={input}
						type={col?.kind === 'date' ? 'date' : 'text'}
						inputmode={col?.kind === 'number' ? 'decimal' : undefined}
						placeholder={col?.kind === 'number' ? '1500' : ''}
						bind:value
						aria-labelledby="filter-value-label"
						aria-invalid={tried && error ? 'true' : undefined}
						aria-describedby={tried && error ? 'filter-error' : undefined}
						data-testid="filter-value"
					/>
					{#if valueCount(op) === 2}
						<span class="text-muted">and</span>
						<input
							class={input}
							type={col?.kind === 'date' ? 'date' : 'text'}
							inputmode={col?.kind === 'number' ? 'decimal' : undefined}
							placeholder={col?.kind === 'number' ? '5000' : ''}
							bind:value={value2}
							aria-label="Second value"
							aria-invalid={tried && error ? 'true' : undefined}
							data-testid="filter-value2"
						/>
					{/if}
				{/if}
			</div>
			{#if tried && error}
				<p
					class="text-meta text-failed-text"
					id="filter-error"
					role="alert"
					data-testid="filter-error"
				>
					{error}
				</p>
			{/if}
		</div>
	{/if}
	<div class="mt-1 flex items-center justify-between gap-3">
		{#if col}<p class="text-meta text-muted" data-testid="type-note">{TYPE_NOTES[col.kind]}</p>{/if}
		<Button variant="primary" type="submit" testid="filter-add">Add</Button>
	</div>
</form>
