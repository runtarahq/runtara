// seal's sealer (seal-wasm), as today's console uses it: seals a JSON object of secrets
// under the server's offer. It can seal but never open.
import initSeal, { seal } from 'seal-wasm/web';
import sealWasmUrl from 'seal-wasm/web/seal_format_bg.wasm?url';
import type { SealOffer } from '#lib/api/types.js';

let initPromise: Promise<unknown> | null = null;

/** Loads the sealer once; a failed load is tried again on the next call. */
function ensureLoaded(): Promise<unknown> {
	initPromise ??= initSeal({ module_or_path: sealWasmUrl }).catch((error: unknown) => {
		initPromise = null;
		throw error;
	});
	return initPromise;
}

/**
 * Seals `secrets` as one JSON object and returns the envelope. The bytes are overwritten
 * afterwards. Throws if the sealer does not load or refuses the offer; seal's errors
 * never include a value.
 */
export async function wasmSeal(
	offer: SealOffer,
	secrets: Record<string, string>
): Promise<Record<string, unknown>> {
	await ensureLoaded();
	const bytes = new TextEncoder().encode(JSON.stringify(secrets));
	try {
		return JSON.parse(
			seal(
				offer.public_key,
				offer.kid,
				offer.keyset,
				offer.item,
				offer.field,
				bytes,
				JSON.stringify(offer.policy)
			)
		) as Record<string, unknown>;
	} finally {
		bytes.fill(0);
	}
}
