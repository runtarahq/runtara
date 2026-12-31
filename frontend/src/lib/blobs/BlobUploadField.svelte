<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { BlobRef } from '#lib/api/types.js';
	import { formatBytes, isBlobRef } from '#lib/domain/blob-ref.js';
	import Button from '#lib/ui/Button.svelte';

	let {
		id,
		value = $bindable<unknown>(),
		disabled = false,
		required = false,
		invalid = false,
		describedBy,
		onblur
	}: {
		id?: string;
		value: unknown;
		disabled?: boolean;
		required?: boolean;
		invalid?: boolean;
		describedBy?: string;
		onblur?: () => void;
	} = $props();

	let uploading = $state(false);
	let uploadError = $state<string | null>(null);
	let fileInputEl = $state<HTMLInputElement | null>(null);

	const currentBlob = $derived<BlobRef | null>(isBlobRef(value) ? value : null);

	async function handleFileChange(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		if (!file) return;
		uploading = true;
		uploadError = null;
		try {
			const blobRef = await core.uploadBlob(file);
			value = blobRef;
		} catch (err) {
			uploadError =
				err instanceof ApiRequestError
					? err.message
					: err instanceof Error
						? err.message
						: 'File upload failed.';
		} finally {
			uploading = false;
			input.value = '';
			onblur?.();
		}
	}

	function clearFile() {
		value = null;
		uploadError = null;
		if (fileInputEl) fileInputEl.value = '';
		onblur?.();
	}
</script>

<div class="flex flex-col gap-1.5" data-testid="blob-upload-field">
	<input
		bind:this={fileInputEl}
		{id}
		type="file"
		disabled={disabled || uploading}
		aria-required={required ? 'true' : undefined}
		aria-invalid={invalid || uploadError ? 'true' : undefined}
		aria-describedby={describedBy}
		onchange={(e) => void handleFileChange(e)}
		onblur={() => onblur?.()}
		class="sr-only"
		data-testid="blob-file-input"
	/>

	{#if currentBlob}
		<div
			class="flex flex-wrap items-center justify-between gap-2 rounded-control border border-hairline bg-tint px-3 py-2 text-support"
			data-testid="blob-upload-selected"
		>
			<div class="min-w-0 flex-1">
				<div class="truncate font-medium text-ink">
					{currentBlob.filename || currentBlob.$runtaraBlob}
				</div>
				<div class="mono text-2xs text-muted">
					{currentBlob.contentType} · {formatBytes(currentBlob.sizeBytes)} · {currentBlob.$runtaraBlob}
				</div>
			</div>
			<div class="flex items-center gap-1.5">
				<Button
					type="button"
					variant="secondary"
					disabled={disabled || uploading}
					onclick={() => fileInputEl?.click()}
					testid="blob-replace-btn"
				>
					Replace
				</Button>
				<Button
					type="button"
					variant="text"
					disabled={disabled || uploading}
					onclick={clearFile}
					testid="blob-clear-btn"
				>
					Remove
				</Button>
			</div>
		</div>
	{:else}
		<div
			class="flex items-center justify-between gap-2 rounded-control border px-3 py-2 text-support {invalid ||
			uploadError
				? 'border-failed bg-failed-surface/30'
				: 'border-hairline bg-white'}"
		>
			<span class="text-muted">
				{uploading ? 'Uploading file…' : 'No file selected'}
			</span>
			<Button
				type="button"
				variant="secondary"
				disabled={disabled || uploading}
				onclick={() => fileInputEl?.click()}
				testid="blob-choose-btn"
			>
				{uploading ? 'Uploading…' : 'Choose file'}
			</Button>
		</div>
	{/if}

	{#if uploadError}
		<p class="text-meta text-failed-text" role="alert" data-testid="blob-upload-error">
			{uploadError}
		</p>
	{/if}
</div>
