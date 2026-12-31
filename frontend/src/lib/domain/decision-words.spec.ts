import { describe, expect, it } from 'vitest';
import { answerWords, factLabel, factParts, factValue, questionTitle } from './decision-words';

describe('decision words', () => {
	it('puts fact keys in words and figures with separators', () => {
		expect(factLabel('currentLimit')).toBe('Current limit');
		expect(factLabel('requested_limit')).toBe('Requested limit');
		expect(factLabel('customer')).toBe('Customer');
		expect(factLabel('Order total')).toBe('Order total');
		expect(factValue('250000')).toBe('250,000');
		expect(factValue('513000.5')).toBe('513,000.5');
		expect(factValue('42')).toBe('42');
		expect(factValue('SO-24101')).toBe('SO-24101');
	});

	it('never titles a question "Unnamed"', () => {
		expect(
			questionTitle({
				question: 'Unnamed',
				questionKey: 'wf_1/credit_limit_increase',
				workflowName: 'Approve credit'
			})
		).toBe('Credit limit increase');
		expect(questionTitle({ question: 'Unnamed', workflowName: 'Approve credit' })).toBe(
			'Approve credit'
		);
		expect(questionTitle({ question: 'Ship it?', workflowName: 'X' })).toBe('Ship it?');
	});

	it('says what an answer was, and why', () => {
		const at = '2026-12-01T12:00:00Z';
		expect(
			answerWords({
				value: { decision: 'reject', reason: 'Over the limit' },
				label: 'Answered',
				note: null,
				by: 'u1',
				at
			})
		).toEqual({ label: 'Reject', note: 'Over the limit' });
		expect(
			answerWords({ value: { decision: 'approve' }, label: 'Approved', note: 'ok', by: 'u1', at })
		).toEqual({ label: 'Approved', note: 'ok' });
	});

	it('linkifies http and https URLs in facts while keeping non-http schemes plain text', () => {
		expect(factParts('https://odoo.example/web#id=42&model=sale.order')).toEqual([
			{
				text: 'https://odoo.example/web#id=42&model=sale.order',
				href: 'https://odoo.example/web#id=42&model=sale.order'
			}
		]);
		expect(factParts('See order (https://shop.example/orders/42).')).toEqual([
			{ text: 'See order (', href: null },
			{ text: 'https://shop.example/orders/42', href: 'https://shop.example/orders/42' },
			{ text: ').', href: null }
		]);
		expect(factParts('http://internal.local/doc?a=1&b=(2)')).toEqual([
			{
				text: 'http://internal.local/doc?a=1&b=(2)',
				href: 'http://internal.local/doc?a=1&b=(2)'
			}
		]);
		expect(factParts('javascript:alert(1)')).toEqual([{ text: 'javascript:alert(1)', href: null }]);
		expect(factParts('data:text/html,<script>alert(1)</script>')).toEqual([
			{ text: 'data:text/html,<script>alert(1)</script>', href: null }
		]);
		expect(factParts('Plain value')).toEqual([{ text: 'Plain value', href: null }]);
	});
});
