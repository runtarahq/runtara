import { describe, expect, it } from 'vitest';
import { signInErrorWords } from './oauth-popup';

describe('oauth-popup', () => {
	it('translates known OAuth callback error codes including account_unresolved', () => {
		expect(signInErrorWords('access_denied')).toBe('Access was not given.');
		expect(signInErrorWords('invalid_state')).toBe('This sign-in expired or was already used.');
		expect(signInErrorWords('invalid_request')).toBe('The app’s answer was incomplete.');
		expect(signInErrorWords('token_exchange_failed')).toBe('The app did not let Runtara in.');
		expect(signInErrorWords('browser_mismatch')).toBe(
			'Finish signing in in the browser you started in.'
		);
		expect(signInErrorWords('account_unresolved')).toBe(
			'The app did not identify the signed-in account.'
		);
		expect(signInErrorWords('something_else')).toBe('Signing in did not work.');
		expect(signInErrorWords(null)).toBe('Signing in did not work.');
	});
});
