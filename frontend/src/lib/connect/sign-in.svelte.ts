// One sign-in to a connection's app (SYN-982): ask runtara where to send the person, open the
// popup, and wait for the landing page. Shared by Connect and the connection's page.
import { ApiRequestError, core } from '#lib/api/client.js';
import {
	openSignIn,
	openSignInWindow,
	SignInClosedError,
	SignInReplacedError,
	type SignInResult
} from './oauth-popup';

export type SignInPhase = 'idle' | 'starting' | 'signing-in' | 'window-closed';

export class SignInFlow {
	phase = $state<SignInPhase>('idle');
	/** Why the last sign-in did not finish, in words; null when it did, or was stopped. */
	error = $state<string | null>(null);
	/** The last sign-in was stopped (its window closed): nothing went wrong. */
	stopped = $state(false);
	/** The address the app must send people back to, as runtara gave it. */
	redirectUri = $state<string | null>(null);
	private cancelCurrent: (() => void) | null = null;
	private seq = 0;

	get busy(): boolean {
		return this.phase !== 'idle';
	}

	/**
	 * Signs in to `connectionId`'s app; null when it did not finish (see `error`, `stopped`).
	 * `window` is the sign-in window `openSignInWindow` opened at the click, when requests had to
	 * come first; without one it is opened here, so call this from the click itself.
	 */
	async start(connectionId: string, window?: Window | null): Promise<SignInResult | null> {
		const popup = window ?? openSignInWindow();
		this.cancelCurrent?.();
		const mine = ++this.seq;
		this.phase = 'starting';
		this.error = null;
		this.stopped = false;
		try {
			const started = await core.oauthAuthorize(connectionId).catch((e: unknown) => {
				popup?.close();
				throw e;
			});
			this.redirectUri = started.redirectUri;
			if (mine !== this.seq) return null;
			const signIn = openSignIn(started.authorizationUrl, connectionId, {
				window: popup,
				onWaiting: () => {
					if (mine === this.seq) this.phase = 'window-closed';
				}
			});
			this.cancelCurrent = signIn.cancel;
			this.phase = 'signing-in';
			return await signIn.result;
		} catch (e) {
			if (mine !== this.seq) return null;
			if (e instanceof SignInClosedError || e instanceof SignInReplacedError) {
				this.stopped = e instanceof SignInClosedError;
			} else {
				this.error =
					e instanceof ApiRequestError || e instanceof Error
						? e.message
						: 'Signing in did not work.';
			}
			return null;
		} finally {
			if (mine === this.seq) {
				this.cancelCurrent = null;
				this.phase = 'idle';
			}
		}
	}

	/** Stop waiting for the sign-in. */
	cancel(): void {
		this.cancelCurrent?.();
	}
}

export { openSignInWindow };
