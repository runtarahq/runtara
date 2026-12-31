<script lang="ts">
	// Runtara's mark (the same icon runtara-frontend uses: src/assets/logo/runtara-logo-icon.svg).
	import logo from '#lib/assets/runtara-logo.svg';

	let { size = 22, label = 'Runtara' }: { size?: number; label?: string | null } = $props();
</script>

<img
	src={logo}
	width={size}
	height={size}
	alt={label ?? ''}
	aria-hidden={label ? undefined : 'true'}
	class="block shrink-0"
	data-testid="runtara-logo"
/>
