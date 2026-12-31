/**
 * Runs a pure expression compiled by runtara (`compileExpression` of
 * runtara-validation-wasm): a core module with no imports that exports
 * `memory`, `alloc(len) -> ptr` and `evaluate(ptr, len) -> record`. The input
 * is the JSON `{data, variables, run, bindings}`; the record is three
 * little-endian u32 words: 1 when it completed, and where and how long the
 * JSON result (or the reason it failed) is. Shared by the worker that runs it
 * in the browser and by runs in Node (tests).
 */
export type ExpressionRun = { ok: true; value: unknown } | { ok: false; error: string };

export async function runCompiledExpression(
	bytes: Uint8Array,
	input: string
): Promise<ExpressionRun> {
	const module = await WebAssembly.compile(bytes as BufferSource);
	const instance = await WebAssembly.instantiate(module, {});
	const exports = instance.exports as {
		memory: WebAssembly.Memory;
		alloc: (len: number) => number;
		evaluate: (ptr: number, len: number) => number;
	};
	const encoded = new TextEncoder().encode(input);
	const at = exports.alloc(encoded.length);
	new Uint8Array(exports.memory.buffer, at, encoded.length).set(encoded);
	const record = exports.evaluate(at, encoded.length);
	const words = new DataView(exports.memory.buffer, record, 12);
	const completed = words.getUint32(0, true) === 1;
	const ptr = words.getUint32(4, true);
	const len = words.getUint32(8, true);
	const text = new TextDecoder().decode(new Uint8Array(exports.memory.buffer, ptr, len));
	if (!completed) return { ok: false, error: text };
	try {
		return { ok: true, value: JSON.parse(text) };
	} catch {
		return { ok: false, error: `the result is not JSON: ${text}` };
	}
}
