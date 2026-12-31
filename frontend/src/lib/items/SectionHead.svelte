<script lang="ts">
	// A section label (06 style), with an optional link on the right.
	let { title, link = null }: { title: string; link?: { label: string; href: string } | null } =
		$props();
</script>

<!-- A min-height keeps labels in side-by-side columns lined up and touch targets >= 24px. -->
<div class="flex min-h-7 items-center justify-between">
	<h2 class="text-micro font-semibold tracking-eyebrow text-muted">{title}</h2>
	{#if link}<a class="inline-flex min-h-7 items-center text-support link" href={link.href}>
			{link.label}
		</a>{/if}
</div>
