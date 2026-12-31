<script lang="ts">
	import { untrack } from 'svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import {
		cronOf,
		nextRuns,
		PRESETS,
		presetOf,
		runWords,
		validCron,
		WEEKDAYS,
		type Preset
	} from './starts.js';

	// A schedule's times (08): a preset and a time, or a cron typed in, kept in step; the
	// next runs are worked out here, in the schedule's own time zone.
	let {
		expression = $bindable(),
		timezone = $bindable(),
		cronTestId = 'schedule-cron'
	}: { expression: string; timezone: string; cronTestId?: string } = $props();

	const initial = untrack(() => presetOf(expression));
	let preset = $state<Preset>(initial.preset);
	let time = $state(initial.time);
	let weekday = $state(initial.weekday);
	let lastSynced = untrack(() => expression);

	// Keep preset/time/weekday in sync when the parent populates expression after mount (e.g. StartDialog).
	$effect(() => {
		const expr = expression;
		if (expr === lastSynced) return;
		lastSynced = expr;
		const p = presetOf(expr.trim().replace(/\s+/g, ' '));
		preset = p.preset;
		if (p.preset !== 'custom') {
			time = p.time;
			weekday = p.weekday;
		}
	});

	// A preset or time picked writes the cron; a cron typed picks its preset.
	function fromPreset() {
		const cron = cronOf({ preset, time, weekday });
		if (cron) {
			lastSynced = cron;
			expression = cron;
		}
	}
	function fromCron(value: string) {
		lastSynced = value;
		expression = value;
		const p = presetOf(value.trim().replace(/\s+/g, ' '));
		preset = p.preset;
		if (p.preset !== 'custom') {
			time = p.time;
			weekday = p.weekday;
		}
	}

	const zones = (() => {
		try {
			return (Intl as unknown as { supportedValuesOf(k: string): string[] }).supportedValuesOf(
				'timeZone'
			);
		} catch {
			return ['UTC'];
		}
	})();
	const zoneList = $derived(zones.includes(timezone) ? zones : [timezone, ...zones]);

	const valid = $derived(validCron(expression.trim().replace(/\s+/g, ' ')));
	const upcoming = $derived(
		valid ? nextRuns(expression.trim().replace(/\s+/g, ' '), timezone, 3) : []
	);
</script>

<div class="mt-5">
	<div class="text-support font-medium">Runs</div>
	<div class="mt-1.5 overflow-x-auto">
		<Segmented
			label="How often it runs"
			options={PRESETS}
			bind:value={preset}
			onchange={() => fromPreset()}
		/>
	</div>
</div>

<div class="mt-4 flex flex-wrap gap-3">
	{#if preset !== 'custom'}
		<label class="w-32">
			<span class="text-meta text-muted">{preset === 'hourly' ? 'Minute past' : 'At'}</span>
			{#if preset === 'hourly'}
				<input
					class="mt-1 h-8 w-full rounded-control border border-hairline bg-white px-2.5 mono focus:border-border-focus"
					type="number"
					min="0"
					max="59"
					value={Number(time.split(':')[1] ?? 0)}
					oninput={(e) => {
						const m = Math.max(0, Math.min(59, Number(e.currentTarget.value) || 0));
						time = `00:${String(m).padStart(2, '0')}`;
						fromPreset();
					}}
					data-testid="schedule-minute"
				/>
			{:else}
				<input
					class="mt-1 h-8 w-full rounded-control border border-hairline bg-white px-2.5 mono focus:border-border-focus"
					type="time"
					bind:value={time}
					oninput={() => fromPreset()}
					data-testid="schedule-time"
				/>
			{/if}
		</label>
	{/if}
	{#if preset === 'weekly'}
		<label class="w-40">
			<span class="text-meta text-muted">On</span>
			<select
				class="mt-1 h-8 w-full rounded-control border border-hairline bg-white px-2.5"
				bind:value={weekday}
				onchange={() => fromPreset()}
				data-testid="schedule-weekday"
			>
				{#each WEEKDAYS as d, i (d)}<option value={i}>{d}</option>{/each}
			</select>
		</label>
	{/if}
	<label class="min-w-48 flex-1">
		<span class="text-meta text-muted">Time zone</span>
		<select
			class="mt-1 h-8 w-full rounded-control border border-hairline bg-white px-2.5"
			bind:value={timezone}
			data-testid="schedule-zone"
		>
			{#each zoneList as z (z)}<option value={z}>{z}</option>{/each}
		</select>
	</label>
</div>

<label class="mt-4 block">
	<span class="text-support font-medium">Cron</span>
	<input
		class="mt-1.5 h-8 w-full rounded-control border border-hairline bg-white px-2.5 mono focus:border-border-focus"
		value={expression}
		oninput={(e) => fromCron(e.currentTarget.value)}
		aria-invalid={!valid}
		data-testid={cronTestId}
	/>
	<span class="mt-1.5 block text-meta {valid ? 'text-muted' : 'text-failed-text'}">
		{valid
			? 'Five parts: minute, hour, day of month, month, day of week.'
			: 'Enter a 5-part cron schedule, e.g. 0 6 * * *.'}
	</span>
</label>

{#if upcoming.length}
	<div class="mt-4 rounded-container bg-tint px-4 py-3" data-testid="schedule-next">
		<div class="text-meta font-medium text-secondary">Next runs</div>
		<ul class="mt-1 flex flex-col gap-0.5 mono text-support">
			{#each upcoming as at (at.getTime())}<li>{runWords(at, timezone)}</li>{/each}
		</ul>
	</div>
{/if}
