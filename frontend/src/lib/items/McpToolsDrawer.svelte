<script lang="ts">
	import { ApiRequestError, core } from '#lib/api/client.js';
	import TestCapabilityDialog from '#lib/studio/inspector/TestCapabilityDialog.svelte';

	interface RawMcpToolItem {
		name: string;
		description: string;
		inputSchema: unknown;
		accessLabel: string;
		explicitBlocked: boolean;
	}

	interface McpToolItem extends RawMcpToolItem {
		allowed: boolean;
	}

	let {
		connectionId,
		connectionTitle,
		toolScope = [],
		canTest = true,
		canEdit = false,
		oneditscope
	}: {
		connectionId: string;
		connectionTitle: string;
		toolScope?: string[];
		canTest?: boolean;
		canEdit?: boolean;
		oneditscope?: () => void;
	} = $props();

	let loading = $state(false);
	let error = $state<string | null>(null);
	let rawTools = $state.raw<RawMcpToolItem[]>([]);
	let testingTool = $state<McpToolItem | null>(null);
	let testDialogOpen = $state(false);
	let seq = 0;
	let loadedConnectionId = '';

	const tools = $derived.by<McpToolItem[]>(() => {
		const scopeSet = new Set(toolScope);
		return rawTools.map((t) => ({
			...t,
			allowed: !t.explicitBlocked && (scopeSet.size === 0 || scopeSet.has(t.name))
		}));
	});

	function inferAccessLabel(raw: Record<string, unknown>, name: string): string {
		const explicit = raw.access ?? raw.accessType ?? raw.access_type ?? raw.category;
		if (typeof explicit === 'string' && explicit.trim()) {
			const v = explicit.trim();
			return v.charAt(0).toUpperCase() + v.slice(1);
		}
		const annotations =
			raw.annotations && typeof raw.annotations === 'object'
				? (raw.annotations as Record<string, unknown>)
				: null;
		if (annotations?.readOnlyHint === true) return 'Read';
		if (annotations?.destructiveHint === true) return 'Write';

		const lower = name.toLowerCase();
		if (lower.includes('dry_run') || lower.includes('sandbox')) return 'Sandbox';
		if (lower.includes('deploy')) return 'Deploy';
		if (lower.startsWith('execute') || lower.startsWith('run_') || lower.includes('invoke')) {
			return 'Execute';
		}
		if (/^(get|list|read|search|find|fetch|describe|inspect|show)_/.test(lower)) return 'Read';
		if (/^(write|create|update|delete|remove|set|put|post|edit|patch)_/.test(lower)) {
			return 'Write';
		}
		return 'Tool';
	}

	function parseToolsPayload(output: unknown): {
		items: RawMcpToolItem[];
		totalAvailable: number;
	} {
		const rec =
			output && typeof output === 'object' && !Array.isArray(output)
				? (output as Record<string, unknown>)
				: null;
		const rawList = Array.isArray(rec?.tools) ? rec.tools : [];
		const totalAvailable =
			typeof rec?.total_available === 'number'
				? rec.total_available
				: typeof rec?.totalAvailable === 'number'
					? rec.totalAvailable
					: rawList.length;

		const items: RawMcpToolItem[] = [];
		for (const entry of rawList) {
			if (!entry || typeof entry !== 'object' || Array.isArray(entry)) continue;
			const tool = entry as Record<string, unknown>;
			const name = typeof tool.name === 'string' ? tool.name.trim() : '';
			if (!name) continue;
			const description = typeof tool.description === 'string' ? tool.description.trim() : '';
			const inputSchema = tool.inputSchema ?? tool.input_schema ?? null;
			const explicitBlocked = tool.blocked === true || tool.allowed === false;
			items.push({
				name,
				description,
				inputSchema,
				accessLabel: inferAccessLabel(tool, name),
				explicitBlocked
			});
		}
		return { items, totalAvailable };
	}

	function exampleArgsForSchema(schema: unknown): Record<string, unknown> {
		if (!schema || typeof schema !== 'object' || Array.isArray(schema)) return {};
		const rec = schema as Record<string, unknown>;
		const props =
			rec.properties && typeof rec.properties === 'object' && !Array.isArray(rec.properties)
				? (rec.properties as Record<string, Record<string, unknown>>)
				: null;
		if (!props) return {};
		const required = new Set(Array.isArray(rec.required) ? rec.required.map(String) : []);
		const out: Record<string, unknown> = {};
		for (const [k, def] of Object.entries(props)) {
			if (!required.has(k) && def?.default === undefined) continue;
			if (def?.default !== undefined) out[k] = def.default;
			else if (def?.example !== undefined) out[k] = def.example;
			else if (def?.type === 'number' || def?.type === 'integer') out[k] = 0;
			else if (def?.type === 'boolean') out[k] = false;
			else if (def?.type === 'array') out[k] = [];
			else if (def?.type === 'object') out[k] = {};
			else out[k] = '';
		}
		return out;
	}

	function rateLimitDelayMs(err: ApiRequestError): number {
		const m = /Wait\s+([\d.]+)s/i.exec(err.message);
		const parsed = m ? Math.ceil(Number(m[1]) * 1000) : 650;
		return Math.min(3000, Math.max(250, (Number.isFinite(parsed) ? parsed : 650) + 150));
	}

	async function callMcpSearch(
		id: string,
		input: { query: string; limit: number },
		currentSeq: number
	) {
		try {
			return await core.testCapability('mcp', 'mcp-tool-search', { connectionId: id, input });
		} catch (err) {
			if (err instanceof ApiRequestError && err.status === 429) {
				await new Promise((resolve) => setTimeout(resolve, rateLimitDelayMs(err)));
				if (currentSeq !== seq) return null;
				return await core.testCapability('mcp', 'mcp-tool-search', { connectionId: id, input });
			}
			throw err;
		}
	}

	async function loadTools(id = connectionId) {
		const currentSeq = ++seq;
		loading = true;
		error = null;
		try {
			const res = await callMcpSearch(id, { query: '', limit: 50 }, currentSeq);
			if (!res || currentSeq !== seq) return;
			if (!res.success) {
				error = res.error || `Could not list tools from ${connectionTitle}.`;
				rawTools = [];
				return;
			}
			let parsed = parseToolsPayload(res.output);
			if (parsed.items.length === 0 && parsed.totalAvailable > 0) {
				const fallbackRes = await callMcpSearch(
					id,
					{
						query:
							'get list read write create update delete search run execute workflow tool data file',
						limit: 20
					},
					currentSeq
				);
				if (!fallbackRes || currentSeq !== seq) return;
				if (fallbackRes.success) {
					parsed = parseToolsPayload(fallbackRes.output);
				}
			}
			rawTools = parsed.items;
		} catch (err) {
			if (currentSeq !== seq) return;
			rawTools = [];
			if (
				err instanceof ApiRequestError &&
				err.status === 404 &&
				/not enabled/i.test(err.message)
			) {
				error =
					'Tool discovery requires operator capability testing (ENABLE_OPERATOR_TESTING=true).';
			} else {
				error =
					err instanceof ApiRequestError
						? err.message
						: `Could not reach ${connectionTitle} to list tools.`;
			}
		} finally {
			if (currentSeq === seq) loading = false;
		}
	}

	$effect(() => {
		const id = connectionId;
		if (!id || id === loadedConnectionId) return;
		loadedConnectionId = id;
		void loadTools(id);
	});

	function openToolTest(tool: McpToolItem) {
		testingTool = tool;
		testDialogOpen = true;
	}
</script>

<section class="mt-8" aria-label="MCP tools" data-testid="mcp-tools-section">
	<div class="flex min-h-7 items-center justify-between gap-3">
		<h2 class="text-micro font-semibold tracking-eyebrow text-muted">
			{loading && tools.length === 0 ? 'TOOLS' : `TOOLS · ${tools.length}`}
		</h2>
		<button
			type="button"
			class="inline-flex min-h-7 items-center text-support link disabled:text-muted"
			disabled={loading}
			onclick={() => void loadTools()}
			data-testid="mcp-tools-refresh"
		>
			{loading ? 'Refreshing…' : 'Refresh list'}
		</button>
	</div>

	{#if loading && tools.length === 0}
		<p
			class="mt-2 rounded-container border border-hairline bg-white px-4 py-3 text-support text-muted"
			data-testid="mcp-tools-loading"
		>
			Loading tools from {connectionTitle}…
		</p>
	{:else if error}
		<div
			class="mt-2 rounded-container border border-hairline bg-white px-4 py-3 text-support"
			data-testid="mcp-tools-error"
		>
			<p class="text-failed-text" role="alert">{error}</p>
		</div>
	{:else if tools.length === 0}
		<p class="mt-2 text-support text-muted" data-testid="mcp-tools-empty">
			No tools advertised by {connectionTitle}.
		</p>
	{:else}
		<ul class="mt-2 rounded-container border border-hairline bg-white" data-testid="mcp-tools-list">
			{#each tools as tool (tool.name)}
				<li
					class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 border-t border-row px-4 py-2.5 text-support first:border-t-0"
					data-testid="mcp-tool-row"
				>
					<div class="min-w-0 flex-1">
						<span class="mono font-medium text-ink" data-testid="mcp-tool-name">{tool.name}</span>
						{#if tool.description}
							<span class="ml-2 text-secondary" data-testid="mcp-tool-desc">
								{tool.description}
							</span>
						{/if}
					</div>
					<div class="flex shrink-0 items-center gap-4">
						<span class="w-16 text-right text-muted" data-testid="mcp-tool-access">
							{tool.accessLabel}
						</span>
						<span
							class="w-14 text-right {tool.allowed ? 'font-medium text-ink' : 'text-muted'}"
							data-testid="mcp-tool-scope"
						>
							{tool.allowed ? 'Allowed' : 'Blocked'}
						</span>
						{#if canTest}
							<button
								type="button"
								class="font-medium text-link hover:text-link-hover"
								onclick={() => openToolTest(tool)}
								data-testid="mcp-tool-test"
							>
								Test...
							</button>
						{/if}
					</div>
				</li>
			{/each}
		</ul>
		<div class="mt-2 flex flex-wrap items-center justify-between gap-2 text-meta text-muted">
			<p>
				Allowed tools are included in default <code class="mono">tool_scope</code> rules. Workflows can
				narrow this list further.
			</p>
			{#if canEdit && oneditscope}
				<button type="button" class="link" onclick={oneditscope} data-testid="mcp-edit-scope">
					Edit tool scope…
				</button>
			{/if}
		</div>
	{/if}
</section>

{#if testingTool}
	<TestCapabilityDialog
		bind:open={testDialogOpen}
		agentId="mcp"
		capabilityId="mcp-tool-invoke"
		{connectionId}
		title="Test {testingTool.name}"
		initialInputs={{
			tool_name: testingTool.name,
			args: exampleArgsForSchema(testingTool.inputSchema)
		}}
	/>
{/if}
