<script lang="ts">
	import { page } from '$app/state';
	import type { SetupPage } from '#lib/api/types.js';
	import { safePath } from '#lib/app/access.js';
	import SetupFlow from '#lib/setup/SetupFlow.svelte';

	// /welcome: setup (04). ?page=7&back=/ reopens "Connect your AI tool" from Getting started or Settings.
	const p = Number(page.url.searchParams.get('page'));
	const startPage = (Number.isInteger(p) && p >= 1 && p <= 7 ? p : null) as SetupPage | null;
	const back = safePath(page.url.searchParams.get('back'));
</script>

<SetupFlow {startPage} {back} />
