// How a workflow's records behave (16, "How records behave"), read from its published source,
// and what starting a run for a label will do under them.
import { core } from '#lib/api/client.js';

export interface RecordSettings {
	labelConcurrency: 'allow' | 'queue' | 'refuse' | 'once';
	carryStateForward: boolean;
	keepLatestPerLabel: boolean;
	labelRequired: boolean;
}

/** The live version's settings, or null when they cannot be read. */
export async function recordSettings(workflowId: string): Promise<RecordSettings | null> {
	try {
		let src = await core.workflowSource(workflowId);
		if (!src.isCurrent && src.currentVersion)
			src = await core.workflowSource(workflowId, { version: src.currentVersion });
		const { projectLispFlowGraph } = await import('#lib/studio/wasm.js');
		const res = await projectLispFlowGraph(src.source);
		if (!res.success) return null;
		const c = res.flowGraph.config;
		return {
			labelConcurrency: c.labelConcurrency ?? 'allow',
			carryStateForward: !!c.carryStateForward,
			keepLatestPerLabel: !!c.keepLatestPerLabel,
			labelRequired: !!c.labelRequired
		};
	} catch {
		return null;
	}
}

export function ordinal(n: number): string {
	const s = ['th', 'st', 'nd', 'rd'];
	const v = n % 100;
	return `${n}${s[(v - 20) % 10] ?? s[v] ?? s[0]}`;
}

/** What will happen, said before the person commits (01). */
export function startWords(
	s: RecordSettings | null,
	o: { label: string; inProgress: boolean; queued: number; hasFinished: boolean }
): string {
	const L = o.label;
	if (!s)
		return `This starts a new run with the label ${L}. The record shows what that run saves when it saves it.`;
	const data = s.carryStateForward
		? `It begins with the record's latest data and adds to it.`
		: `It begins without the record's data; what it saves becomes the record.`;
	if (s.labelConcurrency === 'once' && o.hasFinished)
		return `This workflow runs once for each label, and ${L} already ran, so this start would be turned away. Nothing would change.`;
	if (o.inProgress) {
		if (s.labelConcurrency === 'queue')
			return `A run for ${L} is in progress, and this workflow makes runs for the same label wait in line, so this one waits too: ${ordinal(o.queued + 1)} in line. ${data}`;
		if (s.labelConcurrency === 'refuse' || s.labelConcurrency === 'once')
			return `A run for ${L} is in progress, and this workflow turns away a second run for the same label, so this start would be turned away. Nothing would change.`;
		return `It runs at once, beside the run in progress. ${data}`;
	}
	return `It runs at once. ${data}`;
}
