// Status words (13-api.md 1.3, 1.5, 1.8). Status is always a dot plus words.
import type { RunStatus, StatusLabel, Tone } from '#lib/api/types.js';

/** Words for a space or cut (05, 06): "1 failing · 1 waiting", "All healthy", "Nothing here yet". */
export function spaceStatus(failing: number, waiting: number, workflows: number): StatusLabel {
	if (failing > 0 || waiting > 0) {
		const parts: string[] = [];
		if (failing > 0) parts.push(`${failing} failing`);
		if (waiting > 0) parts.push(`${waiting} waiting`);
		return { tone: failing > 0 ? 'failed' : 'waiting', text: parts.join(' · ') };
	}
	if (workflows > 0) return { tone: 'ok', text: 'All healthy' };
	return { tone: 'muted', text: 'Nothing here yet' };
}

export interface WorkflowStatusInput {
	failing: boolean;
	waiting: boolean;
	stepCount: number;
	needsConnection: string | null;
	realRuns: number;
	samplesReceived: number;
	/** Whether something starts it on its own (a request, a schedule, an email, an app). */
	hasStart?: boolean;
}

/**
 * Words for a workflow: the first condition that applies (13-api.md 1.5), as the server says
 * them. "Healthy" is a workflow that has run and is not failing: idle is not "Running".
 */
export function workflowStatus(w: WorkflowStatusInput): StatusLabel {
	if (w.failing) return { tone: 'failed', text: 'Failing' };
	if (w.waiting) return { tone: 'waiting', text: 'Waiting on a person' };
	if (w.stepCount === 0 && w.realRuns === 0) return { tone: 'muted', text: 'No steps yet' };
	if (w.needsConnection) return { tone: 'waiting', text: `Needs ${w.needsConnection} connected` };
	if (w.realRuns === 0) {
		if (w.samplesReceived > 0) {
			const n = w.samplesReceived;
			return { tone: 'muted', text: `Listening · ${n} sample${n === 1 ? '' : 's'} received` };
		}
		return w.hasStart === false
			? { tone: 'muted', text: 'Not run yet' }
			: { tone: 'muted', text: 'Listening' };
	}
	return { tone: 'ok', text: 'Healthy' };
}

const RUN_WORDS: Record<RunStatus, StatusLabel> = {
	running: { tone: 'running', text: 'Running' },
	paused: { tone: 'waiting', text: 'Paused' },
	suspended: { tone: 'waiting', text: 'Waiting' },
	failed: { tone: 'failed', text: 'Failed' },
	completed: { tone: 'ok', text: 'Finished' },
	cancelled: { tone: 'muted', text: 'Stopped' },
	retrying: { tone: 'running', text: 'Retrying' },
	sample: { tone: 'muted', text: 'Sample received' }
};

export function runStatusLabel(status: RunStatus): StatusLabel {
	return RUN_WORDS[status];
}

/** Tone for a headline number: zero is never coloured (01). */
export function numberTone(value: number, tone: Tone): Tone {
	return value > 0 ? tone : 'muted';
}
