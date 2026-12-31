<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type {
		DryRunBlobFixture,
		DryRunPrepareResponse,
		DryRunResponse,
		DryRunUnmockedMode
	} from '#lib/api/types.js';
	import { collectBlobRefs, formatBytes } from '#lib/domain/blob-ref.js';
	import { duration } from '#lib/domain/format.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import BlobPreviewList from './BlobPreviewList.svelte';

	interface FixtureRow {
		id: string;
		blobId: string;
		filename: string;
		contentType: string;
		contentText: string;
		contentBase64: string;
		sizeBytes: number;
	}

	let {
		open = $bindable(false),
		workflowId = null,
		version = null,
		source = null,
		initialData = {}
	}: {
		open: boolean;
		workflowId?: string | null;
		version?: number | null;
		source?: string | null;
		initialData?: unknown;
	} = $props();

	// One row per step that calls out (SYN-978): its prepared example answer, which the dry run
	// gives the step instead of calling the app. Unticked, the step is left to "Unmocked effects".
	interface MockRow {
		key: string;
		kind: string;
		capability: string | null;
		use: boolean;
		answer: string;
	}

	let dataJson = $state('{}');
	let clockInput = $state('');
	let variablesJson = $state('');
	let stateJson = $state('');
	let timeoutSecsInput = $state<string | number>('');
	let mockRows = $state<MockRow[]>([]);
	let prepared = $state(false);
	let unmocked = $state<DryRunUnmockedMode>('synthesize');
	let fixtures = $state<FixtureRow[]>([]);
	let preparing = $state(false);
	let running = $state(false);
	let error = $state<string | null>(null);
	let result = $state<DryRunResponse | null>(null);

	let lastOpen = false;
	$effect(() => {
		if (open && !lastOpen) {
			dataJson = JSON.stringify(initialData ?? {}, null, 2);
			clockInput = '';
			variablesJson = '';
			stateJson = '';
			timeoutSecsInput = '';
			mockRows = [];
			prepared = false;
			fixtures = [];
			error = null;
			result = null;
		}
		lastOpen = open;
	});

	function addFixture() {
		const idx = fixtures.length;
		const padded = String(idx).padStart(32, '0');
		fixtures = [
			...fixtures,
			{
				id: `fix_${Date.now()}_${idx}`,
				blobId: `blob_${padded}`,
				filename: `sample-${idx + 1}.pdf`,
				contentType: 'application/pdf',
				contentText: '',
				contentBase64: '',
				sizeBytes: 0
			}
		];
	}

	function removeFixture(id: string) {
		fixtures = fixtures.filter((f) => f.id !== id);
	}

	async function loadFixtureFile(rowId: string, e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		if (!file) return;
		try {
			const buf = await file.arrayBuffer();
			const bytes = new Uint8Array(buf);
			let binary = '';
			for (let i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i]);
			const b64 = btoa(binary);
			const isText = file.type.startsWith('text/') || file.type === 'application/json';
			const text = isText ? await file.text() : '';
			fixtures = fixtures.map((row) =>
				row.id === rowId
					? {
							...row,
							filename: file.name || row.filename,
							contentType: file.type || 'application/octet-stream',
							contentText: text,
							contentBase64: b64,
							sizeBytes: file.size
						}
					: row
			);
		} finally {
			input.value = '';
		}
	}

	function insertFixtureIntoData(row: FixtureRow) {
		let parsed: Record<string, unknown> = {};
		try {
			const cur: unknown = JSON.parse(dataJson || '{}');
			if (cur && typeof cur === 'object' && !Array.isArray(cur)) {
				parsed = cur as Record<string, unknown>;
			}
		} catch {
			// Fall back to empty object if JSON is currently invalid.
		}
		const sizeBytes =
			row.sizeBytes > 0
				? row.sizeBytes
				: row.contentText
					? new TextEncoder().encode(row.contentText).length
					: 0;
		const key = row.filename.replace(/\.[^.]+$/, '').replace(/[^a-zA-Z0-9_]/g, '_') || 'document';
		parsed[key] = {
			$runtaraBlob: row.blobId.trim(),
			filename: row.filename || null,
			contentType: row.contentType || 'application/octet-stream',
			sizeBytes
		};
		dataJson = JSON.stringify(parsed, null, 2);
	}

	/** The steps that call out, each with its prepared answer; mocked steps the plan does not list last. */
	function mockRowsOf(
		effects: NonNullable<DryRunPrepareResponse['effects']>,
		mocks: Record<string, unknown>
	): MockRow[] {
		const rows: MockRow[] = effects.map((e) => ({
			key: e.key,
			kind: e.kind,
			capability: e.capability ?? null,
			use: e.key in mocks,
			answer: e.key in mocks ? JSON.stringify(mocks[e.key], null, 2) : ''
		}));
		for (const [key, value] of Object.entries(mocks)) {
			if (rows.some((r) => r.key === key)) continue;
			rows.push({
				key,
				kind: '',
				capability: null,
				use: true,
				answer: JSON.stringify(value, null, 2)
			});
		}
		return rows;
	}

	/** Words for a step's kind of call: `http/http-request` reads "http-request · http". */
	function callWords(row: MockRow): string {
		const what = row.capability ?? row.kind;
		if (!what) return '';
		const [ns, name] = what.includes('/') ? what.split('/', 2) : [null, what];
		return (ns ? `${name} · ${ns}` : name).replace(/[-_]/g, ' ');
	}

	async function handlePrepare() {
		if (preparing) return;
		preparing = true;
		error = null;
		try {
			const prep = await core.dryRunPrepare({
				workflowId: source ? null : workflowId,
				version: source ? null : version,
				source: source || null
			});
			mockRows = mockRowsOf(prep.effects ?? [], prep.mocks ?? {});
			prepared = true;
		} catch (err) {
			error = err instanceof ApiRequestError ? err.message : 'Could not prepare dry-run mocks.';
		} finally {
			preparing = false;
		}
	}

	async function handleRun(e: SubmitEvent) {
		e.preventDefault();
		if (running) return;
		error = null;
		result = null;

		let parsedData: unknown;
		let parsedMocks: Record<string, unknown>;
		let parsedClock: number | undefined;
		let parsedVariables: Record<string, unknown> | undefined;
		let parsedState: Record<string, unknown> | undefined;
		let parsedTimeout: number | undefined;
		try {
			parsedData = JSON.parse(dataJson || '{}');
		} catch {
			error = 'Input data must be valid JSON.';
			return;
		}
		if (clockInput.trim()) {
			const raw = clockInput.trim();
			if (/^\d+$/.test(raw)) {
				const n = Number(raw);
				if (!Number.isFinite(n)) {
					error = 'Clock must be a valid epoch millisecond timestamp or ISO date-time.';
					return;
				}
				parsedClock = n;
			} else {
				const ts = Date.parse(raw);
				if (Number.isNaN(ts)) {
					error = 'Clock must be a valid epoch millisecond timestamp or ISO date-time.';
					return;
				}
				parsedClock = ts;
			}
		}
		if (variablesJson.trim()) {
			try {
				const v: unknown = JSON.parse(variablesJson);
				if (!v || typeof v !== 'object' || Array.isArray(v)) {
					error = 'Variables must be a JSON object.';
					return;
				}
				parsedVariables = v as Record<string, unknown>;
			} catch {
				error = 'Variables must be valid JSON.';
				return;
			}
		}
		if (stateJson.trim()) {
			try {
				const s: unknown = JSON.parse(stateJson);
				if (!s || typeof s !== 'object' || Array.isArray(s)) {
					error = 'Initial state must be a JSON object.';
					return;
				}
				parsedState = s as Record<string, unknown>;
			} catch {
				error = 'Initial state must be valid JSON.';
				return;
			}
		}
		const timeoutRaw = String(timeoutSecsInput ?? '').trim();
		if (timeoutRaw) {
			const t = Number(timeoutRaw);
			if (!Number.isInteger(t) || t <= 0) {
				error = 'Timeout must be a positive whole number of seconds.';
				return;
			}
			parsedTimeout = t;
		}
		parsedMocks = {};
		for (const row of mockRows) {
			if (!row.use) continue;
			try {
				parsedMocks[row.key] = JSON.parse(row.answer.trim() || 'null');
			} catch {
				error = `The answer for ${row.key} must be valid JSON.`;
				return;
			}
		}

		const blobFixtures: Record<string, DryRunBlobFixture> = {};
		for (const row of fixtures) {
			const key = row.blobId.trim();
			if (!key) continue;
			const computedSize =
				row.sizeBytes > 0
					? row.sizeBytes
					: row.contentText
						? new TextEncoder().encode(row.contentText).length
						: 0;
			blobFixtures[key] = {
				filename: row.filename.trim() || null,
				contentType: row.contentType.trim() || 'application/octet-stream',
				sizeBytes: computedSize,
				contentText: row.contentText || null,
				contentBase64: row.contentBase64 || null
			};
		}

		running = true;
		try {
			result = await core.dryRunWorkflow({
				workflowId: source ? null : workflowId,
				version: source ? null : version,
				source: source || null,
				data: parsedData,
				mocks: parsedMocks,
				unmocked,
				...(parsedClock !== undefined ? { clock: parsedClock } : {}),
				...(parsedVariables !== undefined ? { variables: parsedVariables } : {}),
				...(parsedState !== undefined ? { state: parsedState } : {}),
				...(parsedTimeout !== undefined ? { timeoutSecs: parsedTimeout } : {}),
				...(Object.keys(blobFixtures).length > 0 ? { blobFixtures } : {})
			});
		} catch (err) {
			error = err instanceof ApiRequestError ? err.message : 'Dry run failed.';
		} finally {
			running = false;
		}
	}

	function formatClock(ms: number): string {
		if (!Number.isFinite(ms)) return String(ms);
		const d = new Date(ms);
		return Number.isNaN(d.getTime()) ? String(ms) : d.toISOString();
	}

	function errorLocation(err: NonNullable<DryRunResponse['error']>): string {
		const parts: string[] = [];
		if (err.stepId) parts.push(`step ${err.stepId}`);
		if (err.line != null && err.col != null) parts.push(`line ${err.line}:${err.col}`);
		else if (err.line != null) parts.push(`line ${err.line}`);
		else if (err.col != null) parts.push(`col ${err.col}`);
		return parts.join(' · ');
	}

	const outputBlobs = $derived(
		result && result.output !== undefined && result.output !== null
			? collectBlobRefs(result.output)
			: []
	);
	const warnings = $derived(result?.warnings ?? []);
	const trace = $derived(result?.trace ?? []);
</script>

<Dialog bind:open title="Dry run" width={680}>
	<form class="mt-4 space-y-4" onsubmit={handleRun} novalidate data-testid="dry-run-dialog">
		<div class="flex flex-wrap items-center justify-between gap-2">
			<label class="flex items-center gap-2 text-support">
				<span class="font-medium text-ink">Unmocked effects</span>
				<select
					bind:value={unmocked}
					class="h-8 rounded-control border border-hairline bg-white px-2 text-support"
					data-testid="dry-run-unmocked"
				>
					<option value="error">Fail on unmocked</option>
					<option value="synthesize">Synthesize example outputs</option>
					<option value="real">Run read-only effects for real</option>
				</select>
			</label>
			<Button
				type="button"
				variant="secondary"
				disabled={preparing || running}
				onclick={() => void handlePrepare()}
				testid="dry-run-prepare-btn"
			>
				{preparing ? 'Preparing…' : 'Prepare mocks'}
			</Button>
		</div>

		<label class="flex flex-col gap-1 text-support">
			<span class="font-medium text-ink">Input data (JSON)</span>
			<textarea
				rows={5}
				bind:value={dataJson}
				class="rounded-control border border-hairline bg-white p-2 mono text-meta text-ink"
				data-testid="dry-run-data"></textarea>
		</label>

		<section class="rounded-container border border-hairline p-3" data-testid="dry-run-mocks">
			<div class="text-micro font-semibold tracking-eyebrow text-muted">STEPS THAT CALL APPS</div>
			{#if !prepared}
				<p class="mt-1 text-meta text-secondary">
					Prepare mocks to list the steps that call an app, each with an example answer to use
					instead of calling it.
				</p>
			{:else if mockRows.length === 0}
				<p class="mt-1 text-meta text-secondary" data-testid="dry-run-mocks-none">
					No step calls an app: nothing needs a mock.
				</p>
			{:else}
				<ul class="mt-2 flex flex-col gap-2.5">
					{#each mockRows as row (row.key)}
						<li
							class="rounded-control border border-hairline bg-tint p-2.5"
							data-testid="dry-run-mock-row"
						>
							<label class="flex items-center gap-2 text-support">
								<input type="checkbox" bind:checked={row.use} data-testid="dry-run-mock-use" />
								<span class="mono font-medium text-ink">{row.key}</span>
								{#if callWords(row)}<span class="text-meta text-muted">{callWords(row)}</span>{/if}
							</label>
							{#if row.use}
								<textarea
									rows={3}
									bind:value={row.answer}
									aria-label="Answer for {row.key}"
									class="mt-2 w-full rounded-control border border-hairline bg-white p-2 mono text-meta text-ink"
									data-testid="dry-run-mock-answer"></textarea>
							{:else}
								<p class="mt-1 text-meta text-muted">
									Not mocked: handled as “Unmocked effects” says.
								</p>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<div class="rounded-container border border-hairline p-3" data-testid="dry-run-blob-fixtures">
			<div class="flex items-center justify-between gap-2">
				<div>
					<div class="text-micro font-semibold tracking-eyebrow text-muted">BLOB FIXTURES</div>
					<p class="mt-0.5 text-meta text-secondary">
						In-memory mock files served read-only during this dry run (never written to storage).
					</p>
				</div>
				<Button type="button" variant="secondary" onclick={addFixture} testid="dry-run-add-fixture">
					Add fixture
				</Button>
			</div>

			{#if fixtures.length > 0}
				<div class="mt-3 flex flex-col gap-2.5">
					{#each fixtures as row (row.id)}
						<div
							class="rounded-control border border-hairline bg-tint p-2.5 text-support"
							data-testid="dry-run-fixture-row"
						>
							<div class="grid grid-cols-1 gap-2 sm:grid-cols-3">
								<input
									type="text"
									bind:value={row.blobId}
									aria-label="Blob ID"
									placeholder="blob_00000000000000000000000000000000"
									class="h-8 rounded-control border border-hairline bg-white px-2 mono text-meta"
									data-testid="dry-run-fixture-blob-id"
								/>
								<input
									type="text"
									bind:value={row.filename}
									aria-label="Filename"
									placeholder="invoice.pdf"
									class="h-8 rounded-control border border-hairline bg-white px-2 text-meta"
									data-testid="dry-run-fixture-filename"
								/>
								<input
									type="text"
									bind:value={row.contentType}
									aria-label="Content type"
									placeholder="application/pdf"
									class="h-8 rounded-control border border-hairline bg-white px-2 mono text-meta"
									data-testid="dry-run-fixture-content-type"
								/>
							</div>
							<div class="mt-2 flex flex-wrap items-center gap-2">
								<input
									type="text"
									bind:value={row.contentText}
									aria-label="Fixture sample text"
									placeholder="Optional UTF-8 text fixture for text, JSON, or CSV files"
									class="h-8 min-w-0 flex-1 rounded-control border border-hairline bg-white px-2 text-meta"
									data-testid="dry-run-fixture-text"
								/>
								<label
									class="inline-flex h-8 cursor-pointer items-center rounded-control border border-hairline bg-white px-2.5 text-meta font-medium text-ink hover:bg-tint"
								>
									Load file
									<input
										type="file"
										class="sr-only"
										onchange={(e) => void loadFixtureFile(row.id, e)}
										data-testid="dry-run-fixture-file"
									/>
								</label>
								<Button
									type="button"
									variant="secondary"
									onclick={() => insertFixtureIntoData(row)}
									testid="dry-run-fixture-insert"
								>
									Insert into data
								</Button>
								<Button
									type="button"
									variant="text"
									onclick={() => removeFixture(row.id)}
									testid="dry-run-fixture-remove"
								>
									Remove
								</Button>
							</div>
							{#if row.sizeBytes > 0}
								<p class="mt-1 mono text-2xs text-muted">
									Loaded {formatBytes(row.sizeBytes)}
								</p>
							{/if}
						</div>
					{/each}
				</div>
			{/if}
		</div>

		<details class="rounded-container border border-hairline p-3" data-testid="dry-run-advanced">
			<summary class="cursor-pointer text-micro font-semibold tracking-eyebrow text-muted">
				ADVANCED OPTIONS
			</summary>
			<div class="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2">
				<label class="flex flex-col gap-1 text-support">
					<span class="font-medium text-ink">Clock (epoch ms or ISO date-time)</span>
					<input
						type="text"
						bind:value={clockInput}
						placeholder="e.g. 2026-12-01T12:00:00Z"
						class="h-8 rounded-control border border-hairline bg-white px-2 mono text-meta text-ink"
						data-testid="dry-run-clock-input"
					/>
				</label>
				<label class="flex flex-col gap-1 text-support">
					<span class="font-medium text-ink">Timeout (seconds)</span>
					<input
						type="number"
						min="1"
						step="1"
						bind:value={timeoutSecsInput}
						placeholder="e.g. 30"
						class="h-8 rounded-control border border-hairline bg-white px-2 mono text-meta text-ink"
						data-testid="dry-run-timeout"
					/>
				</label>
				<label class="flex flex-col gap-1 text-support">
					<span class="font-medium text-ink">Variables (JSON)</span>
					<textarea
						rows={2}
						bind:value={variablesJson}
						placeholder={'{}'}
						class="rounded-control border border-hairline bg-white p-2 mono text-meta text-ink"
						data-testid="dry-run-variables"></textarea>
				</label>
				<label class="flex flex-col gap-1 text-support">
					<span class="font-medium text-ink">Initial state (JSON)</span>
					<textarea
						rows={2}
						bind:value={stateJson}
						placeholder={'{}'}
						class="rounded-control border border-hairline bg-white p-2 mono text-meta text-ink"
						data-testid="dry-run-state"></textarea>
				</label>
			</div>
		</details>

		{#if error}
			<p class="text-support text-failed-text" role="alert" data-testid="dry-run-error">{error}</p>
		{/if}

		{#if result}
			<div
				class="rounded-container border border-hairline bg-tint p-3 text-support"
				data-testid="dry-run-result"
			>
				<div class="flex flex-wrap items-center justify-between gap-2">
					<span class="font-semibold text-ink" data-testid="dry-run-status">
						Status: {result.status}
					</span>
					<div class="flex flex-wrap items-center gap-2 mono text-2xs text-muted">
						{#if result.clock !== undefined && result.clock !== null}
							<span data-testid="dry-run-clock">clock {formatClock(result.clock)}</span>
						{/if}
						{#if result.compileMs !== undefined && result.execMs !== undefined}
							<span>
								compiled in {duration(result.compileMs)} · ran in {duration(result.execMs)}
							</span>
						{/if}
					</div>
				</div>
				{#if warnings.length > 0}
					<div class="mt-2" data-testid="dry-run-warnings">
						<div class="text-micro font-semibold tracking-eyebrow text-muted">
							WARNINGS ({warnings.length})
						</div>
						<ul class="mt-1 space-y-0.5 text-meta text-secondary">
							{#each warnings as warning, i (`${i}-${warning}`)}
								<li>{warning}</li>
							{/each}
						</ul>
					</div>
				{/if}
				{#if result.error}
					{@const loc = errorLocation(result.error)}
					<div class="mt-2 mono text-meta text-failed-text" data-testid="dry-run-result-error">
						<p>
							{result.error.code ? `${result.error.code}: ` : ''}{result.error.message ?? ''}
						</p>
						{#if loc}
							<p class="mt-0.5 text-2xs text-muted">{loc}</p>
						{/if}
					</div>
				{/if}
				{#if result.output !== undefined && result.output !== null}
					<pre
						class="mt-2 max-h-40 overflow-auto rounded-control bg-white p-2 mono text-meta text-ink">{JSON.stringify(
							result.output,
							null,
							2
						)}</pre>
					<BlobPreviewList blobs={outputBlobs} heading="OUTPUT ATTACHMENTS" />
				{/if}
				{#if trace.length > 0}
					<div class="mt-2 text-micro font-semibold tracking-eyebrow text-muted">
						TRACE ({trace.length})
					</div>
					<ul class="mt-1 max-h-48 space-y-1.5 overflow-auto mono text-2xs text-secondary">
						{#each trace as entry, i (`${entry.key}-${i}`)}
							<li data-testid="dry-run-trace-row">
								<div>
									<span class="font-semibold text-ink">{entry.key}</span> ({entry.kind} · {entry.mocked}{#if entry.iteration !== undefined && entry.iteration !== null}
										· iter {entry.iteration}{/if}{#if entry.line !== undefined && entry.line !== null}
										· line {entry.line}{/if})
								</div>
								{#if entry.inputCheck?.length}
									<div class="mt-0.5 text-waiting-text" data-testid="dry-run-trace-input-check">
										input check: {entry.inputCheck.join('; ')}
									</div>
								{/if}
								{#if entry.outputCheck?.length}
									<div class="mt-0.5 text-waiting-text" data-testid="dry-run-trace-output-check">
										output check: {entry.outputCheck.join('; ')}
									</div>
								{/if}
							</li>
						{/each}
					</ul>
				{/if}
			</div>
		{/if}

		<div class="flex items-center justify-end gap-2 pt-2">
			<Button type="button" variant="secondary" onclick={() => (open = false)}>Close</Button>
			<Button type="submit" variant="primary" disabled={running} testid="dry-run-submit-btn">
				{running ? 'Running…' : 'Run dry run'}
			</Button>
		</div>
	</form>
</Dialog>
