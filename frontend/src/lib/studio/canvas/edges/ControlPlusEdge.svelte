<script lang="ts">
	import { getContext } from 'svelte';
	import {
		BaseEdge,
		EdgeLabel,
		getSmoothStepPath,
		getStraightPath,
		type EdgeProps
	} from '@xyflow/svelte';
	import type { StudioFlowEdge } from '../../layout';
	import { centreOf, STUDIO_CANVAS_ACTIONS_KEY, type StudioCanvasActionsContext } from '../context';

	let {
		id,
		sourceX,
		sourceY,
		targetX,
		targetY,
		sourcePosition,
		targetPosition,
		data
	}: EdgeProps<StudioFlowEdge> = $props();

	const actions = getContext<StudioCanvasActionsContext | undefined>(STUDIO_CANVAS_ACTIONS_KEY);
	const readonly = $derived(actions?.getReadonly() ?? false);
	const hasFocus = $derived(actions?.hasActiveDataFlowFocus() ?? false);

	let popoverOpen = $state(false);
	// "+" shows while the line (or its label) is hovered, or a control in it has focus (spec 15,
	// "Hovering a line shows +"). It stays in the DOM and focusable either way.
	let lineHovered = $state(false);
	let leaveTimer: ReturnType<typeof setTimeout> | undefined;
	function hoverLine(on: boolean) {
		clearTimeout(leaveTimer);
		if (on) {
			lineHovered = true;
		} else {
			// A short grace period so the pointer can travel from the line onto the "+".
			leaveTimer = setTimeout(() => (lineHovered = false), 150);
		}
	}
	$effect(() => () => clearTimeout(leaveTimer));
	let labelWrapperEl = $state<HTMLDivElement | null>(null);

	$effect(() => {
		if (!popoverOpen) return;
		const handleKeyDown = (event: KeyboardEvent) => {
			if (event.key === 'Escape') {
				popoverOpen = false;
			}
		};
		const handlePointerDown = (event: PointerEvent) => {
			const target = event.target;
			if (labelWrapperEl && target instanceof globalThis.Node && !labelWrapperEl.contains(target)) {
				popoverOpen = false;
			}
		};
		window.addEventListener('keydown', handleKeyDown);
		window.addEventListener('pointerdown', handlePointerDown, true);
		return () => {
			window.removeEventListener('keydown', handleKeyDown);
			window.removeEventListener('pointerdown', handlePointerDown, true);
		};
	});

	const controlData = $derived(data?.kind === 'control' ? data : undefined);
	const collapsedBindings = $derived(controlData?.collapsedBindings ?? []);
	const insertAnchor = $derived(controlData?.insertAnchor);
	const edgeLabel = $derived(controlData?.label);
	const edgeKind = $derived(controlData?.edgeKind ?? 'next');
	const routeViaX = $derived(controlData?.routeViaX);
	const isSelfEdge = $derived(Boolean(controlData?.isSelfEdge));

	$effect(() => {
		if (collapsedBindings.length === 0) {
			popoverOpen = false;
		}
	});

	function roundedStepPath(
		sx: number,
		sy: number,
		tx: number,
		ty: number,
		viaX: number | undefined
	): [string, number, number] {
		if (isSelfEdge || (viaX === undefined && Math.abs(sx - tx) < 1)) {
			const [p, lx, ly] = getStraightPath({ sourceX: sx, sourceY: sy, targetX: tx, targetY: ty });
			return [p, lx, ly];
		}

		if (viaX !== undefined) {
			const totalDy = Math.max(24, ty - sy);
			const y1 = sy + Math.min(18, totalDy * 0.25);
			const y2 = ty - Math.min(18, totalDy * 0.25);
			const directToMerge = Math.abs(sx - viaX) > 4 && Math.abs(tx - viaX) > 4;
			if (directToMerge && y2 > y1 + 8) {
				const r1 = Math.min(8, Math.abs(viaX - sx) / 2, (y1 - sy) / 2);
				const dir1 = viaX > sx ? 1 : -1;
				const r2 = Math.min(8, Math.abs(tx - viaX) / 2, (ty - y2) / 2);
				const dir2 = tx > viaX ? 1 : -1;
				const path = [
					`M ${sx} ${sy}`,
					`L ${sx} ${y1 - r1}`,
					`Q ${sx} ${y1} ${sx + dir1 * r1} ${y1}`,
					`L ${viaX - dir1 * r1} ${y1}`,
					`Q ${viaX} ${y1} ${viaX} ${y1 + r1}`,
					`L ${viaX} ${y2 - r2}`,
					`Q ${viaX} ${y2} ${viaX + dir2 * r2} ${y2}`,
					`L ${tx - dir2 * r2} ${y2}`,
					`Q ${tx} ${y2} ${tx} ${y2 + r2}`,
					`L ${tx} ${ty}`
				].join(' ');
				return [path, viaX, (y1 + y2) / 2];
			}

			// Branch entry: source -> target lane
			if (Math.abs(tx - viaX) <= 4 && Math.abs(sx - tx) > 4 && ty > y1 + 8) {
				const dir = tx > sx ? 1 : -1;
				const r = Math.min(8, Math.abs(tx - sx) / 2, (y1 - sy) / 2);
				const path = [
					`M ${sx} ${sy}`,
					`L ${sx} ${y1 - r}`,
					`Q ${sx} ${y1} ${sx + dir * r} ${y1}`,
					`L ${tx - dir * r} ${y1}`,
					`Q ${tx} ${y1} ${tx} ${y1 + r}`,
					`L ${tx} ${ty}`
				].join(' ');
				return [path, tx, (y1 + ty) / 2];
			}

			// Branch exit: source lane -> merge
			if (Math.abs(sx - viaX) <= 4 && Math.abs(sx - tx) > 4 && y2 > sy + 8) {
				const dir = tx > sx ? 1 : -1;
				const r = Math.min(8, Math.abs(tx - sx) / 2, (ty - y2) / 2);
				const path = [
					`M ${sx} ${sy}`,
					`L ${sx} ${y2 - r}`,
					`Q ${sx} ${y2} ${sx + dir * r} ${y2}`,
					`L ${tx - dir * r} ${y2}`,
					`Q ${tx} ${y2} ${tx} ${y2 + r}`,
					`L ${tx} ${ty}`
				].join(' ');
				return [path, sx, (sy + y2) / 2];
			}
		}

		const [p, lx, ly] = getSmoothStepPath({
			sourceX: sx,
			sourceY: sy,
			sourcePosition,
			targetX: tx,
			targetY: ty,
			targetPosition,
			borderRadius: 12
		});
		return [p, lx, ly];
	}

	const pathResult = $derived(roundedStepPath(sourceX, sourceY, targetX, targetY, routeViaX));

	// A run on the canvas: the way it took in ink, the rest faded (spec 15).
	const runTaken = $derived(
		controlData ? (actions?.getEdgeRunTaken(controlData.flowEdge.id) ?? null) : null
	);

	const edgeClass = $derived.by(() => {
		if (hasFocus) return 'studio-edge-faded';
		if (runTaken === false) return 'studio-edge-faded';
		if (runTaken === true) return 'studio-edge-ink';
		if (edgeKind === 'onError') return 'studio-edge-error';
		if (edgeKind === 'onWait') return 'studio-edge-dashed';
		return 'studio-edge-default';
	});

	// In a run nothing is inserted: the "+" is for Steps.
	const canInsert = $derived(Boolean(insertAnchor) && runTaken === null);
	const showLabelContainer = $derived(
		canInsert || collapsedBindings.length > 0 || Boolean(edgeLabel)
	);
</script>

<BaseEdge {id} path={pathResult[0]} class={edgeClass} />
{#if canInsert}
	<!-- A wide invisible stroke: hovering anywhere near the line reveals its "+". -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<path
		d={pathResult[0]}
		data-edge-hit
		data-testid="studio-edge-hit"
		fill="none"
		stroke="transparent"
		stroke-width="24"
		onpointerenter={() => hoverLine(true)}
		onpointerleave={() => hoverLine(false)}
	/>
{/if}

{#if showLabelContainer}
	<EdgeLabel x={pathResult[1]} y={pathResult[2]} transparent>
		<div
			bind:this={labelWrapperEl}
			data-edge-label
			class="nopan nodrag nowheel relative flex flex-col items-center gap-1 {runTaken === false
				? 'opacity-35'
				: ''}"
			data-hover={lineHovered ? 'true' : undefined}
			onpointerenter={() => hoverLine(true)}
			onpointerleave={() => hoverLine(false)}
			role="presentation"
			data-testid={canInsert || collapsedBindings.length > 0 ? 'studio-edge-plus' : undefined}
			data-edge-id={canInsert || collapsedBindings.length > 0 ? id : undefined}
		>
			{#if edgeLabel}
				<span
					title={edgeLabel}
					class="max-w-48 truncate rounded-full border border-hairline bg-white px-2 py-0.5 text-2xs font-medium text-secondary shadow-xs"
					data-testid="studio-edge-pill"
				>
					{edgeLabel}
				</span>
			{/if}

			{#if collapsedBindings.length > 0}
				<button
					type="button"
					data-testid="studio-collapsed-bindings"
					class="rounded-full border border-line bg-tint px-2 py-0.5 mono text-2xs font-medium text-secondary shadow-xs hover:border-brand hover:text-ink"
					onclick={(e) => {
						e.stopPropagation();
						popoverOpen = !popoverOpen;
					}}
				>
					+{collapsedBindings.length}
					{collapsedBindings.length === 1 ? 'transform' : 'transforms'}
				</button>
			{/if}

			<!-- Read-only: no + at all (a greyed + still looks like something to try). -->
			{#if canInsert && !readonly}
				<button
					type="button"
					aria-label="Insert step"
					data-edge-insert
					class="flex size-5 items-center justify-center rounded-full border border-hairline bg-white text-meta leading-none text-secondary shadow-xs transition-colors hover:border-brand hover:text-brand disabled:opacity-40"
					onclick={(e) => {
						e.stopPropagation();
						if (insertAnchor && !readonly) {
							actions?.onInsertAt(insertAnchor, centreOf(e.currentTarget));
						}
					}}
				>
					+
				</button>
			{/if}

			{#if popoverOpen && collapsedBindings.length > 0}
				<div
					data-testid="studio-collapsed-bindings-popover"
					class="absolute top-full z-50 mt-1.5 min-w-52 rounded-container border border-line bg-white p-1.5 shadow-lg"
				>
					<div class="mb-1 flex items-center justify-between px-2 py-0.5">
						<span class="text-2xs font-medium text-muted">Collapsed transforms</span>
						<button
							type="button"
							aria-label="Close transforms"
							class="text-2xs text-muted hover:text-ink"
							onclick={(e) => {
								e.stopPropagation();
								popoverOpen = false;
							}}
						>
							×
						</button>
					</div>
					<div class="flex flex-col gap-0.5">
						{#each collapsedBindings as item (item.nodeId)}
							<button
								type="button"
								class="flex w-full items-center justify-between gap-2 rounded-control px-2 py-1 text-left text-micro hover:bg-selected"
								onclick={(e) => {
									e.stopPropagation();
									popoverOpen = false;
									actions?.onInspectBinding(item);
								}}
							>
								<span class="mono font-semibold text-ink">{item.bindingName}</span>
								<span class="truncate mono text-2xs text-muted">{item.exprPreview}</span>
							</button>
						{/each}
					</div>
				</div>
			{/if}
		</div>
	</EdgeLabel>
{/if}
