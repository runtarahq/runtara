// Who a subject is, by name: the workspace's members (the server keeps them), read once per
// workspace and looked up wherever something says who did it (a run, an answer, a key).
import { management } from '#lib/api/client.js';
import { app } from './app.svelte';
import { session } from './session.svelte';

let cache = $state<{
	tenant: string | null | undefined;
	names: Record<string, string>;
	members: { id: string; name: string | null; email: string }[];
}>({
	tenant: undefined,
	names: {},
	members: []
});
let loadedFor: string | null | undefined;
let loadingFor: string | null | undefined;
let hasLoaded = false;

function load() {
	const tenant = session.tenant;
	if ((hasLoaded && loadedFor === tenant) || loadingFor === tenant) return;
	loadingFor = tenant;
	void management.people().then(
		(p) => {
			if (session.tenant !== tenant) return;
			loadingFor = undefined;
			loadedFor = tenant;
			hasLoaded = true;
			cache = {
				tenant,
				members: p.members.map((m) => ({ id: m.id, name: m.name ?? null, email: m.email })),
				names: Object.fromEntries(p.members.map((m) => [m.id, m.name ?? m.email]))
			};
		},
		() => {
			if (loadingFor === tenant) loadingFor = undefined;
		}
	);
}

/** The name (or email) of the member whose subject is `id`, once the members are read. */
export function personName(id: string | null | undefined): string | null {
	if (!id) return null;
	load();
	if (cache.tenant === session.tenant && cache.names[id]) {
		return cache.names[id];
	}
	if (app.workspace?.me?.id === id && app.workspace.me.name) {
		return app.workspace.me.name;
	}
	if (session.me?.user_id === id) {
		return session.me.name || session.me.email || (id === 'local' ? 'Local User' : null);
	}
	return null;
}

/** Members whose name or email contains `query` (case-insensitive), at most `limit`. */
export function peopleMatching(query: string, limit = 5) {
	load();
	if (cache.tenant !== session.tenant) return [];
	const needle = query.trim().toLowerCase();
	if (!needle) return [];
	return cache.members
		.filter(
			(m) => (m.name ?? '').toLowerCase().includes(needle) || m.email.toLowerCase().includes(needle)
		)
		.slice(0, limit);
}
