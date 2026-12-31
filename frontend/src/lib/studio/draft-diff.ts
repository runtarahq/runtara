// What a draft changes against the live version (spec 15, "Editing"): the header counts it and
// Publish lists it. Steps are matched by node id and compared by what they say in the source;
// a container is compared without its children, so an edit inside counts once, on the child.
import type { FlowGraphView, FlowNode, HelperSummary } from './types';
import { sentenceCase, stepName } from './words';

export type DraftChangeKind = 'added' | 'removed' | 'changed';

export interface DraftChange {
	kind: DraftChangeKind;
	/** What changed: a step, a helper, the workflow's settings, the order of steps, or other code. */
	target: 'step' | 'helper' | 'settings' | 'order' | 'other';
	id: string;
	/** In words, for the Publish dialog. */
	name: string;
}

export interface DraftSide {
	graph: FlowGraphView;
	source: string;
}

function squash(text: string | undefined | null): string {
	return (text ?? '').replace(/\s+/g, ' ').trim();
}

/** A node's own text: its snippet with its direct children's snippets taken out. */
function ownText(node: FlowNode, childrenOf: Map<string, FlowNode[]>): string {
	let own = node.sourceSnippet ?? '';
	for (const child of childrenOf.get(node.id) ?? []) {
		if (child.sourceSnippet) own = own.split(child.sourceSnippet).join('…');
	}
	return squash(own);
}

function fingerprints(graph: FlowGraphView): Map<string, string> {
	const childrenOf = new Map<string, FlowNode[]>();
	for (const node of graph.nodes) {
		if (!node.parentId) continue;
		const list = childrenOf.get(node.parentId) ?? [];
		list.push(node);
		childrenOf.set(node.parentId, list);
	}
	const out = new Map<string, string>();
	for (const node of graph.nodes) {
		// Start and Done carry the workflow's name and settings, which count as settings.
		if (node.kind === 'Start' || node.kind === 'Finish') continue;
		out.set(
			node.id,
			[node.kind, squash(node.label), ownText(node, childrenOf), squash(node.note)].join('\u0000')
		);
	}
	return out;
}

function helperPrint(h: HelperSummary): string {
	return `${squash(h.sourceSnippet)}\u0000${squash(h.note)}`;
}

function helperName(name: string): string {
	return `${sentenceCase(name) || name} (helper)`;
}

function settingsPrint(graph: FlowGraphView): string {
	return JSON.stringify([graph.workflowName, graph.description ?? '', graph.config]);
}

/** The changes from `live` to `draft`, steps first in the draft's order. */
export function diffDraft(live: DraftSide, draft: DraftSide): DraftChange[] {
	const changes: DraftChange[] = [];
	const livePrints = fingerprints(live.graph);
	const draftPrints = fingerprints(draft.graph);

	for (const node of draft.graph.nodes) {
		if (!draftPrints.has(node.id)) continue;
		const before = livePrints.get(node.id);
		if (before === undefined) {
			changes.push({ kind: 'added', target: 'step', id: node.id, name: stepName(node) });
		} else if (before !== draftPrints.get(node.id)) {
			changes.push({ kind: 'changed', target: 'step', id: node.id, name: stepName(node) });
		}
	}
	for (const node of live.graph.nodes) {
		if (livePrints.has(node.id) && !draftPrints.has(node.id)) {
			changes.push({ kind: 'removed', target: 'step', id: node.id, name: stepName(node) });
		}
	}

	const liveHelpers = new Map((live.graph.helpers ?? []).map((h) => [h.name, h]));
	const draftHelpers = new Map((draft.graph.helpers ?? []).map((h) => [h.name, h]));
	for (const [name, h] of draftHelpers) {
		const before = liveHelpers.get(name);
		if (!before) {
			changes.push({ kind: 'added', target: 'helper', id: name, name: helperName(name) });
		} else if (helperPrint(before) !== helperPrint(h)) {
			changes.push({ kind: 'changed', target: 'helper', id: name, name: helperName(name) });
		}
	}
	for (const name of liveHelpers.keys()) {
		if (!draftHelpers.has(name)) {
			changes.push({ kind: 'removed', target: 'helper', id: name, name: helperName(name) });
		}
	}

	if (settingsPrint(live.graph) !== settingsPrint(draft.graph)) {
		changes.push({
			kind: 'changed',
			target: 'settings',
			id: 'settings',
			name: 'Workflow settings'
		});
	}

	// Steps that stayed the same but run in another order.
	const common = draft.graph.nodes
		.map((n) => n.id)
		.filter((id) => livePrints.has(id) && draftPrints.has(id));
	const liveOrder = live.graph.nodes
		.map((n) => n.id)
		.filter((id) => livePrints.has(id) && draftPrints.has(id));
	if (common.join('\u0000') !== liveOrder.join('\u0000')) {
		changes.push({ kind: 'changed', target: 'order', id: 'order', name: 'Order of steps' });
	}

	// Anything else that differs in the code (spacing aside) counts once.
	if (changes.length === 0 && squash(live.source) !== squash(draft.source)) {
		changes.push({
			kind: 'changed',
			target: 'other',
			id: 'other',
			name: 'Other edits in the code'
		});
	}
	return changes;
}

/** "1 change", "3 changes", "no changes". */
export function changeCountWords(n: number): string {
	if (n === 0) return 'no changes';
	return `${n} change${n === 1 ? '' : 's'}`;
}

/** What happened to it, as the Publish dialog says it after the name. */
export function changeKindWords(kind: DraftChangeKind): string {
	return kind === 'added' ? 'added' : kind === 'removed' ? 'removed' : 'changed';
}
