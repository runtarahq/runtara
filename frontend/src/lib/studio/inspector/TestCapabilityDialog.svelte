<script lang="ts">
	import { untrack } from 'svelte';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { ConnectionSummary, RunPermissions, TestAgentResponse } from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import BlobPreviewList from '#lib/blobs/BlobPreviewList.svelte';
	import BlobUploadField from '#lib/blobs/BlobUploadField.svelte';
	import { collectBlobRefs, isBlobRef } from '#lib/domain/blob-ref.js';
	import { duration } from '#lib/domain/format.js';
	import { isNarrowedPermissions } from '#lib/domain/run-permissions.js';
	import RunPermissionsEditor from '#lib/run/RunPermissionsEditor.svelte';
	import { loadCapabilities } from '#lib/studio/catalog.js';
	import type { WasmCapabilityField, WasmCapabilityInfo } from '#lib/studio/types.js';
	import { getCapabilitySchemaFromWasm } from '#lib/studio/wasm.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import Status from '#lib/ui/Status.svelte';

	let {
		open = $bindable(false),
		agentId,
		capabilityId,
		connectionId = null,
		initialInputs = {},
		title = null,
		onclose
	}: {
		open: boolean;
		agentId: string;
		capabilityId: string;
		connectionId?: string | null;
		initialInputs?: Record<string, unknown>;
		title?: string | null;
		onclose?: () => void;
	} = $props();

	let loadingSchema = $state(false);
	let capability = $state.raw<WasmCapabilityInfo | null>(null);
	let connections = $state<ConnectionSummary[]>([]);
	let selectedConnectionId = $state('');
	let fieldValues = $state<Record<string, unknown>>({});
	let rawJsonMode = $state(false);
	let rawJsonText = $state('{}');
	let permissions = $state<RunPermissions | null>(null);
	let running = $state(false);
	let error = $state<string | null>(null);
	let result = $state<TestAgentResponse | null>(null);

	function isJsonField(field: WasmCapabilityField): boolean {
		return field.type === 'object' || field.type === 'array';
	}

	function isBooleanField(field: WasmCapabilityField): boolean {
		return field.type === 'boolean';
	}

	function isFileField(field: WasmCapabilityField): boolean {
		return field.type === 'file' || field.format === 'blob' || field.format === 'blob_ref';
	}

	function isLongTextField(field: WasmCapabilityField): boolean {
		return (
			field.type === 'string' &&
			(field.format === 'textarea' ||
				field.format === 'markdown' ||
				/prompt|instructions|body|text|message|content|query/i.test(field.name))
		);
	}

	function seedDraftValue(field: WasmCapabilityField, initial: unknown): unknown {
		const candidate = initial !== undefined ? initial : field.default;
		if (isFileField(field)) return isBlobRef(candidate) ? candidate : null;
		if (isJsonField(field)) {
			if (candidate === undefined || candidate === null) return '';
			return typeof candidate === 'string' ? candidate : JSON.stringify(candidate, null, 2);
		}
		if (isBooleanField(field)) {
			if (candidate === true || candidate === 'true') return 'true';
			if (candidate === false || candidate === 'false') return 'false';
			return '';
		}
		if (candidate === undefined || candidate === null) return '';
		return typeof candidate === 'string' ? candidate : JSON.stringify(candidate);
	}

	function buildSeededValues(
		cap: WasmCapabilityInfo | null,
		initial: Record<string, unknown>
	): Record<string, unknown> {
		const next: Record<string, unknown> = {};
		if (cap) {
			for (const f of cap.inputs) {
				next[f.name] = seedDraftValue(f, initial[f.name]);
			}
		}
		for (const [k, v] of Object.entries(initial)) {
			if (!(k in next)) {
				next[k] = typeof v === 'object' && v !== null ? JSON.stringify(v, null, 2) : (v ?? '');
			}
		}
		return next;
	}

	let loadSeq = 0;
	let lastOpenKey = '';

	$effect(() => {
		if (!open) {
			lastOpenKey = '';
			return;
		}
		const key = `${agentId}::${capabilityId}::${connectionId ?? ''}`;
		if (key === lastOpenKey) return;
		lastOpenKey = key;

		const seq = ++loadSeq;
		const initConn = untrack(() => connectionId) ?? '';
		const initInputs = untrack(() => initialInputs) ?? {};
		selectedConnectionId = initConn;
		fieldValues = { ...initInputs };
		rawJsonText = JSON.stringify(initInputs, null, 2);
		rawJsonMode = false;
		permissions = null;
		error = null;
		result = null;
		loadingSchema = true;

		const topId = (() => {
			try {
				return spaceTree().top.id;
			} catch {
				return undefined;
			}
		})();

		void Promise.all([
			loadCapabilities([{ agentId, capabilityId }])
				.then(() => getCapabilitySchemaFromWasm(agentId, capabilityId))
				.catch(() => null),
			core.connections({ spaceId: topId, deep: true, size: 200 }).catch(() => null)
		]).then(([cap, conns]) => {
			if (seq !== loadSeq) return;
			capability = cap;
			connections = conns?.data.content ?? [];
			fieldValues = buildSeededValues(cap, initInputs);
			if (!cap && Object.keys(initInputs).length > 0) {
				rawJsonText = JSON.stringify(initInputs, null, 2);
			}
			loadingSchema = false;
		});
	});

	function asInputString(v: unknown): string {
		if (v === null || v === undefined) return '';
		if (typeof v === 'string') return v;
		if (typeof v === 'number' || typeof v === 'boolean') return String(v);
		return JSON.stringify(v);
	}

	function buildPayloadInput():
		{ ok: true; input: Record<string, unknown> } | { ok: false; err: string } {
		if (rawJsonMode || !capability) {
			try {
				const parsed: unknown = JSON.parse(rawJsonText.trim() || '{}');
				if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
					return { ok: false, err: 'Input JSON must be an object.' };
				}
				return { ok: true, input: parsed as Record<string, unknown> };
			} catch {
				return { ok: false, err: 'Input JSON must be valid JSON.' };
			}
		}

		const out: Record<string, unknown> = {};
		for (const f of capability.inputs) {
			const val = fieldValues[f.name];
			if (isFileField(f)) {
				if (isBlobRef(val)) out[f.name] = val;
				else if (f.required) return { ok: false, err: `${f.displayName || f.name} is required.` };
				continue;
			}
			if (isBooleanField(f)) {
				if (val === 'true') out[f.name] = true;
				else if (val === 'false') out[f.name] = false;
				else if (f.required) return { ok: false, err: `${f.displayName || f.name} is required.` };
				continue;
			}
			const str = asInputString(val).trim();
			if (!str) {
				if (f.required) return { ok: false, err: `${f.displayName || f.name} is required.` };
				continue;
			}
			if (isJsonField(f)) {
				try {
					out[f.name] = JSON.parse(str);
				} catch {
					return { ok: false, err: `${f.displayName || f.name} must be valid JSON.` };
				}
			} else if (f.type === 'number' || f.type === 'integer') {
				const num = Number(str);
				if (!Number.isFinite(num)) {
					return { ok: false, err: `${f.displayName || f.name} must be a valid number.` };
				}
				out[f.name] = f.type === 'integer' ? Math.trunc(num) : num;
			} else {
				out[f.name] = typeof val === 'string' ? val : str;
			}
		}
		return { ok: true, input: out };
	}

	async function runTest(e: SubmitEvent) {
		e.preventDefault();
		if (running) return;
		error = null;
		result = null;
		const built = buildPayloadInput();
		if (!built.ok) {
			error = built.err;
			return;
		}
		running = true;
		try {
			const narrowed = permissions && isNarrowedPermissions(permissions) ? permissions : null;
			result = await core.testCapability(agentId, capabilityId, {
				connectionId: selectedConnectionId || null,
				input: built.input,
				...(narrowed ? { permissions: narrowed } : {})
			});
		} catch (err) {
			if (
				err instanceof ApiRequestError &&
				err.status === 404 &&
				/not enabled/i.test(err.message)
			) {
				error =
					'Capability testing is disabled on this server. Set ENABLE_OPERATOR_TESTING=true to run tests here.';
			} else {
				error = err instanceof ApiRequestError ? err.message : 'Could not run capability test.';
			}
		} finally {
			running = false;
		}
	}

	function toggleJsonMode() {
		if (!rawJsonMode) {
			const built = buildPayloadInput();
			if (built.ok) rawJsonText = JSON.stringify(built.input, null, 2);
		} else if (capability) {
			try {
				const parsed = JSON.parse(rawJsonText.trim() || '{}') as Record<string, unknown>;
				if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
					fieldValues = buildSeededValues(capability, parsed);
				}
			} catch {
				// Keep existing fieldValues if JSON is invalid when toggling back.
			}
		}
		rawJsonMode = !rawJsonMode;
	}

	const dialogTitle = $derived(title || `Test ${capability?.displayName || capabilityId}`);
	const outputBlobs = $derived(result?.output !== undefined ? collectBlobRefs(result.output) : []);
	const aiText = $derived.by(() => {
		if (agentId !== 'ai-tools' || !result?.output || typeof result.output !== 'object') return null;
		const rec = result.output as Record<string, unknown>;
		const txt = rec.text ?? rec.response ?? rec.content;
		return typeof txt === 'string' && txt.trim() ? txt : null;
	});
</script>

<Dialog bind:open title={dialogTitle} width={640} {onclose}>
	<form
		class="mt-4 flex flex-col gap-4"
		onsubmit={runTest}
		novalidate
		data-testid="test-capability-dialog"
	>
		<div class="flex flex-wrap items-center justify-between gap-2 text-meta text-muted">
			<span class="mono">{agentId}/{capabilityId}</span>
			{#if capability}
				<button
					type="button"
					class="link"
					onclick={toggleJsonMode}
					data-testid="test-capability-mode-toggle"
				>
					{rawJsonMode ? 'Form inputs' : 'Raw JSON'}
				</button>
			{/if}
		</div>

		{#if connections.length > 0 || selectedConnectionId}
			<label class="flex flex-col gap-1 text-support">
				<span class="font-medium text-ink">
					Connection <span class="font-normal text-muted">· optional</span>
				</span>
				<select
					bind:value={selectedConnectionId}
					disabled={running}
					class="h-9 w-full rounded-control border border-hairline bg-white px-3 text-support text-ink"
					data-testid="test-capability-connection"
				>
					<option value="">None</option>
					{#if selectedConnectionId && !connections.some((c) => c.id === selectedConnectionId)}
						<option value={selectedConnectionId}>{selectedConnectionId}</option>
					{/if}
					{#each connections as c (c.id)}
						<option value={c.id}>{c.title} · {c.app}</option>
					{/each}
				</select>
			</label>
		{/if}

		{#if loadingSchema}
			<p class="text-support text-muted" data-testid="test-capability-loading">
				Loading input schema…
			</p>
		{:else if rawJsonMode || !capability}
			<label class="flex flex-col gap-1 text-support">
				<span class="font-medium text-ink">Input (JSON)</span>
				<textarea
					rows={7}
					spellcheck="false"
					disabled={running}
					bind:value={rawJsonText}
					class="w-full rounded-control border border-hairline bg-white p-2.5 mono text-meta text-ink focus:border-border-focus"
					data-testid="test-capability-json"></textarea>
			</label>
		{:else if capability.inputs.length === 0}
			<p class="rounded-control bg-tint px-3 py-2 text-support text-secondary">
				This action takes no inputs.
			</p>
		{:else}
			<div class="flex flex-col gap-3">
				{#each capability.inputs as field (field.name)}
					{@const label = field.displayName || field.name}
					{@const hint = field.summary?.trim() || field.description?.trim() || ''}
					<div class="flex flex-col gap-1">
						<label for="test-cap-{field.name}" class="text-support font-medium text-ink">
							{label}
							{#if !field.required}<span class="font-normal text-muted"> · optional</span>{/if}
						</label>
						{#if isFileField(field)}
							<BlobUploadField
								id="test-cap-{field.name}"
								bind:value={fieldValues[field.name]}
								disabled={running}
								required={field.required}
							/>
						{:else if isBooleanField(field)}
							<select
								id="test-cap-{field.name}"
								disabled={running}
								value={asInputString(fieldValues[field.name])}
								onchange={(e) => {
									fieldValues = { ...fieldValues, [field.name]: e.currentTarget.value };
								}}
								class="h-9 w-full rounded-control border border-hairline bg-white px-3 text-support"
								data-testid="test-cap-input-{field.name}"
							>
								<option value="">Use default</option>
								<option value="true">True</option>
								<option value="false">False</option>
							</select>
						{:else if field.enum?.length}
							<select
								id="test-cap-{field.name}"
								disabled={running}
								value={asInputString(fieldValues[field.name])}
								onchange={(e) => {
									fieldValues = { ...fieldValues, [field.name]: e.currentTarget.value };
								}}
								class="h-9 w-full rounded-control border border-hairline bg-white px-3 text-support"
								data-testid="test-cap-input-{field.name}"
							>
								<option value="">Select…</option>
								{#each field.enum as opt (opt)}
									<option value={opt}>{opt}</option>
								{/each}
							</select>
						{:else if isJsonField(field)}
							<textarea
								id="test-cap-{field.name}"
								rows={3}
								spellcheck="false"
								disabled={running}
								placeholder={field.type === 'array' ? '[]' : '{}'}
								value={asInputString(fieldValues[field.name])}
								oninput={(e) => {
									fieldValues = { ...fieldValues, [field.name]: e.currentTarget.value };
								}}
								class="w-full rounded-control border border-hairline bg-white p-2.5 mono text-meta text-ink focus:border-border-focus"
								data-testid="test-cap-input-{field.name}"></textarea>
						{:else if isLongTextField(field)}
							<textarea
								id="test-cap-{field.name}"
								rows={3}
								disabled={running}
								placeholder={asInputString(field.example)}
								value={asInputString(fieldValues[field.name])}
								oninput={(e) => {
									fieldValues = { ...fieldValues, [field.name]: e.currentTarget.value };
								}}
								class="w-full rounded-control border border-hairline bg-white p-2.5 text-support text-ink focus:border-border-focus"
								data-testid="test-cap-input-{field.name}"></textarea>
						{:else}
							<input
								id="test-cap-{field.name}"
								type={field.type === 'number' || field.type === 'integer' ? 'number' : 'text'}
								step={field.type === 'integer' ? '1' : field.type === 'number' ? 'any' : undefined}
								disabled={running}
								placeholder={asInputString(field.example)}
								value={asInputString(fieldValues[field.name])}
								oninput={(e) => {
									fieldValues = { ...fieldValues, [field.name]: e.currentTarget.value };
								}}
								class="h-9 w-full rounded-control border border-hairline bg-white px-3 text-support text-ink focus:border-border-focus"
								data-testid="test-cap-input-{field.name}"
							/>
						{/if}
						{#if hint}
							<p class="text-meta text-muted">{hint}</p>
						{/if}
					</div>
				{/each}
			</div>
		{/if}

		<details
			class="rounded-container border border-hairline p-3"
			data-testid="test-capability-permissions"
		>
			<summary class="cursor-pointer text-support font-medium text-ink">
				Run permissions <span class="font-normal text-muted">· optional</span>
			</summary>
			<div class="mt-3">
				<RunPermissionsEditor bind:value={permissions} disabled={running} />
			</div>
		</details>

		{#if error}
			<p class="text-support text-failed-text" role="alert" data-testid="test-capability-error">
				{error}
			</p>
		{/if}

		{#if result}
			<div
				class="rounded-container border border-hairline bg-white p-4 text-support"
				data-testid="test-capability-result"
			>
				<div class="flex flex-wrap items-center justify-between gap-2">
					<Status
						tone={result.success ? 'ok' : 'failed'}
						text={result.success ? 'Succeeded' : 'Failed'}
						emphasis="medium"
					/>
					<span class="mono text-2xs text-muted">
						{duration(result.executionTimeMs)}{result.engine ? ` · ${result.engine}` : ''}
					</span>
				</div>
				{#if result.error}
					<p
						class="mt-2 rounded-control bg-failed-surface px-3 py-2 mono text-meta text-failed-text"
					>
						{result.error}
					</p>
				{/if}
				{#if aiText}
					<div class="mt-3 rounded-control bg-tint p-3">
						<div class="text-micro font-semibold tracking-eyebrow text-muted">RESPONSE</div>
						<p class="mt-1 text-support whitespace-pre-wrap text-ink">{aiText}</p>
					</div>
				{/if}
				{#if result.output !== undefined}
					<pre
						class="mt-3 max-h-56 overflow-auto rounded-control bg-tint p-3 mono text-meta text-ink"
						data-testid="test-capability-output">{JSON.stringify(result.output, null, 2)}</pre>
					<BlobPreviewList blobs={outputBlobs} heading="OUTPUT ATTACHMENTS" />
				{/if}
			</div>
		{/if}

		<div class="flex justify-end gap-2 border-t border-row pt-3">
			<Button type="button" variant="text" onclick={() => (open = false)}>Close</Button>
			<Button
				type="submit"
				variant="primary"
				disabled={running || loadingSchema}
				testid="test-capability-run"
			>
				{running ? 'Running…' : 'Run test'}
			</Button>
		</div>
	</form>
</Dialog>
