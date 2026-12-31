<script lang="ts">
	import type { StarterTemplate, Suggestion } from '#lib/api/types.js';

	let {
		templates,
		suggestions = [],
		busy = false,
		onselectTemplate,
		onselectSuggestion
	}: {
		templates: StarterTemplate[];
		suggestions?: Suggestion[];
		busy?: boolean;
		onselectTemplate: (template: StarterTemplate | null) => void;
		onselectSuggestion?: (suggestion: Suggestion) => void;
	} = $props();

	const SUBTITLE_BY_ID: Record<string, string> = {
		'ai-agent': 'Multi-turn loop · Prompt cache · Scoped MCP tools',
		'document-extraction-eval': 'PDF upload · Structured output · Side-by-side decision',
		'approval-tool': 'Tagged ai-tool · Pauses for a human decision'
	};

	const DISPLAY_NAME_BY_ID: Record<string, string> = {
		'document-extraction-eval': 'Extract documents & review'
	};

	function templateTitle(t: StarterTemplate): string {
		return DISPLAY_NAME_BY_ID[t.id] ?? t.name;
	}

	function templateSubtitle(t: StarterTemplate): string {
		return SUBTITLE_BY_ID[t.id] ?? t.description;
	}
</script>

<section class="mt-8" aria-label="Starter patterns" data-testid="starter-patterns">
	<h2 class="text-micro font-semibold tracking-eyebrow text-muted">START FROM A PATTERN</h2>
	<ul
		class="mt-2 divide-y divide-row overflow-hidden rounded-container border border-hairline bg-white"
	>
		{#each templates as t (t.id)}
			<li>
				<button
					type="button"
					class="flex w-full items-center justify-between gap-4 px-4 py-3 text-left transition-colors hover:bg-tint disabled:opacity-50"
					disabled={busy}
					onclick={() => onselectTemplate(t)}
					data-testid="starter-template-{t.id}"
				>
					<span class="font-medium text-ink">{templateTitle(t)}</span>
					<span class="text-right text-support text-muted">{templateSubtitle(t)}</span>
				</button>
			</li>
		{/each}
		{#each suggestions as s (s.id)}
			<li>
				<button
					type="button"
					class="flex w-full items-center justify-between gap-4 px-4 py-3 text-left transition-colors hover:bg-tint disabled:opacity-50"
					disabled={busy}
					onclick={() => onselectSuggestion?.(s)}
					data-testid="suggestion"
				>
					<span class="font-medium text-ink">{s.name}</span>
					<span class="text-right text-support text-muted">{s.sourceLabel}</span>
				</button>
			</li>
		{/each}
		<li>
			<button
				type="button"
				class="flex w-full items-center justify-between gap-4 px-4 py-3 text-left transition-colors hover:bg-tint disabled:opacity-50"
				disabled={busy}
				onclick={() => onselectTemplate(null)}
				data-testid="starter-template-blank"
			>
				<span class="font-medium text-ink">Blank callable workflow</span>
				<span class="text-right text-support text-muted">
					Start from scratch · No trigger needed
				</span>
			</button>
		</li>
	</ul>
</section>
