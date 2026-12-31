// Notices (03): short messages in a corner of the screen, for what happened
// elsewhere than where the person is looking. Inline messages stay inline.
export interface Notice {
	id: number;
	key: string;
	tone: 'plain' | 'warning' | 'error';
	title: string;
	text: string | null;
	sticky: boolean;
	/** One action offered on the notice (Undo); taking it dismisses the notice. */
	action?: { label: string; run: () => void };
}

export const notices = $state<Notice[]>([]);
let n = 0;

interface TimerState {
	timer: ReturnType<typeof setTimeout> | null;
	remaining: number;
	startedAt: number;
}
const timers: Record<number, TimerState> = {};
const NOTICE_MS = 8000;

function scheduleDismiss(id: number, ms: number) {
	timers[id] = {
		timer: setTimeout(() => dismiss(id), ms),
		remaining: ms,
		startedAt: Date.now()
	};
}

export function pauseNotice(id: number) {
	const state = timers[id];
	if (!state || !state.timer) return;
	clearTimeout(state.timer);
	state.timer = null;
	state.remaining = Math.max(500, state.remaining - (Date.now() - state.startedAt));
}

export function resumeNotice(id: number) {
	const state = timers[id];
	if (!state || state.timer) return;
	if (!notices.some((x) => x.id === id)) {
		delete timers[id];
		return;
	}
	scheduleDismiss(id, state.remaining);
}

export function notify(
	input: Omit<Notice, 'id' | 'sticky' | 'key'> & { sticky?: boolean; key?: string }
) {
	const key = input.key ?? `${input.title}|${input.text ?? ''}`;
	if (notices.some((x) => x.key === key)) return;
	const notice: Notice = { id: ++n, key, sticky: false, ...input };
	notices.push(notice);
	if (!notice.sticky) scheduleDismiss(notice.id, NOTICE_MS);
}

export function dismiss(id: number) {
	const state = timers[id];
	if (state?.timer) clearTimeout(state.timer);
	delete timers[id];
	const i = notices.findIndex((x) => x.id === id);
	if (i !== -1) notices.splice(i, 1);
}
