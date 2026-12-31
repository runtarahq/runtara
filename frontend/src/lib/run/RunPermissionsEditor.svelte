<script lang="ts">
	interface ScopeItemOption {
		id: string;
		name: string;
		spaceId: string;
		tags: string[];
	}

	import { core } from '#lib/api/client.js';
	import type {
		RunConnectionsPermission,
		RunControlPermission,
		RunPermissions,
		RunPermissionScopeRule,
		RunPublicHttpPermission,
		RunReadsPermission,
		RunSignalPermission,
		RunStartPermission
	} from '#lib/api/types.js';
	import { spaceTree } from '#lib/app/app.svelte.js';
	import {
		describeRunPermissions,
		isNarrowedPermissions,
		unwrapScopeRules
	} from '#lib/domain/run-permissions.js';
	import type { SpaceTree } from '#lib/domain/tree.js';
	import Segmented from '#lib/ui/Segmented.svelte';
	import ScopeRuleEditor from './ScopeRuleEditor.svelte';

	let {
		value = $bindable<RunPermissions | null>(null),
		disabled = false,
		workflows: workflowsProp,
		connections: connectionsProp,
		tree: treeOverride,
		onchange
	}: {
		value: RunPermissions | null;
		disabled?: boolean;
		workflows?: ScopeItemOption[];
		connections?: ScopeItemOption[];
		tree?: SpaceTree;
		onchange?: (value: RunPermissions | null) => void;
	} = $props();

	type PresetKey = 'ai_agent' | 'isolated_readonly' | 'custom';

	const tree = $derived.by(() => {
		if (treeOverride) return treeOverride;
		try {
			return spaceTree();
		} catch {
			return null;
		}
	});

	let loadedWorkflows = $state<ScopeItemOption[]>([]);
	let loadedConnections = $state<ScopeItemOption[]>([]);
	let loadedForTop = $state<string | null>(null);

	const workflowItems = $derived(workflowsProp ?? loadedWorkflows);
	const connectionItems = $derived(connectionsProp ?? loadedConnections);

	let mode = $state<'workspace' | 'narrowed'>('workspace');
	let editing = $state(false);
	let lastExternalKey: string | undefined = undefined;

	$effect.pre(() => {
		const key = JSON.stringify(value ?? null);
		if (key !== lastExternalKey) {
			lastExternalKey = key;
			if (value !== null && isNarrowedPermissions(value)) {
				mode = 'narrowed';
			} else if (value === null) {
				mode = 'workspace';
				editing = false;
			}
		}
	});

	$effect(() => {
		if (mode !== 'narrowed' || !tree || (workflowsProp && connectionsProp)) return;
		const topId = tree.top.id;
		if (loadedForTop === topId) return;
		loadedForTop = topId;
		if (!workflowsProp) {
			void core.workflows({ spaceId: topId, deep: true, size: 200 }).then(
				(r) => {
					loadedWorkflows = r.data.content.map((w) => ({
						id: w.id,
						name: w.name,
						spaceId: w.spaceId,
						tags: w.tags
					}));
				},
				() => {
					loadedWorkflows = [];
				}
			);
		}
		if (!connectionsProp) {
			void core.connections({ spaceId: topId, deep: true, size: 200 }).then(
				(r) => {
					loadedConnections = r.data.content.map((c) => ({
						id: c.id,
						name: c.title,
						spaceId: c.spaceId,
						tags: c.tags
					}));
				},
				() => {
					loadedConnections = [];
				}
			);
		}
	});

	function findAiToolTagId(): string | null {
		if (!tree) return null;
		const first = tree.firstDimension();
		const tagSpace = tree.spaces.find(
			(s) =>
				s.parentId !== null &&
				s.dimensionId !== (first?.id ?? null) &&
				(s.slug === 'ai-tool' || s.name.toLowerCase() === 'ai-tool')
		);
		return tagSpace?.id ?? null;
	}

	function aiAgentPreset(): RunPermissions {
		const aiToolId = findAiToolTagId();
		return {
			start: aiToolId ? { allow: { tags: [aiToolId] } } : { allow: {} },
			connections: 'declared',
			publicHttp: 'none',
			signal: 'lineage',
			control: 'children',
			reads: 'lineage'
		};
	}

	function isolatedReadonlyPreset(): RunPermissions {
		return {
			start: { allow: {} },
			connections: 'declared',
			publicHttp: 'none',
			signal: 'none',
			control: 'none',
			reads: 'lineage'
		};
	}

	function sameJson(a: unknown, b: unknown): boolean {
		return JSON.stringify(a ?? null) === JSON.stringify(b ?? null);
	}

	const activePreset = $derived.by<PresetKey>(() => {
		if (!value) return 'custom';
		const ai = aiAgentPreset();
		if (
			sameJson(value.start, ai.start) &&
			value.connections === ai.connections &&
			value.publicHttp === ai.publicHttp &&
			value.signal === ai.signal &&
			(value.control ?? 'children') === ai.control &&
			value.reads === ai.reads
		) {
			return 'ai_agent';
		}
		const ro = isolatedReadonlyPreset();
		if (
			sameJson(value.start, ro.start) &&
			value.connections === ro.connections &&
			value.publicHttp === ro.publicHttp &&
			value.signal === ro.signal &&
			value.control === ro.control &&
			value.reads === ro.reads
		) {
			return 'isolated_readonly';
		}
		return 'custom';
	});

	function setMode(next: 'workspace' | 'narrowed') {
		if (disabled) return;
		mode = next;
		if (next === 'workspace') {
			value = null;
			lastExternalKey = 'null';
			editing = false;
			onchange?.(null);
		} else if (!value || !isNarrowedPermissions(value)) {
			const preset = aiAgentPreset();
			value = preset;
			lastExternalKey = JSON.stringify(preset);
			onchange?.(preset);
		}
	}

	function applyPreset(preset: 'ai_agent' | 'isolated_readonly') {
		if (disabled) return;
		mode = 'narrowed';
		const next = preset === 'ai_agent' ? aiAgentPreset() : isolatedReadonlyPreset();
		value = next;
		lastExternalKey = JSON.stringify(next);
		onchange?.(next);
	}

	function updateDomain<K extends keyof RunPermissions>(key: K, nextVal: RunPermissions[K]) {
		const base = value ?? aiAgentPreset();
		const next = { ...base, [key]: nextVal };
		value = next;
		lastExternalKey = JSON.stringify(next);
		onchange?.(next);
	}

	type StartKind = 'any' | 'none' | 'rule';
	function isEmptyRule(r: RunPermissionScopeRule): boolean {
		return (
			!r.allow?.spaces?.length &&
			!r.allow?.tags?.length &&
			!r.allow?.ids?.length &&
			!r.deny?.spaces?.length &&
			!r.deny?.tags?.length &&
			!r.deny?.ids?.length
		);
	}
	const startKind = $derived.by<StartKind>(() => {
		const rules = unwrapScopeRules(value?.start);
		if (!rules) return 'any';
		if (rules.length === 1 && rules[0].allow !== undefined && isEmptyRule(rules[0])) {
			return 'none';
		}
		return 'rule';
	});
	const startRule = $derived.by<RunPermissionScopeRule>(() => {
		return unwrapScopeRules(value?.start)?.[0] ?? {};
	});

	type ConnKind = 'any' | 'declared' | 'rule';
	const connKind = $derived.by<ConnKind>(() => {
		const c = value?.connections;
		if (c === 'declared') return 'declared';
		if (!unwrapScopeRules(c)) return 'any';
		return 'rule';
	});
	const connRule = $derived.by<RunPermissionScopeRule>(() => {
		return unwrapScopeRules(value?.connections)?.[0] ?? {};
	});

	type HttpKind = 'any' | 'none' | 'hosts';
	const httpKind = $derived.by<HttpKind>(() => {
		const h = value?.publicHttp;
		if (h === undefined || h === 'any') return 'any';
		if (h === 'none') return 'none';
		return 'hosts';
	});
	const allowHostsText = $derived.by(() => {
		const h = value?.publicHttp;
		return h && typeof h === 'object' ? (h.allowHosts ?? []).join(', ') : '';
	});

	type SignalKind = 'any' | 'lineage' | 'none' | 'custom';
	const signalKind = $derived.by<SignalKind>(() => {
		const sig = value?.signal;
		if (sig === undefined || sig === 'any') return 'any';
		if (sig === 'lineage') return 'lineage';
		if (sig === 'none') return 'none';
		return 'custom';
	});
	const signalLineage = $derived(
		value?.signal && typeof value.signal === 'object' ? Boolean(value.signal.lineage) : true
	);
	const signalActionKeysText = $derived(
		value?.signal && typeof value.signal === 'object'
			? (value.signal.actionKeys ?? []).join(', ')
			: ''
	);

	const controlValue = $derived<RunControlPermission>(value?.control ?? 'children');
	const readsValue = $derived<RunReadsPermission>(value?.reads ?? 'tenant');

	function resolveSpaceOrTagName(idOrSlug: string): string | undefined {
		if (!tree) return undefined;
		return tree.get(idOrSlug)?.name ?? tree.spaces.find((s) => s.slug === idOrSlug)?.name;
	}

	const summaryRows = $derived.by(() => {
		if (!value) return [];
		const rows = describeRunPermissions(value, {
			spaceName: (id) => tree?.get(id)?.name,
			connectionName: (id) => connectionItems.find((c) => c.id === id)?.name
		});
		const replaceTags = (text: string, rules: RunPermissionScopeRule[] | null): string => {
			if (!rules) return text;
			let out = text;
			for (const rule of rules) {
				for (const part of [rule.allow, rule.deny]) {
					for (const tagId of part?.tags ?? []) {
						const name = resolveSpaceOrTagName(tagId);
						if (name && name !== tagId) {
							out = out.replaceAll(tagId, name);
						}
					}
				}
			}
			return out;
		};
		return rows.map((r) => {
			if (r.key === 'start' || r.key === 'connections') {
				const rules = unwrapScopeRules(r.key === 'start' ? value?.start : value?.connections);
				const summary = replaceTags(r.summary, rules);
				const details = r.details?.map((d) => replaceTags(d, rules));
				return details ? { ...r, summary, details } : { ...r, summary };
			}
			return r;
		});
	});

	function countScopeMatches(
		items: ScopeItemOption[],
		rule: RunStartPermission | RunConnectionsPermission | undefined
	): number | null {
		if (!items.length) return null;
		const rules = unwrapScopeRules(rule);
		if (!rules) return null;
		return items.filter((item) =>
			rules.every((r) => {
				const deny = r.deny;
				if (
					deny &&
					(deny.ids?.includes(item.id) ||
						deny.spaces?.some((sp) => (tree ? tree.belongs(item, sp) : item.spaceId === sp)) ||
						deny.tags?.some((tag) =>
							item.tags.some(
								(own) =>
									own === tag ||
									(tree ? tree.within(own, tag) : false) ||
									tree?.get(own)?.slug === tag
							)
						))
				) {
					return false;
				}
				const allow = r.allow;
				if (!allow || (!allow.ids?.length && !allow.spaces?.length && !allow.tags?.length)) {
					return false;
				}
				return Boolean(
					allow.ids?.includes(item.id) ||
					allow.spaces?.some((sp) => (tree ? tree.belongs(item, sp) : item.spaceId === sp)) ||
					allow.tags?.some((tag) =>
						item.tags.some(
							(own) =>
								own === tag ||
								(tree ? tree.within(own, tag) : false) ||
								tree?.get(own)?.slug === tag
						)
					)
				);
			})
		).length;
	}

	const startMatches = $derived(countScopeMatches(workflowItems, value?.start));
	const connMatches = $derived(countScopeMatches(connectionItems, value?.connections));
	const selectCls =
		'h-8 rounded-control border border-hairline bg-white px-2.5 text-support text-ink focus:border-border-focus disabled:bg-tint disabled:text-muted';

	function parseCsvList(raw: string): string[] {
		return raw
			.split(/[\s,]+/)
			.map((s) => s.trim())
			.filter(Boolean);
	}
</script>

<div class="flex flex-col gap-2.5" data-testid="run-permissions-editor">
	<div class="text-support font-medium text-ink">What runs may do</div>

	<div class="flex flex-wrap items-center justify-between gap-2">
		<Segmented
			label="What runs may do"
			options={[
				{ value: 'workspace', label: 'Whole workspace' },
				{ value: 'narrowed', label: 'Narrowed' }
			]}
			value={mode}
			onchange={setMode}
		/>

		{#if mode === 'narrowed'}
			<div class="flex items-center gap-2 text-meta text-muted">
				<label class="flex items-center gap-1.5">
					<span>Preset:</span>
					<select
						class="h-7 rounded-control border border-hairline bg-white px-2 text-meta text-ink focus:border-border-focus"
						aria-label="Permissions preset"
						value={activePreset}
						{disabled}
						onchange={(e) => {
							const v = e.currentTarget.value;
							if (v === 'ai_agent' || v === 'isolated_readonly') applyPreset(v);
						}}
						data-testid="permissions-preset"
					>
						<option value="ai_agent">AI agent</option>
						<option value="isolated_readonly">Isolated read-only</option>
						{#if activePreset === 'custom'}
							<option value="custom">Custom</option>
						{/if}
					</select>
				</label>
			</div>
		{/if}
	</div>

	{#if mode === 'narrowed' && value}
		<div class="rounded-control bg-tint p-3.5 text-support" data-testid="permissions-summary">
			<dl class="grid grid-cols-1 gap-x-4 gap-y-1.5 sm:grid-cols-kv-sm">
				{#each summaryRows as row (row.key)}
					<dt class="text-meta text-muted">{row.label}</dt>
					<dd
						class="flex items-baseline justify-between gap-2 text-meta text-ink"
						data-testid="permissions-summary-{row.key}"
					>
						<span class="min-w-0 truncate" title={row.summary}>{row.summary}</span>
						{#if row.key === 'start' && startMatches !== null}
							<span class="shrink-0 text-muted tabular-nums" data-testid="start-matches">
								matches {startMatches}
							</span>
						{:else if row.key === 'connections' && connMatches !== null}
							<span class="shrink-0 text-muted tabular-nums" data-testid="conn-matches">
								matches {connMatches}
							</span>
						{/if}
					</dd>
				{/each}
			</dl>

			<div class="mt-2.5 flex items-center justify-end">
				<button
					type="button"
					class="text-meta font-medium text-link hover:text-link-hover"
					aria-expanded={editing}
					onclick={() => (editing = !editing)}
					data-testid="permissions-edit-toggle"
				>
					{editing ? 'Done editing' : 'Edit…'}
				</button>
			</div>

			{#if editing}
				<div
					class="mt-3 flex flex-col gap-3.5 border-t border-row pt-3"
					data-testid="permissions-fields"
				>
					<!-- 1. Child workflows (start) -->
					<div class="flex flex-col gap-2">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<label for="perm-start-kind" class="text-meta font-medium text-ink">
								Child workflows
							</label>
							<select
								id="perm-start-kind"
								class={selectCls}
								{disabled}
								value={startKind}
								onchange={(e) => {
									const v = e.currentTarget.value as StartKind;
									if (v === 'any') updateDomain('start', 'any');
									else if (v === 'none') updateDomain('start', { allow: {} });
									else updateDomain('start', startKind === 'rule' ? startRule : {});
								}}
								data-testid="perm-start-select"
							>
								<option value="any">Any workflow in workspace</option>
								<option value="none">None (blocked)</option>
								<option value="rule">Scope rule…</option>
							</select>
						</div>
						{#if startKind === 'rule'}
							<ScopeRuleEditor
								kind="workflow"
								bind:value={
									() => startRule, (v: RunPermissionScopeRule) => updateDomain('start', v)
								}
								items={workflowItems}
								tree={tree ?? undefined}
								{disabled}
								allowAllByDefault={false}
							/>
						{/if}
					</div>

					<!-- 2. Connections -->
					<div class="flex flex-col gap-2 border-t border-row pt-3">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<label for="perm-connections-kind" class="text-meta font-medium text-ink">
								Connections
							</label>
							<select
								id="perm-connections-kind"
								class={selectCls}
								{disabled}
								value={connKind}
								onchange={(e) => {
									const v = e.currentTarget.value as ConnKind;
									if (v === 'any') updateDomain('connections', 'any');
									else if (v === 'declared') updateDomain('connections', 'declared');
									else updateDomain('connections', connKind === 'rule' ? connRule : {});
								}}
								data-testid="perm-connections-select"
							>
								<option value="any">Any connection in workspace</option>
								<option value="declared">Only declared in workflow</option>
								<option value="rule">Scope rule…</option>
							</select>
						</div>
						{#if connKind === 'rule'}
							<ScopeRuleEditor
								kind="connection"
								bind:value={
									() => connRule, (v: RunPermissionScopeRule) => updateDomain('connections', v)
								}
								items={connectionItems}
								tree={tree ?? undefined}
								{disabled}
								allowAllByDefault={false}
							/>
						{/if}
					</div>

					<!-- 3. Public HTTP -->
					<div class="flex flex-col gap-2 border-t border-row pt-3">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<label for="perm-http-kind" class="text-meta font-medium text-ink">
								Public HTTP
							</label>
							<select
								id="perm-http-kind"
								class={selectCls}
								{disabled}
								value={httpKind}
								onchange={(e) => {
									const v = e.currentTarget.value as HttpKind;
									if (v === 'any') updateDomain('publicHttp', 'any');
									else if (v === 'none') updateDomain('publicHttp', 'none');
									else
										updateDomain('publicHttp', {
											allowHosts: parseCsvList(allowHostsText)
										} satisfies RunPublicHttpPermission);
								}}
								data-testid="perm-http-select"
							>
								<option value="any">Any public host</option>
								<option value="none">Blocked</option>
								<option value="hosts">Allowlist hosts…</option>
							</select>
						</div>
						{#if httpKind === 'hosts'}
							<input
								type="text"
								class="h-8 w-full rounded-control border border-hairline bg-white px-2.5 mono text-meta text-ink focus:border-border-focus"
								placeholder="api.stripe.com, hooks.slack.com"
								aria-label="Allowed HTTP hosts"
								{disabled}
								value={allowHostsText}
								oninput={(e) =>
									updateDomain('publicHttp', {
										allowHosts: parseCsvList(e.currentTarget.value)
									})}
								data-testid="perm-http-hosts"
							/>
						{/if}
					</div>

					<!-- 4. Signals -->
					<div class="flex flex-col gap-2 border-t border-row pt-3">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<label for="perm-signal-kind" class="text-meta font-medium text-ink">Signals</label>
							<select
								id="perm-signal-kind"
								class={selectCls}
								{disabled}
								value={signalKind}
								onchange={(e) => {
									const v = e.currentTarget.value as SignalKind;
									if (v === 'any') updateDomain('signal', 'any');
									else if (v === 'lineage') updateDomain('signal', 'lineage');
									else if (v === 'none') updateDomain('signal', 'none');
									else
										updateDomain('signal', {
											lineage: signalLineage,
											actionKeys: parseCsvList(signalActionKeysText)
										} satisfies RunSignalPermission);
								}}
								data-testid="perm-signal-select"
							>
								<option value="any">Any (lineage + action keys)</option>
								<option value="lineage">Lineage only</option>
								<option value="none">Blocked</option>
								<option value="custom">Lineage + specific action keys…</option>
							</select>
						</div>
						{#if signalKind === 'custom'}
							<div class="flex flex-col gap-2 rounded-control bg-white p-2.5">
								<label class="flex items-center gap-2 text-meta text-ink">
									<input
										type="checkbox"
										{disabled}
										checked={signalLineage}
										onchange={(e) =>
											updateDomain('signal', {
												lineage: e.currentTarget.checked,
												actionKeys: parseCsvList(signalActionKeysText)
											})}
										data-testid="perm-signal-lineage"
									/>
									<span>Allow signaling runs in this lineage</span>
								</label>
								<input
									type="text"
									class="h-8 w-full rounded-control border border-hairline bg-white px-2.5 mono text-meta text-ink focus:border-border-focus"
									placeholder="approve-refund, escalation"
									aria-label="Allowed signal action keys"
									{disabled}
									value={signalActionKeysText}
									oninput={(e) =>
										updateDomain('signal', {
											lineage: signalLineage,
											actionKeys: parseCsvList(e.currentTarget.value)
										})}
									data-testid="perm-signal-keys"
								/>
							</div>
						{/if}
					</div>

					<!-- 5. Child control -->
					<div class="flex flex-wrap items-center justify-between gap-2 border-t border-row pt-3">
						<label for="perm-control-select" class="text-meta font-medium text-ink">
							Child control
						</label>
						<select
							id="perm-control-select"
							class={selectCls}
							{disabled}
							value={controlValue}
							onchange={(e) =>
								updateDomain('control', e.currentTarget.value as RunControlPermission)}
							data-testid="perm-control-select"
						>
							<option value="children">Direct children</option>
							<option value="none">Blocked</option>
						</select>
					</div>

					<!-- 6. Control reads -->
					<div class="flex flex-wrap items-center justify-between gap-2 border-t border-row pt-3">
						<label for="perm-reads-select" class="text-meta font-medium text-ink">Reads</label>
						<select
							id="perm-reads-select"
							class={selectCls}
							{disabled}
							value={readsValue}
							onchange={(e) => updateDomain('reads', e.currentTarget.value as RunReadsPermission)}
							data-testid="perm-reads-select"
						>
							<option value="tenant">Whole workspace</option>
							<option value="lineage">This run's lineage only</option>
						</select>
					</div>
				</div>
			{/if}
		</div>
	{/if}
</div>
