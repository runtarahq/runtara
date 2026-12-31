// Records change only when a run of their workflow does: listen for that, and ask again a
// moment later (several run events in a row make one new question, not several).
import { topics } from '#lib/domain/topics.js';
import { liveClient } from '#lib/live/use-live.svelte.js';

export function watchWorkflowRuns(
	spaceId: string,
	workflowId: string,
	onchange: () => void,
	waitMs = 800
): () => void {
	let timer: ReturnType<typeof setTimeout> | null = null;
	const later = () => {
		if (timer) clearTimeout(timer);
		timer = setTimeout(() => {
			timer = null;
			onchange();
		}, waitMs);
	};
	let unsubscribe: (() => void) | null = null;
	try {
		unsubscribe = liveClient().manager.subscribe([topics.activity({ spaceId })], {
			onEvent: (e) => {
				if (
					(e.type === 'run.started' || e.type === 'run.changed') &&
					e.data.run.workflowId === workflowId
				)
					later();
			},
			onResync: later
		});
	} catch {
		// No live connection (tests, a page opened alone): the screen still works, just not live.
	}
	return () => {
		if (timer) clearTimeout(timer);
		unsubscribe?.();
	};
}
