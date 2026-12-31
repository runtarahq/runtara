import { describe, expect, it } from 'vitest';
import {
	branchWords,
	durationWords,
	kindWords,
	returnsWords,
	sentenceCase,
	stepName
} from './words';

describe('studio words', () => {
	it('names kinds as spec 15 does', () => {
		expect(kindWords('Agent')).toBe('App step');
		expect(kindWords('WaitForSignal')).toBe('Wait for a signal');
		expect(kindWords('Case')).toBe('Route by value');
		expect(kindWords('SomethingNew')).toBe('Something new');
	});

	it('turns ids into sentence case and keeps acronyms', () => {
		expect(sentenceCase('log-stock-check')).toBe('Log stock check');
		expect(sentenceCase('sendSlackMessage')).toBe('Send slack message');
		expect(sentenceCase('fetch_SKU_list')).toBe('Fetch SKU list');
		expect(sentenceCase('')).toBe('');
		// Known words keep their spelling (SYN-975).
		expect(sentenceCase('openai_api_key')).toBe('OpenAI API key');
		expect(sentenceCase('aws_credentials')).toBe('AWS credentials');
		expect(sentenceCase('http_request')).toBe('HTTP request');
	});

	it('prefers what the author wrote, then the id, then the kind', () => {
		expect(stepName({ id: 'log-a', label: 'Tell the team', kind: 'Log' })).toBe('Tell the team');
		expect(stepName({ id: 'log-stock-check', label: 'log-stock-check', kind: 'Log' })).toBe(
			'Log stock check'
		);
		expect(stepName({ id: 'merge:1', label: '', kind: 'Merge' })).toBe('Join');
		expect(stepName({ id: 'try-1', label: 'try-1', kind: 'Try' })).toBe('If it fails');
		expect(stepName({ id: 'try-1', label: 'Try / Catch', kind: 'Try', named: false })).toBe(
			'If it fails'
		);
		expect(stepName({ id: 'finish', label: 'Output', kind: 'Finish' })).toBe('Output');
		expect(stepName({ id: 'finish', label: '', kind: 'Finish' })).toBe('Done');
	});

	it('words branch pills, durations and returned fields', () => {
		expect(branchWords('true')).toBe('Yes');
		expect(branchWords('else')).toBe('No');
		expect(branchWords(':default')).toBe('Otherwise');
		expect(branchWords(':approved')).toBe('approved');
		expect(durationWords(300_000)).toBe('5 minutes');
		expect(durationWords(1500)).toBe('1.5 seconds');
		expect(durationWords(60_000)).toBe('1 minute');
		expect(durationWords(250)).toBe('250 ms');
		expect(returnsWords([])).toBe('returns nothing');
		expect(returnsWords(['sku', 'status'])).toBe('returns sku, status');
		expect(returnsWords(['a', 'b', 'c', 'd'])).toBe('returns a, b, c +1');
	});
});
