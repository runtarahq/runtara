// The space tree and membership rules (02, 13-api.md 1.2–1.3).
import type { Dimension, Id, Scope, Space } from '#lib/api/types.js';

export interface Tagged {
	spaceId: Id;
	tags: Id[];
}

export class SpaceTree {
	readonly byId = new Map<Id, Space>();
	readonly children = new Map<Id, Space[]>();
	readonly top: Space;
	private ancestorsCache = new Map<Id, Id[]>();

	constructor(
		readonly spaces: Space[],
		readonly dimensions: Dimension[]
	) {
		for (const s of spaces) this.byId.set(s.id, s);
		for (const s of spaces) {
			if (s.parentId) {
				const list = this.children.get(s.parentId) ?? [];
				list.push(s);
				this.children.set(s.parentId, list);
			}
		}
		// Siblings keep the order they were made in ("Content, Paid, Lifecycle", 05).
		const top = spaces.find((s) => s.parentId === null);
		if (!top) throw new Error('A workspace needs a top space');
		this.top = top;
	}

	get(id: Id): Space | undefined {
		return this.byId.get(id);
	}

	childrenOf(id: Id): Space[] {
		return this.children.get(id) ?? [];
	}

	/** Children of the top space in one dimension, or of any other space. */
	childrenIn(id: Id, dimensionId: Id | null): Space[] {
		const list = this.childrenOf(id);
		return dimensionId ? list.filter((s) => s.dimensionId === dimensionId) : list;
	}

	/** Self first, then parent, up to the top space. */
	ancestorsAndSelf(id: Id): Id[] {
		const cached = this.ancestorsCache.get(id);
		if (cached) return cached;
		const out: Id[] = [];
		const seen = new Set<Id>();
		let cur = this.byId.get(id);
		while (cur && !seen.has(cur.id)) {
			seen.add(cur.id);
			out.push(cur.id);
			cur = cur.parentId ? this.byId.get(cur.parentId) : undefined;
		}
		this.ancestorsCache.set(id, out);
		return out;
	}

	/** True when `id` is `root` or inside it. */
	within(id: Id, root: Id): boolean {
		return this.ancestorsAndSelf(id).includes(root);
	}

	descendantsAndSelf(id: Id): Space[] {
		const out: Space[] = [];
		const seen = new Set<Id>();
		const walk = (s: Space) => {
			if (seen.has(s.id)) return;
			seen.add(s.id);
			out.push(s);
			for (const c of this.childrenOf(s.id)) walk(c);
		};
		const s = this.byId.get(id);
		if (s) walk(s);
		return out;
	}

	dimension(id: Id | null): Dimension | undefined {
		return id ? this.dimensions.find((d) => d.id === id) : undefined;
	}

	firstDimension(): Dimension | undefined {
		return this.dimensions.find((d) => d.position === 0);
	}

	/** The other dimension than this space's, for cuts (07). */
	otherDimension(spaceId: Id): Dimension | undefined {
		const s = this.byId.get(spaceId);
		if (!s || s.dimensionId === null) return undefined;
		return this.dimensions.find((d) => d.id !== s.dimensionId);
	}

	/** Names below `scopeId` down to `id`, joined with " › " ("Paid › Search"); "" when id is the scope. */
	pathBelow(id: Id, scopeId: Id): string {
		const chain = this.ancestorsAndSelf(id);
		const idx = chain.indexOf(scopeId);
		const below = (idx === -1 ? chain.slice(0, -1) : chain.slice(0, idx)).reverse();
		return below.map((x) => this.byId.get(x)?.name ?? '').join(' › ');
	}

	/** Full path below the top space ("Finance › Payables"). */
	fullPath(id: Id): string {
		return this.pathBelow(id, this.top.id);
	}

	/** Slugs from the top space down, for URLs: /s/finance/payables. */
	slugPath(id: Id): string[] {
		return this.ancestorsAndSelf(id)
			.slice(0, -1)
			.reverse()
			.map((x) => this.byId.get(x)?.slug ?? '');
	}

	/** Resolves /s/<slug>/<slug> to a space. */
	bySlugPath(slugs: string[]): Space | undefined {
		let cur: Space | undefined = this.top;
		for (const slug of slugs) {
			cur = cur ? this.childrenOf(cur.id).find((c) => c.slug === slug) : undefined;
			if (!cur) return undefined;
		}
		return cur;
	}

	/** A thing belongs to a space when its home or one of its tags is inside it. */
	belongs(item: Tagged, spaceId: Id): boolean {
		if (this.within(item.spaceId, spaceId)) return true;
		return item.tags.some((t) => this.within(t, spaceId));
	}

	inScope(item: Tagged, scope: Scope): boolean {
		if (!this.belongs(item, scope.spaceId)) return false;
		return scope.cut ? this.belongs(item, scope.cut) : true;
	}

	/** A thing has no value of a dimension: the "No region" row (07). */
	hasNoValueOf(item: Tagged, dimensionId: Id): boolean {
		const inDim = (id: Id) => this.byId.get(id)?.dimensionId === dimensionId;
		return !inDim(item.spaceId) && !item.tags.some(inDim);
	}
}

export function slugify(name: string): string {
	return (
		name
			.toLowerCase()
			.normalize('NFKD')
			.replace(/[̀-ͯ]/g, '')
			.replace(/[^a-z0-9]+/g, '-')
			.replace(/^-+|-+$/g, '') || 'space'
	);
}
