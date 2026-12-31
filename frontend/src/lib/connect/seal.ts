// Sealing a connection's secrets in the browser (13, "Connecting an app"). Secrets are
// sealed under the server's offer before they are sent and are never sent readable.
// The sealer is seal's WebAssembly build (seal-wasm), loaded on first use; the mock
// server installs a stand-in, since its offers are not real keys.
import type { SealOffer } from '#lib/api/types.js';

export type Sealer = (
	offer: SealOffer,
	secrets: Record<string, string>
) => Promise<Record<string, unknown>>;

const wasm: Sealer = async (offer, secrets) =>
	(await import('./seal-wasm')).wasmSeal(offer, secrets);
let sealer: Sealer = wasm;

export function installSealer(s: Sealer): void {
	sealer = s;
}

export async function sealSecrets(
	offer: SealOffer,
	secrets: Record<string, string>
): Promise<Record<string, unknown>> {
	return sealer(offer, secrets);
}
