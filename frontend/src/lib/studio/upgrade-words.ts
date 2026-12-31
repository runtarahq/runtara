// Plain-English summaries for static upgrade compatibility reports (`diffLispWorkflows`).
import type { UpgradeCompatibility, UpgradeFinding, UpgradeReport } from './types';

export interface UpgradeCompatibilityMeta {
	tone: 'ok' | 'running' | 'waiting' | 'failed';
	badge: string;
	headline: string;
}

export function upgradeCompatibilityMeta(
	compatibility: UpgradeCompatibility,
	liveVersion?: number | null
): UpgradeCompatibilityMeta {
	const vLabel =
		liveVersion !== null && liveVersion !== undefined ? `v${liveVersion}` : 'their current version';
	switch (compatibility) {
		case 'fast-restore':
			return {
				tone: 'ok',
				badge: 'Fast restore',
				headline: 'Parked runs can resume directly from their snapshot without replaying.'
			};
		case 'safe-replay':
			return {
				tone: 'running',
				badge: 'Safe replay',
				headline: 'Parked runs can upgrade safely by replaying completed steps from records.'
			};
		case 'needs-attention':
			return {
				tone: 'waiting',
				badge: 'Needs attention',
				headline: `Some parked runs may stay on ${vLabel} depending on where they paused.`
			};
		case 'incompatible':
			return {
				tone: 'failed',
				badge: 'Incompatible with parked runs',
				headline: `Breaking durability change — parked runs on ${vLabel} will stay on ${vLabel}.`
			};
	}
}

export function upgradeFindingSummary(finding: UpgradeFinding): string {
	const step = finding.stepId ? `“${finding.stepId}”` : 'a step';
	switch (finding.kind) {
		case 'group-provenance-changed':
			return `Step ${step} changed how its step ID is derived, which breaks saved records.`;
		case 'site-effect-changed':
			return `Step ${step} calls a different action than before (${finding.oldDetail ?? 'previous'} → ${finding.newDetail ?? 'new'}).`;
		case 'site-ordinal-shifted':
			return `Action call ordering inside ${step} shifted, changing its record keys.`;
		case 'step-path-depth-changed':
			return `Step ${step} moved to a different loop or nesting depth.`;
		case 'step-added':
			return `Step ${step} was added.`;
		case 'step-removed':
			return `Step ${step} was removed.`;
		case 'step-possible-rename': {
			const cand = finding.renameCandidates?.length
				? ` (possibly renamed to ${finding.renameCandidates.map((c) => `“${c}”`).join(', ')})`
				: '';
			return `Step ${step} is missing from the draft${cand}.`;
		}
		case 'step-parent-changed':
			return `Step ${step} moved into a different parent container.`;
		case 'pass-mode-changed':
			return `Loop or mapping execution mode changed on ${step}.`;
		case 'sequential-order-changed':
			return `Step execution order changed around ${step}.`;
		case 'each-result-now-used':
			return `Mapping step ${step} now keeps its results (previously discarded).`;
		case 'required-input-added':
			return `A new required workflow input was added.`;
		case 'derived-id-fragile':
			return `New step ${step} uses an auto-derived ID — bind it or set :id before adding another call of the same action.`;
		case 'parallel-branches-reordered':
			return `Parallel branches were reordered (safe for replay).`;
		case 'pairs-invalidated':
			return `Compiled build changed: parked runs fall back to record replay.`;
		default:
			return finding.message;
	}
}

/** Findings worth surfacing to authors in Publish / Upgrade dialogs (breaking & warnings first). */
export function notableUpgradeFindings(report: UpgradeReport): UpgradeFinding[] {
	const rank = (s: UpgradeFinding['severity']) => (s === 'breaking' ? 0 : s === 'warning' ? 1 : 2);
	return [...report.findings]
		.filter((f) => f.severity !== 'info' || report.compatibility === 'safe-replay')
		.sort((a, b) => rank(a.severity) - rank(b.severity));
}
