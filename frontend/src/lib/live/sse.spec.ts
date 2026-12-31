import { describe, expect, it } from 'vitest';
import { createSseParser, type SseMessage } from './sse';

describe('SSE parser', () => {
	it('reads messages split across chunks, with ids, events, comments and retry', () => {
		const got: SseMessage[] = [];
		const comments: string[] = [];
		let retry = 0;
		const p = createSseParser({
			onMessage: (m) => got.push(m),
			onComment: (c) => comments.push(c),
			onRetry: (r) => (retry = r)
		});
		p.push('retry: 2000\n\n: ping\n\nid: 0001\nevent: run.started\nda');
		p.push('ta: {"a":1}\n\n');
		p.push('data: line one\r\ndata: line two\r\n\r\n');
		expect(retry).toBe(2000);
		expect(comments).toEqual(['ping']);
		expect(got).toEqual([
			{ id: '0001', event: 'run.started', data: '{"a":1}' },
			{ id: '0001', event: 'message', data: 'line one\nline two' }
		]);
	});
});
