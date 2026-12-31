<script lang="ts">
	// Marks a node whose note is hidden (Notes toggle off). Clicking the node opens the note in
	// the Inspector.
	let { note }: { note: string | undefined } = $props();
</script>

<span
	class="absolute -top-1.5 -right-1.5 z-10 flex size-4 items-center justify-center rounded-full border border-waiting-border bg-waiting-surface text-2xs leading-none text-waiting-strong"
	data-testid="studio-note-glyph"
	title={note}
	aria-label="Has a note"
	role="img"
>
	✎
</span>
