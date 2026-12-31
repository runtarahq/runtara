// Which connections an app step can use: those of the step's own app. A connection's `app` is
// its integration id or that integration's name (as Connect matches them), so both are tried.
import type { ConnectionSummary, ConnectionType, ConnectionTypeRef } from '#lib/api/types.js';

export interface StepConnectionNeeds {
	/** The app's integration ids, from the catalog (`integrationIds`). */
	integrationIds?: readonly string[];
	/**
	 * The connection types the chosen action takes, as runtara lists them (`connectionTypes`):
	 * when given, they are the ones offered, in place of the app's.
	 */
	connectionTypes?: readonly ConnectionTypeRef[];
	/** The connection types the workspace can connect, to match names as well as ids. */
	types?: readonly ConnectionType[];
	/** The app's own name, said when no connection type names it. */
	appName?: string;
}

export interface StepConnectionChoice {
	/** The connections to offer, or every connection when the step's kinds aren't known. */
	connections: ConnectionSummary[];
	/** True when the list is narrowed to the step's app. */
	filtered: boolean;
	/** The integration to connect when there is none yet: its id and name. */
	connect: { integrationId: string; name: string } | null;
}

const norm = (s: string) => s.trim().toLowerCase();

/** The integration ids the step takes, in order, without repeats. */
export function stepIntegrationIds(needs: StepConnectionNeeds): string[] {
	const ids = needs.connectionTypes?.length
		? needs.connectionTypes.map((t) => t.integrationId)
		: (needs.integrationIds ?? []);
	const seen = new Set<string>();
	const out: string[] = [];
	for (const id of ids) {
		const k = norm(id);
		if (k && !seen.has(k)) {
			seen.add(k);
			out.push(id.trim());
		}
	}
	return out;
}

export function stepConnectionChoice(
	all: readonly ConnectionSummary[],
	needs: StepConnectionNeeds
): StepConnectionChoice {
	const ids = stepIntegrationIds(needs);
	if (ids.length === 0) return { connections: [...all], filtered: false, connect: null };

	const idSet = new Set(ids.map(norm));
	const names = new Set(idSet);
	const known = [...(needs.connectionTypes ?? []), ...(needs.types ?? [])];
	for (const t of known) {
		if (idSet.has(norm(t.integrationId))) names.add(norm(t.displayName));
	}
	const first = ids[0];
	const firstType = known.find((t) => norm(t.integrationId) === norm(first));
	return {
		connections: all.filter((c) => names.has(norm(c.app))),
		filtered: true,
		connect: {
			integrationId: firstType?.integrationId ?? first,
			name: firstType?.displayName ?? needs.appName ?? first
		}
	};
}
