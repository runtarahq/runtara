import { describe, expect, it } from 'vitest';
import { legacyUiRedirectTarget } from './redirect';

describe('legacy /ui redirect (SYN-967)', () => {
	it('maps /ui and /ui/ to /', () => {
		expect(legacyUiRedirectTarget('', new URL('http://localhost/ui'))).toBe('/');
		expect(legacyUiRedirectTarget('/', new URL('http://localhost/ui/'))).toBe('/');
	});

	it('preserves subpaths, query strings, and hashes', () => {
		expect(
			legacyUiRedirectTarget('activity', new URL('http://localhost/ui/activity?status=failed#top'))
		).toBe('/activity?status=failed#top');
	});

	it('prevents protocol-relative open redirects', () => {
		expect(
			legacyUiRedirectTarget('//evil.example/phish', new URL('http://localhost/ui//evil'))
		).toBe('/evil.example/phish');
	});
});
