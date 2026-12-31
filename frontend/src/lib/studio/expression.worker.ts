/**
 * Runs one compiled expression off the page's thread, so one that does not
 * end can be stopped: the page terminates this worker past its time limit.
 * It says when it has loaded, so its start-up does not count against that limit.
 */
import { runCompiledExpression } from './expression-run';

self.onmessage = async (event: MessageEvent<{ bytes: Uint8Array; input: string }>) => {
	try {
		self.postMessage(await runCompiledExpression(event.data.bytes, event.data.input));
	} catch (error) {
		self.postMessage({ ok: false, error: error instanceof Error ? error.message : String(error) });
	}
};

self.postMessage({ ready: true });
