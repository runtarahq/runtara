import type { RunStep, StepStatus } from '#lib/api/types.js';
import { stepTime } from '../run-words';

/** The words beside a card's status dot: how long it took, else its status (spec 15). */
export function formatRunBadgeText(step: RunStep): string {
	return stepTime(step);
}

export function getRunStatusBorderClass(status?: StepStatus): string | null {
	switch (status) {
		case 'failed':
			return 'border-failed ring-2 ring-failed/15';
		case 'running':
			return 'border-running ring-2 ring-running/15';
		case 'suspended':
			return 'border-waiting';
		case 'completed':
			return 'border-ok-border';
		default:
			return null;
	}
}
