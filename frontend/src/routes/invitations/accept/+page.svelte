<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';

	// /invitations/accept?tenant=…&token=…: the session accepts the invitation before any page
	// shows (app/session.svelte.ts), then the workspace it was to opens at its home.
	onMount(() => void goto('/', { replaceState: true }));
</script>
