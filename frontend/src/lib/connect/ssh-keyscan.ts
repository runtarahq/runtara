import { ApiRequestError, core } from '#lib/api/client.js';
import type { SshKeyscanKey } from '#lib/api/types.js';

export function parseHostKeyLines(raw: string): string[] {
	return raw
		.split(/\r?\n/)
		.map((line) => line.trim())
		.filter(Boolean);
}

export function normalizeSshPort(port: unknown): number {
	const portNum = Number(port);
	return Number.isInteger(portNum) && portNum > 0 && portNum <= 65535 ? portNum : 22;
}

export function appendTrustedHostKey(current: string, publicKey: string): string {
	const existing = parseHostKeyLines(current);
	if (existing.includes(publicKey)) return current;
	return [...existing, publicKey].join('\n');
}

export async function fetchSshHostKeys(
	host: string,
	port: unknown
): Promise<{ keys: SshKeyscanKey[]; error: string | null }> {
	const trimmedHost = host.trim();
	if (!trimmedHost) return { keys: [], error: null };
	try {
		const res = await core.sshKeyscan({
			host: trimmedHost,
			port: normalizeSshPort(port)
		});
		return {
			keys: res.keys,
			error: res.keys.length ? null : 'No SSH host keys were returned by that server.'
		};
	} catch (err) {
		return {
			keys: [],
			error:
				err instanceof ApiRequestError ? err.message : 'Could not scan host key from that server.'
		};
	}
}
