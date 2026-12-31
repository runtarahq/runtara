<script lang="ts">
	// A connection, picked by name (spec 15, "Values"). One written as code (a value from the
	// workflow's inputs, say) is shown and edited as that code. Only connections of the step's
	// app are offered; with none, it offers to connect one (in a new tab, so the draft stays).
	import type { ConnectionSummary } from '#lib/api/types.js';
	import {
		CODE_FIELD_CLASS,
		FIELD_CLASS,
		HINT_CLASS,
		LABEL_CLASS,
		literalText,
		textLiteral
	} from './panel-words';

	let {
		id,
		value = $bindable(''),
		connections,
		all = connections,
		connect = null,
		readonly = false,
		oninput,
		oncommit
	}: {
		id: string;
		/** The connection as code: `"conn-id"`, a value, or '' for none. */
		value: string;
		/** The connections the step can use. */
		connections: ConnectionSummary[];
		/** Every connection, to name one picked earlier that is not of this app. */
		all?: ConnectionSummary[];
		/** The app to connect when there is no connection for it yet. */
		connect?: { integrationId: string; name: string } | null;
		readonly?: boolean;
		oninput: () => void;
		oncommit: () => void;
	} = $props();

	const pickedId = $derived(literalText(value));
	const asCode = $derived(pickedId === null);
	const known = $derived(connections.some((c) => c.id === pickedId));
	/** A connection picked before that is not one of this app's (the app changed, say). */
	const other = $derived(pickedId && !known ? (all.find((c) => c.id === pickedId) ?? null) : null);
	const connectHref = $derived(
		connect ? `/connect?app=${encodeURIComponent(connect.integrationId)}` : null
	);
</script>

<div>
	<label for={id} class={LABEL_CLASS}>Connection</label>
	{#if asCode}
		<input
			{id}
			type="text"
			disabled={readonly}
			bind:value
			oninput={() => oninput()}
			onblur={() => oncommit()}
			class={CODE_FIELD_CLASS}
		/>
		<p class={HINT_CLASS}>Chosen from a value when the step runs.</p>
	{:else}
		<select
			{id}
			disabled={readonly}
			value={pickedId ?? ''}
			onchange={(e) => {
				const next = e.currentTarget.value;
				value = next ? textLiteral(next) : '';
				oncommit();
			}}
			class={FIELD_CLASS}
		>
			<option value="">None</option>
			{#each connections as conn (conn.id)}
				<option value={conn.id}>{conn.title}</option>
			{/each}
			{#if pickedId && !known}
				<option value={pickedId}>
					{other ? `${other.title} (${other.app}, not this app)` : pickedId}
				</option>
			{/if}
		</select>
		{#if other}
			<p class={HINT_CLASS} data-testid="connection-other-app">
				This connection is for {other.app}, not this step's app. Pick another one.
			</p>
		{/if}
		{#if connect && connections.length === 0}
			<p class={HINT_CLASS} data-testid="connection-none">
				No {connect.name} connection yet.
				{#if connectHref && !readonly}
					<a href={connectHref} target="_blank" rel="noopener" class="link">
						Connect {connect.name}
					</a>
					<span>(opens in a new tab; it shows up here when you come back).</span>
				{/if}
			</p>
		{/if}
	{/if}
</div>
