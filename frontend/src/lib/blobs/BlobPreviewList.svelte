<script lang="ts">
	import { ApiRequestError, apiBase, core } from '#lib/api/client.js';
	import type { BlobPreviewUrlResponse, BlobRef } from '#lib/api/types.js';
	import {
		formatBytes,
		isActiveMimeType,
		isInlinePreviewableMime,
		isSafeHttpPreviewUrl,
		resolvePreviewUrl
	} from '#lib/domain/blob-ref.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';

	let {
		blobs,
		heading = 'ATTACHMENTS',
		selectedBlobId = null,
		onselectpreview = null
	}: {
		blobs: BlobRef[];
		heading?: string;
		selectedBlobId?: string | null;
		onselectpreview?: ((blob: BlobRef) => void) | null;
	} = $props();

	let loadingId = $state<string | null>(null);
	let previewError = $state<string | null>(null);
	let activePreview = $state<{
		blob: BlobRef;
		info: BlobPreviewUrlResponse;
		url: string;
	} | null>(null);

	function previewOrigin(): string | null {
		if (typeof window !== 'undefined' && window.__RUNTARA_CONFIG__?.blobPreviewOrigin) {
			return window.__RUNTARA_CONFIG__.blobPreviewOrigin;
		}
		return (import.meta.env.VITE_BLOB_PREVIEW_ORIGIN as string | undefined) ?? null;
	}

	async function openBlob(blob: BlobRef, preferInline: boolean) {
		if (preferInline && onselectpreview) {
			previewError = null;
			onselectpreview(blob);
			return;
		}
		loadingId = blob.$runtaraBlob;
		previewError = null;
		try {
			const info = await core.getBlobPreviewUrl(blob.$runtaraBlob);
			const resolved = resolvePreviewUrl(info.url, apiBase(), previewOrigin());
			if (!isSafeHttpPreviewUrl(resolved)) {
				previewError = 'Refused unsafe preview URL scheme.';
				return;
			}
			const canEmbedInline =
				preferInline && !info.activeMime && isInlinePreviewableMime(info.contentType);
			if (canEmbedInline) {
				activePreview = { blob, info, url: resolved };
			} else if (typeof window !== 'undefined') {
				window.open(resolved, '_blank', 'noopener,noreferrer');
			}
		} catch (err) {
			previewError =
				err instanceof ApiRequestError
					? err.message
					: 'Could not create a preview link for this file.';
		} finally {
			loadingId = null;
		}
	}
</script>

{#if blobs.length > 0}
	<div class="mt-3 flex flex-col gap-2" data-testid="blob-preview-list">
		{#if heading}
			<h4 class="text-micro font-semibold tracking-eyebrow text-muted">{heading}</h4>
		{/if}
		<ul class="flex flex-col gap-1.5">
			{#each blobs as blob (blob.$runtaraBlob)}
				{@const inlineOk =
					!isActiveMimeType(blob.contentType) && isInlinePreviewableMime(blob.contentType)}
				{@const busy = loadingId === blob.$runtaraBlob}
				{@const isSelected = selectedBlobId === blob.$runtaraBlob}
				<li
					class="flex flex-wrap items-center justify-between gap-2 rounded-control border border-hairline bg-tint px-3 py-2 text-support"
					data-testid="blob-preview-item"
					data-selected={isSelected ? 'true' : undefined}
				>
					<div class="min-w-0 flex-1">
						<div class="truncate font-medium text-ink">
							{blob.filename || blob.$runtaraBlob}
						</div>
						<div class="mono text-2xs text-muted">
							{blob.contentType} · {formatBytes(blob.sizeBytes)} · {blob.$runtaraBlob}
						</div>
					</div>
					<div class="flex items-center gap-1.5">
						{#if inlineOk}
							<Button
								type="button"
								variant="secondary"
								disabled={busy}
								onclick={() => void openBlob(blob, true)}
								testid="blob-preview-btn"
							>
								{busy ? 'Opening…' : 'Preview'}
							</Button>
						{/if}
						<Button
							type="button"
							variant="text"
							disabled={busy}
							onclick={() => void openBlob(blob, false)}
							testid="blob-open-tab-btn"
						>
							{isActiveMimeType(blob.contentType) ? 'Download' : 'Open tab'}
						</Button>
					</div>
				</li>
			{/each}
		</ul>
		{#if previewError}
			<p class="text-meta text-failed-text" role="alert" data-testid="blob-preview-error">
				{previewError}
			</p>
		{/if}
	</div>
	{#if activePreview}
		<Dialog
			open={true}
			title={activePreview.blob.filename || activePreview.blob.$runtaraBlob || 'File preview'}
			width={760}
			onclose={() => (activePreview = null)}
		>
			<div class="mt-3 flex flex-col gap-3" data-testid="blob-preview-dialog">
				<div class="flex flex-wrap items-center justify-between gap-2 text-meta text-muted">
					<span class="mono">
						{activePreview.info.contentType} · {formatBytes(activePreview.blob.sizeBytes)}
					</span>
					<a
						class="link"
						href={activePreview.url}
						target="_blank"
						rel="noopener noreferrer"
						data-testid="blob-preview-external-link"
					>
						Open in new tab
					</a>
				</div>
				<!-- Sandboxed iframe on RUNTARA_BLOB_PREVIEW_ORIGIN (never inline HTML or data: URI) -->
				<iframe
					title={activePreview.blob.filename || activePreview.blob.$runtaraBlob}
					src={activePreview.url}
					sandbox=""
					referrerpolicy="no-referrer"
					class="h-120 w-full rounded-control border border-hairline bg-white"
					data-testid="blob-preview-iframe"
				></iframe>
			</div>
		</Dialog>
	{/if}
{/if}
