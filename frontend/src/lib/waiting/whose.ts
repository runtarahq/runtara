// Whose questions a waiting page shows: the person's (`me`), their teams' (`team`: the spaces
// they work in and below), or everyone's in the workspace (`all`). Kept in the address.

export type Whose = 'me' | 'team' | 'all';

export function whoseFrom(params: { get(name: string): string | null }): Whose {
	if (params.get('everyone') === '1') return 'all';
	return params.get('team') === '1' ? 'team' : 'me';
}

/** The address query for `w`: '' for me. */
export function whoseQuery(w: Whose): string {
	return w === 'team' ? '?team=1' : w === 'all' ? '?everyone=1' : '';
}

/** Set `w` on a URL being built. */
export function setWhose(u: URL, w: Whose) {
	u.searchParams.delete('team');
	u.searchParams.delete('everyone');
	if (w === 'team') u.searchParams.set('team', '1');
	if (w === 'all') u.searchParams.set('everyone', '1');
}

/** The live topic for `w`. */
export function whoseTopic(w: Whose): Whose {
	return w;
}

export function whoseHeading(w: Whose): string {
	return w === 'me'
		? 'Waiting on me'
		: w === 'team'
			? 'Waiting on my teams'
			: 'Waiting on everyone';
}

export function nothingWaiting(w: Whose): string {
	return w === 'me'
		? 'Nothing is waiting on you.'
		: w === 'team'
			? 'Nothing is waiting on your teams.'
			: 'Nothing is waiting on anyone.';
}

export function nothingElseWaiting(w: Whose): string {
	return w === 'me'
		? 'Nothing else is waiting on you.'
		: w === 'team'
			? 'Nothing else is waiting on your teams.'
			: 'Nothing else is waiting on anyone.';
}

export function waitsOn(w: Whose): string {
	return w === 'me' ? 'waits on you' : w === 'team' ? 'waits on your teams' : 'waits on someone';
}

/** The Whose control's options, with counts where the server gives them. */
export function whoseOptions(counts: { me: number; team: number; all?: number } | undefined) {
	return [
		{ value: 'me' as Whose, label: `Me · ${counts?.me ?? 0}` },
		{ value: 'team' as Whose, label: `My teams · ${counts?.team ?? 0}` },
		{
			value: 'all' as Whose,
			label: counts?.all === undefined ? 'Everyone' : `Everyone · ${counts.all}`
		}
	];
}
