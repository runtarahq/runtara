import { describe, expect, it } from 'vitest';
import {
	notableUpgradeFindings,
	upgradeCompatibilityMeta,
	upgradeFindingSummary
} from './upgrade-words';
import type { UpgradeReport } from './types';

describe('upgrade-words', () => {
	it('maps all four compatibility levels to tones and headlines', () => {
		expect(upgradeCompatibilityMeta('fast-restore', 3).tone).toBe('ok');
		expect(upgradeCompatibilityMeta('safe-replay', 3).tone).toBe('running');
		expect(upgradeCompatibilityMeta('needs-attention', 3).headline).toContain('v3');
		expect(upgradeCompatibilityMeta('incompatible', 3).tone).toBe('failed');
	});

	it('sorts breaking findings before warnings and formats plain-English summaries', () => {
		const report: UpgradeReport = {
			compatibility: 'incompatible',
			buildStatus: 'changed',
			summary: {
				matchedSteps: 1,
				addedSteps: 0,
				removedSteps: 1,
				breakingFindings: 1,
				warningFindings: 1,
				infoFindings: 1
			},
			findings: [
				{
					severity: 'info',
					kind: 'pairs-invalidated',
					message: 'build changed'
				},
				{
					severity: 'warning',
					kind: 'step-possible-rename',
					stepId: 'old-step',
					renameCandidates: ['new-step'],
					message: 'rename'
				},
				{
					severity: 'breaking',
					kind: 'site-effect-changed',
					stepId: 'fetch',
					oldDetail: 'http/get',
					newDetail: 'http/post',
					message: 'effect changed'
				}
			]
		};

		const notable = notableUpgradeFindings(report);
		expect(notable.map((f) => f.severity)).toEqual(['breaking', 'warning']);
		expect(upgradeFindingSummary(notable[0])).toContain('http/get → http/post');
		expect(upgradeFindingSummary(notable[1])).toContain('“new-step”');
	});
});
