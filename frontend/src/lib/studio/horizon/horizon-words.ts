// Plain-English formatting helpers for Event-Horizon plans, SnapshotBudget, and EffectType schemas.
import type { BindingOrigin, EffectType, HorizonPlan, SuspensionPointPlan } from '../types';

/** Concise human/developer label for a compiler `EffectType`. */
export function formatEffectType(et: EffectType | null | undefined, depth = 0): string {
	if (!et) return 'any';
	let base: string;
	switch (et.type) {
		case 'string':
			if (et.enumValues && et.enumValues.length > 0) {
				const shown = et.enumValues.slice(0, 4).map((v) => JSON.stringify(v));
				const suffix = et.enumValues.length > 4 ? ', …' : '';
				base = `string (${shown.join(' | ')}${suffix})`;
			} else {
				base = 'string';
			}
			break;
		case 'array':
			base = et.items && depth < 2 ? `array<${formatEffectType(et.items, depth + 1)}>` : 'array';
			break;
		case 'object': {
			const keys = et.fields ? Object.keys(et.fields) : [];
			if (keys.length === 0) {
				base = 'object';
			} else if (depth === 0) {
				const preview = keys.slice(0, 4).map((k) => `:${k}`);
				const more = keys.length > 4 ? `, +${keys.length - 4}` : '';
				base = `object {${preview.join(' ')}${more}}`;
			} else {
				base = 'object';
			}
			break;
		}
		default:
			base = et.type;
	}
	return et.nullable ? `${base} | nil` : base;
}

/** Plain-English origin description for a `ScopeBinding`. */
export function formatBindingOrigin(origin: BindingOrigin): string {
	switch (origin) {
		case 'data-param':
			return 'workflow input';
		case 'ctx-param':
			return 'workflow context';
		case 'step-output':
			return 'step result';
		case 'let-binding':
			return 'local binding';
		case 'loop-binding':
			return 'loop value';
		case 'split-item':
			return 'list item';
		case 'split-index':
			return 'item index';
		case 'handler-error':
			return 'caught error';
		case 'fn-param':
			return 'helper parameter';
		default:
			return origin;
	}
}

/** Resolve a nested static keyword path (`['customer', 'id']`) inside an `EffectType`. */
export function resolveEffectTypePath(
	root: EffectType | null | undefined,
	path: readonly string[]
): EffectType | null {
	let cur = root ?? null;
	for (const seg of path) {
		if (!cur || cur.type !== 'object' || !cur.fields) return null;
		cur = cur.fields[seg] ?? null;
	}
	return cur;
}

export interface NodeHorizonSummary {
	/** Max live non-parameter slots at suspension points belonging to this step. */
	liveSlots?: number;
	highLiveSlots: boolean;
	hasNestedBuffer: boolean;
	narrowedFields?: string[];
	narrowedEliminatedSites?: number;
	eachBufferElided?: boolean;
	waveOverlaps?: boolean;
	waveBlockingEffects?: string[];
	suspensionPoints: SuspensionPointPlan[];
}

/** Index a `HorizonPlan` by step / node ID for O(1) lookups on canvas cards & inspector. */
export function indexHorizonByStep(plan: HorizonPlan | null): Map<string, NodeHorizonSummary> {
	const map = new Map<string, NodeHorizonSummary>();
	if (!plan) return map;

	const entry = (stepId: string): NodeHorizonSummary => {
		let cur = map.get(stepId);
		if (!cur) {
			cur = {
				highLiveSlots: false,
				hasNestedBuffer: false,
				suspensionPoints: []
			};
			map.set(stepId, cur);
		}
		return cur;
	};

	for (const branch of plan.branches) {
		for (const sp of branch.suspensionPoints) {
			const sid = sp.stepId ?? branch.stepId;
			if (!sid) continue;
			const e = entry(sid);
			e.suspensionPoints.push(sp);
			if (sp.kind !== 'post-effect-checkpoint') {
				e.liveSlots = Math.max(e.liveSlots ?? 0, sp.liveSlotCount);
			}
		}
	}

	for (const site of plan.budget.highLiveSlotSites) {
		if (!site.stepId) continue;
		const e = entry(site.stepId);
		e.highLiveSlots = true;
		e.liveSlots = Math.max(e.liveSlots ?? 0, site.liveSlots);
	}

	for (const site of plan.budget.nestedBufferSites) {
		if (!site.stepId) continue;
		entry(site.stepId).hasNestedBuffer = true;
	}

	for (const n of plan.narrowedBindings) {
		const e = entry(n.binding);
		e.narrowedFields = n.fields;
		e.narrowedEliminatedSites = n.eliminatedSites;
	}

	for (const eb of plan.eachBuffers) {
		if (!eb.stepId) continue;
		entry(eb.stepId).eachBufferElided = eb.elided;
	}

	for (const w of plan.waves) {
		if (!w.stepId) continue;
		const e = entry(w.stepId);
		e.waveOverlaps = w.overlaps;
		e.waveBlockingEffects = w.blockingEffects;
	}

	return map;
}
