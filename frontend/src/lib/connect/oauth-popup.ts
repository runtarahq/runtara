// Signing in to an app in a popup (SYN-982). runtara's OAuth callback sends the popup to the
// console's landing page (static/oauth-complete.js), which reports the outcome on a
// BroadcastChannel and to window.opener; this waits for it. Ported from the console before the
// SvelteKit rewrite, keeping its channel, message and flow-id contract.

export interface SignInResult {
	connectionId: string;
	/** Signed in, but waiting for a member to confirm it in the console. */
	pending: boolean;
}

/** The sign-in window was closed before the app sent the person back. */
export class SignInClosedError extends Error {
	constructor() {
		super('The sign-in window was closed before it finished.');
		this.name = 'SignInClosedError';
	}
}

/** Another sign-in took the popup over before this one finished. */
export class SignInReplacedError extends Error {
	constructor() {
		super('Another sign-in replaced this one before it finished.');
		this.name = 'SignInReplacedError';
	}
}

/** The landing page's channel and message (static/oauth-complete.js). */
export const OAUTH_CHANNEL = 'runtara-oauth';
const FLOW_KEY = 'runtara-oauth-flow';

// How often to check whether the popup was closed.
const CLOSED_POLL_MS = 500;
// The landing page reports around the time it closes the popup: wait this long after a close
// before reading it as one.
const CLOSED_GRACE_MS = 1500;
// An app's page with Cross-Origin-Opener-Policy cuts the popup off, and the browser then reports
// it closed while the person is still signing in; the landing page's broadcast still arrives.
// Keep waiting this long after a close; the person can stop waiting.
const WAIT_AFTER_CLOSE_MS = 120_000;
// A popup that neither finishes nor closes.
const TIMEOUT_MS = 300_000;

const ERRORS: Record<string, string> = {
	access_denied: 'Access was not given.',
	invalid_state: 'This sign-in expired or was already used.',
	invalid_request: 'The app’s answer was incomplete.',
	token_exchange_failed: 'The app did not let Runtara in.',
	browser_mismatch: 'Finish signing in in the browser you started in.',
	account_unresolved: 'The app did not identify the signed-in account.'
};

/** A failure the landing page reported, in words. */
export function signInErrorWords(code: unknown): string {
	if (typeof code !== 'string' || !code) return 'Signing in did not work.';
	return ERRORS[code] ?? 'Signing in did not work.';
}

export interface SignIn {
	/** Settles when the landing page reports, the window is closed, or it times out. */
	result: Promise<SignInResult>;
	/** Stop waiting: `result` rejects with SignInClosedError. */
	cancel: () => void;
}

let current: { popup: Window; supersede: () => void } | null = null;

const WINDOW_NAME = 'runtara-sign-in';
const WINDOW_FEATURES = 'width=600,height=700';

/**
 * Opens the sign-in window, empty, while the click that asked for it still counts: a window
 * opened after the requests that come first would be blocked. Null when it was blocked anyway.
 */
export function openSignInWindow(): Window | null {
	return window.open('about:blank', WINDOW_NAME, WINDOW_FEATURES);
}

/**
 * Opens `authorizationUrl` in the sign-in popup and waits for the landing page. `onWaiting` is
 * called once the window looks closed while a report could still come (see WAIT_AFTER_CLOSE_MS).
 */
export function openSignIn(
	authorizationUrl: string,
	connectionId: string,
	opts: { onWaiting?: () => void; window?: Window | null } = {}
): SignIn {
	// The previous sign-in loses the popup: settle it.
	const previous = current;
	previous?.supersede();
	// A reused window keeps the copy of sessionStorage from when it was first opened, with the
	// old flow's id: open a new one.
	if (previous && previous.popup !== opts.window && !previous.popup.closed) previous.popup.close();

	const flow =
		typeof crypto.randomUUID === 'function' ? crypto.randomUUID() : String(Math.random());
	try {
		sessionStorage.setItem(FLOW_KEY, flow);
	} catch {
		// No sessionStorage: a failure is then told apart by the checks below.
	}

	let cancel: () => void = () => {};
	const result = new Promise<SignInResult>((resolve, reject) => {
		const given = opts.window && !opts.window.closed ? opts.window : null;
		if (given) given.location.href = authorizationUrl;
		const popup = given ?? window.open(authorizationUrl, WINDOW_NAME, WINDOW_FEATURES);
		if (!popup) {
			reject(new Error('The sign-in window was blocked. Allow pop-ups for Runtara and try again.'));
			return;
		}
		let settled = false;
		let graceTimer: ReturnType<typeof setTimeout> | undefined;
		let waitTimer: ReturnType<typeof setTimeout> | undefined;
		const channel =
			typeof BroadcastChannel === 'undefined' ? null : new BroadcastChannel(OAUTH_CHANNEL);

		const settle = (fn: () => void) => {
			if (settled) return;
			settled = true;
			window.removeEventListener('message', onMessage);
			channel?.close();
			clearInterval(closedPoll);
			clearTimeout(timeout);
			clearTimeout(graceTimer);
			clearTimeout(waitTimer);
			if (current?.popup === popup) current = null;
			fn();
		};

		const onResult = (data: unknown, fromThisPopup: boolean) => {
			const r = data as {
				type?: string;
				flow?: string;
				success?: boolean;
				pending?: boolean;
				connectionId?: string;
				error?: string;
			} | null;
			if (r?.type !== 'oauth-complete') return;
			if (r.success) {
				// Another tab's sign-in, for another connection, is not this one.
				if (r.connectionId && r.connectionId !== connectionId) return;
				settle(() => resolve({ connectionId, pending: !!r.pending }));
				return;
			}
			// A failure names no connection, and over the channel it reaches every tab: take it
			// only from this popup, or when it carries this flow's id.
			if (fromThisPopup || r.flow === flow || r.connectionId === connectionId) {
				settle(() => reject(new Error(signInErrorWords(r.error))));
			}
		};
		const onMessage = (event: MessageEvent) => {
			// The landing page is on the console's origin: anything else is not it.
			if (event.origin !== window.location.origin) return;
			onResult(event.data, event.source === popup);
		};
		window.addEventListener('message', onMessage);
		if (channel) channel.onmessage = (event) => onResult(event.data, false);

		const abandon = () => settle(() => reject(new SignInClosedError()));
		cancel = abandon;
		current = {
			popup,
			supersede: () => settle(() => reject(new SignInReplacedError()))
		};

		const closedPoll = setInterval(() => {
			if (settled || !popup.closed || graceTimer) return;
			graceTimer = setTimeout(() => {
				// Only the opener could bring the result, and it is gone.
				if (!channel) {
					abandon();
					return;
				}
				opts.onWaiting?.();
				waitTimer = setTimeout(abandon, WAIT_AFTER_CLOSE_MS);
			}, CLOSED_GRACE_MS);
		}, CLOSED_POLL_MS);

		const timeout = setTimeout(() => {
			if (!popup.closed) popup.close();
			settle(() => reject(new Error('Signing in took too long. Try again.')));
		}, TIMEOUT_MS);
	});
	return { result, cancel: () => cancel() };
}
