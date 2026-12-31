// The connections a run's `connection` inputs can take: every one in the workspace, each with
// its integration id when the catalog names it, so an input's `integration` can narrow them.
import { core } from '#lib/api/client.js';
import type { SchemaField } from '#lib/api/types.js';

/** A connection a `connection` input can offer. */
export interface ConnectionOption {
	id: string;
	title: string;
	/** The app's name, as Library shows it. */
	app: string;
	/** Its integration id, when known: a field's `integration` names one. */
	integrationId?: string;
}

/** Whether any field, inside objects and lists too, takes a connection. */
export function usesConnections(schema: Record<string, SchemaField>): boolean {
	return Object.values(schema).some(
		(f) =>
			f.type === 'connection' ||
			(!!f.properties && usesConnections(f.properties)) ||
			(!!f.items && usesConnections({ item: f.items }))
	);
}

/** Every connection in the workspace under `topSpaceId`. */
export async function loadConnectionOptions(topSpaceId: string): Promise<ConnectionOption[]> {
	const [c, t] = await Promise.all([
		core.connections({ spaceId: topSpaceId, deep: true, size: 200 }),
		core.connectionTypes().catch(() => null)
	]);
	const ids = new Map(
		(t?.connectionTypes ?? []).map((x) => [x.displayName, x.integrationId] as const)
	);
	return c.data.content.map((x) => ({
		id: x.id,
		title: x.title,
		app: x.app,
		integrationId: ids.get(x.app) ?? x.app
	}));
}

/** Moves focus to the first field with a problem (`path` as run-inputs keys it). */
export function focusFirstProblem(path: string): void {
	queueMicrotask(() =>
		document
			.querySelector<HTMLElement>(
				`[data-path="${CSS.escape(path)}"] :is(input, select, textarea, button)`
			)
			?.focus()
	);
}
