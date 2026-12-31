// A small Server-Sent Events parser (WHATWG event stream format), fed with text chunks.

export interface SseMessage {
	id: string | null;
	event: string;
	data: string;
}

export interface SseParser {
	/** Feeds a chunk; calls back for each complete message, comment and retry. */
	push(chunk: string): void;
}

export function createSseParser(handlers: {
	onMessage(m: SseMessage): void;
	onComment?(text: string): void;
	onRetry?(ms: number): void;
}): SseParser {
	let buffer = '';
	let id: string | null = null;
	let event = '';
	let data: string[] = [];

	const dispatch = () => {
		if (data.length) handlers.onMessage({ id, event: event || 'message', data: data.join('\n') });
		event = '';
		data = [];
	};

	const line = (l: string) => {
		if (l === '') return dispatch();
		if (l.startsWith(':')) return handlers.onComment?.(l.slice(1).trim());
		const i = l.indexOf(':');
		const field = i === -1 ? l : l.slice(0, i);
		let value = i === -1 ? '' : l.slice(i + 1);
		if (value.startsWith(' ')) value = value.slice(1);
		if (field === 'data') data.push(value);
		else if (field === 'event') event = value;
		else if (field === 'id') id = value;
		else if (field === 'retry' && /^\d+$/.test(value)) handlers.onRetry?.(Number(value));
	};

	return {
		push(chunk) {
			buffer += chunk;
			let nl: number;
			while ((nl = buffer.search(/\r\n|\r|\n/)) !== -1) {
				const l = buffer.slice(0, nl);
				const len = buffer[nl] === '\r' && buffer[nl + 1] === '\n' ? 2 : 1;
				buffer = buffer.slice(nl + len);
				line(l);
			}
		}
	};
}
