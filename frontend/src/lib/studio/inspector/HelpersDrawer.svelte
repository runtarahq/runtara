<script lang="ts">
	import Button from '#lib/ui/Button.svelte';
	import type { FlowGraphView, HelperSummary, UiEdit } from '../types';
	import { stepName } from '../words';
	import { parseHelperParams } from './inspector-helpers';

	let {
		open = $bindable(false),
		flowGraph = null,
		readonly = false,
		onApplyEdit,
		onSelectNode
	}: {
		open: boolean;
		flowGraph: FlowGraphView | null;
		readonly?: boolean;
		onApplyEdit: (edit: UiEdit) => Promise<boolean>;
		onSelectNode?: (nodeId: string) => void;
	} = $props();

	const helpers = $derived<HelperSummary[]>(flowGraph?.helpers ?? []);
	const nodesById = $derived(new Map((flowGraph?.nodes ?? []).map((n) => [n.id, n])));

	let editingPreviousName = $state<string | null>(null);
	let nameDraft = $state('');
	let paramsDraft = $state('');
	let bodyDraft = $state('');
	let errorMsg = $state<string | null>(null);
	let saving = $state(false);

	function startNewHelper() {
		editingPreviousName = null;
		nameDraft = '';
		paramsDraft = '';
		bodyDraft = '';
		errorMsg = null;
	}

	function startEditHelper(helper: HelperSummary) {
		editingPreviousName = helper.name;
		nameDraft = helper.name;
		paramsDraft = `[${(helper.params ?? []).join(' ')}]`;
		bodyDraft = extractHelperBody(helper);
		errorMsg = null;
	}

	function skipWsAndComments(src: string, idx: number): number {
		let i = idx;
		while (i < src.length) {
			const ch = src[i];
			if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === ',') {
				i += 1;
				continue;
			}
			if (ch === ';') {
				const nl = src.indexOf('\n', i);
				if (nl === -1) return src.length;
				i = nl + 1;
				continue;
			}
			break;
		}
		return i;
	}

	function scanStringEnd(src: string, start: number): number {
		let i = start + 1;
		while (i < src.length) {
			const ch = src[i];
			if (ch === '\\') {
				i += 2;
				continue;
			}
			if (ch === '"') {
				return i + 1;
			}
			i += 1;
		}
		return -1;
	}

	function scanFormEnd(src: string, start: number): number {
		if (start >= src.length) return -1;
		const first = src[start];
		if (first === '"') {
			return scanStringEnd(src, start);
		}
		if (first === '(' || first === '[' || first === '{') {
			let depth = 0;
			let i = start;
			while (i < src.length) {
				const ch = src[i];
				if (ch === '"') {
					const end = scanStringEnd(src, i);
					if (end === -1) return -1;
					i = end;
					continue;
				}
				if (ch === ';') {
					const nl = src.indexOf('\n', i);
					if (nl === -1) return -1;
					i = nl + 1;
					continue;
				}
				if (ch === '\\') {
					i += 2;
					continue;
				}
				if (ch === '(' || ch === '[' || ch === '{') {
					depth += 1;
				} else if (ch === ')' || ch === ']' || ch === '}') {
					depth -= 1;
					if (depth === 0) {
						return i + 1;
					}
				}
				i += 1;
			}
			return -1;
		}
		let i = start;
		while (i < src.length) {
			const ch = src[i];
			if (
				ch === ' ' ||
				ch === '\t' ||
				ch === '\n' ||
				ch === '\r' ||
				ch === ',' ||
				ch === ';' ||
				ch === '(' ||
				ch === ')' ||
				ch === '[' ||
				ch === ']' ||
				ch === '{' ||
				ch === '}' ||
				ch === '"'
			) {
				break;
			}
			i += 1;
		}
		return i;
	}

	function extractHelperBody(helper: HelperSummary): string {
		const snippet = helper.sourceSnippet?.trim() ?? '';
		if (!snippet) return '';

		const formStart = skipWsAndComments(snippet, 0);
		if (snippet[formStart] !== '(') return snippet;
		const outerEnd = scanFormEnd(snippet, formStart);
		if (outerEnd === -1 || outerEnd < 2) return snippet;
		const outerCloseParen = outerEnd - 1;

		let i = skipWsAndComments(snippet, formStart + 1);
		const headEnd = scanFormEnd(snippet, i);
		if (headEnd === -1 || snippet.slice(i, headEnd) !== 'defn-') return snippet;

		i = skipWsAndComments(snippet, headEnd);
		const nameEnd = scanFormEnd(snippet, i);
		if (nameEnd === -1 || nameEnd === i) return snippet;
		i = nameEnd;

		while (i < outerCloseParen) {
			i = skipWsAndComments(snippet, i);
			if (i >= outerCloseParen) return snippet;
			const ch = snippet[i];
			if (ch === '"' || ch === '{') {
				const skipped = scanFormEnd(snippet, i);
				if (skipped === -1 || skipped > outerCloseParen) return snippet;
				i = skipped;
				continue;
			}
			if (ch === '[') {
				const paramsEnd = scanFormEnd(snippet, i);
				if (paramsEnd === -1 || paramsEnd > outerCloseParen) return snippet;
				const inner = snippet.slice(paramsEnd, outerCloseParen).trim();
				return inner || snippet;
			}
			return snippet;
		}
		return snippet;
	}

	async function handleSave(e: SubmitEvent) {
		e.preventDefault();
		if (readonly) return;

		const trimmedName = nameDraft.trim();
		const trimmedBody = bodyDraft.trim();
		if (!trimmedName) {
			errorMsg = 'Give the helper a name.';
			return;
		}
		if (!trimmedBody) {
			errorMsg = 'Write what it returns under Body.';
			return;
		}

		// Client-side duplicate check when adding a new helper (ui_edits.rs overwrites silently otherwise)
		if (editingPreviousName === null && helpers.some((h) => h.name === trimmedName)) {
			errorMsg = `“${trimmedName}” already exists. Pick another name or edit that one.`;
			return;
		}

		saving = true;
		errorMsg = null;
		const ok = await onApplyEdit({
			op: 'upsertHelper',
			name: trimmedName,
			...(editingPreviousName ? { previousName: editingPreviousName } : {}),
			params: parseHelperParams(paramsDraft),
			bodySource: trimmedBody
		});
		saving = false;
		if (ok) {
			startNewHelper();
		} else {
			errorMsg = 'Could not save. Check the name and the body.';
		}
	}

	async function handleDelete(name: string) {
		if (readonly) return;
		await onApplyEdit({ op: 'deleteHelper', name });
		if (editingPreviousName === name) {
			startNewHelper();
		}
	}

	function handleKeyDown(e: KeyboardEvent) {
		if (open && e.key === 'Escape') {
			e.preventDefault();
			open = false;
		}
	}
</script>

<svelte:window onkeydown={handleKeyDown} />

{#if open}
	<div
		data-testid="studio-helpers-drawer"
		role="dialog"
		aria-label="Helpers"
		class="fixed top-28 right-4 bottom-4 z-40 flex w-96 max-w-viewport flex-col overflow-hidden rounded-panel border border-line bg-white shadow-drawer"
	>
		<div class="flex items-center justify-between border-b border-hairline px-4 py-2.5">
			<div>
				<h2 class="text-lead font-semibold text-ink">Helpers</h2>
				<p class="text-micro text-muted">Small functions any step in this workflow can use</p>
			</div>
			<button
				type="button"
				aria-label="Close"
				class="flex size-7 items-center justify-center rounded-control text-lead text-muted hover:bg-tint hover:text-ink"
				onclick={() => (open = false)}
			>
				×
			</button>
		</div>

		<div class="min-h-0 flex-1 space-y-3 overflow-y-auto p-4">
			<div class="flex items-center justify-between">
				<span class="text-micro font-medium text-secondary">
					{helpers.length === 0 ? 'None yet' : `${helpers.length} in this workflow`}
				</span>
				{#if !readonly}
					<Button type="button" variant="secondary" onclick={startNewHelper}>New</Button>
				{/if}
			</div>

			{#if helpers.length === 0}
				<p class="rounded-control border border-hairline bg-tint px-3 py-2 text-meta text-muted">
					Write a helper once and call it from any step’s value.
				</p>
			{:else}
				<ul class="space-y-2">
					{#each helpers as helper (helper.name)}
						<li class="rounded-control border border-hairline bg-tint p-2.5">
							<div class="flex items-center justify-between gap-2">
								<div class="flex min-w-0 items-center gap-1.5 text-meta">
									<span class="truncate mono font-semibold text-ink">{helper.name}</span>
									{#if (helper.params ?? []).length > 0}
										<span class="truncate text-muted">
											· takes {(helper.params ?? []).join(', ')}
										</span>
									{/if}
									{#if helper.canFail}
										<span
											data-testid="helper-can-fail-badge"
											class="shrink-0 rounded-full border border-waiting-border bg-waiting-surface px-1.5 py-0.5 text-2xs font-medium text-waiting-text"
										>
											can fail
										</span>
									{/if}
								</div>
								{#if !readonly}
									<div class="flex items-center gap-1.5">
										<button
											type="button"
											class="text-2xs font-medium text-link hover:underline"
											onclick={() => startEditHelper(helper)}
										>
											Edit
										</button>
										<button
											type="button"
											aria-label={`Remove ${helper.name}`}
											class="text-2xs font-medium text-failed-text hover:underline"
											onclick={() => handleDelete(helper.name)}
										>
											Remove
										</button>
									</div>
								{/if}
							</div>

							{#if helper.sourceSnippet}
								<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
								<pre
									tabindex="0"
									role="region"
									aria-label={`${helper.name} source`}
									class="mt-1.5 overflow-x-auto rounded border border-hairline bg-white p-1.5 mono text-2xs text-secondary">{helper.sourceSnippet}</pre>
							{/if}

							{#if (helper.calledBy ?? []).length > 0}
								<div class="mt-1.5 flex flex-wrap items-center gap-1">
									<span class="text-2xs text-muted">Used by</span>
									{#each helper.calledBy ?? [] as caller (caller)}
										{@const callerNode = nodesById.get(caller)}
										{#if callerNode}
											<button
												type="button"
												class="rounded border border-dataflow-up-border bg-dataflow-up-surface px-1.5 py-0.5 text-2xs text-link hover:bg-selected"
												onclick={() => onSelectNode?.(caller)}
											>
												{stepName(callerNode)}
											</button>
										{:else}
											<span
												class="rounded border border-hairline bg-white px-1.5 py-0.5 mono text-2xs text-secondary"
											>
												{caller}
											</span>
										{/if}
									{/each}
								</div>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}

			{#if !readonly}
				<form class="space-y-2.5 border-t border-hairline pt-3" onsubmit={handleSave}>
					<div class="text-2xs font-semibold tracking-label text-muted uppercase">
						{editingPreviousName ? `Edit ${editingPreviousName}` : 'New'}
					</div>

					<div>
						<label for="helper-name" class="mb-1 block text-micro font-medium text-secondary">
							Name
						</label>
						<input
							id="helper-name"
							type="text"
							placeholder="apply-discount"
							bind:value={nameDraft}
							class="h-8 w-full rounded-control border border-line bg-white px-2.5 mono text-meta text-ink"
						/>
					</div>

					<div>
						<label for="helper-params" class="mb-1 block text-micro font-medium text-secondary">
							Params
						</label>
						<input
							id="helper-params"
							type="text"
							placeholder="[amount rate]"
							bind:value={paramsDraft}
							class="h-8 w-full rounded-control border border-line bg-white px-2.5 mono text-meta text-ink"
						/>
					</div>

					<div>
						<label for="helper-body" class="mb-1 block text-micro font-medium text-secondary">
							Body
						</label>
						<textarea
							id="helper-body"
							rows={4}
							placeholder="(* amount (- 1 rate))"
							bind:value={bodyDraft}
							class="w-full rounded-control border border-line bg-white p-2 mono text-meta text-ink"
						></textarea>
					</div>

					{#if errorMsg}
						<p
							role="alert"
							class="rounded-control bg-failed-surface px-2.5 py-1.5 text-micro text-failed-text"
						>
							{errorMsg}
						</p>
					{/if}

					<div class="flex items-center justify-end gap-2">
						{#if editingPreviousName}
							<Button type="button" variant="secondary" onclick={startNewHelper}>Cancel</Button>
						{/if}
						<Button type="submit" variant="primary" disabled={saving}>
							{saving ? 'Saving…' : 'Save'}
						</Button>
					</div>
				</form>
			{/if}
		</div>
	</div>
{/if}
