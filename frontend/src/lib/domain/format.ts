// Formatting for figures, times and durations. Machine text (times, ids) is shown in mono by the caller.

const nf = new Intl.NumberFormat('en-US');

export function num(n: number): string {
	return nf.format(n);
}

export function plural(n: number, one: string, many = `${one}s`): string {
	return `${num(n)} ${n === 1 ? one : many}`;
}

export function clock(iso: string, timeZone?: string): string {
	return new Intl.DateTimeFormat('en-GB', {
		hour: '2-digit',
		minute: '2-digit',
		timeZone
	}).format(new Date(iso));
}

export function clockSeconds(iso: string, timeZone?: string): string {
	return new Intl.DateTimeFormat('en-GB', {
		hour: '2-digit',
		minute: '2-digit',
		second: '2-digit',
		timeZone
	}).format(new Date(iso));
}

/** "just now", "4 min ago", "2 h ago", "3 days ago". */
export function ago(iso: string, now = Date.now()): string {
	const s = Math.max(0, Math.round((now - new Date(iso).getTime()) / 1000));
	if (s < 45) return 'just now';
	const m = Math.round(s / 60);
	if (m < 60) return `${m} min ago`;
	const h = Math.round(m / 60);
	if (h < 24) return `${h} h ago`;
	const d = Math.round(h / 24);
	return `${d} day${d === 1 ? '' : 's'} ago`;
}

/** "820 ms", "2.4 s", "1 min 12 s". */
export function duration(ms: number | null): string {
	if (ms === null || !Number.isFinite(ms) || ms < 0) return '—';
	if (ms < 1000) return `${Math.round(ms)} ms`;
	if (ms < 10_000) return `${(ms / 1000).toFixed(1)} s`;
	const totalSec = Math.round(ms / 1000);
	if (totalSec < 60) return `${totalSec} s`;
	const m = Math.floor(totalSec / 60);
	const s = totalSec % 60;
	return s ? `${m} min ${s} s` : `${m} min`;
}

export function monogram(name: string): string {
	const words = name.split(/[\s&-]+/).filter(Boolean);
	if (words.length >= 2) return (words[0][0] + words[1][0]).toUpperCase();
	return name.slice(0, 2).replace(/^./, (c) => c.toUpperCase());
}
