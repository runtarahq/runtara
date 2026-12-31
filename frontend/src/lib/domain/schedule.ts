// A cron schedule in words, for the common shapes; anything else is shown as written.

const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

const two = (n: string) => n.padStart(2, '0');

const intIn = (s: string, lo: number, hi: number): number | null => {
	if (!/^\d+$/.test(s)) return null;
	const n = Number(s);
	return n >= lo && n <= hi ? n : null;
};

/** "Every day at 06:00 UTC", "Weekdays at 06:00 UTC", "Every 15 minutes"; null if not understood. */
export function cronWords(expression: string, timeZone = 'UTC'): string | null {
	const parts = expression.trim().split(/\s+/);
	// Six parts carry seconds first; the words are the same.
	const [min, hour, dom, mon, dow] = parts.length === 6 ? parts.slice(1) : parts;
	if (parts.length < 5 || parts.length > 6) return null;
	const zone = timeZone ? ` ${timeZone}` : '';
	const step = /^\*\/(\d+)$/;
	const minVal = intIn(min, 0, 59);
	const hourVal = intIn(hour, 0, 23);
	if (dom === '*' && mon === '*' && dow === '*') {
		if (hour === '*' && step.test(min)) {
			const n = Number(min.match(step)![1]);
			if (n < 1 || n > 59) return null;
			return n === 1 ? 'Every minute' : `Every ${n} minutes`;
		}
		if (hour === '*' && minVal !== null)
			return minVal === 0 ? 'Every hour' : `Every hour at ${two(String(minVal))} past`;
		if (step.test(hour) && minVal !== null) {
			const n = Number(hour.match(step)![1]);
			if (n < 1 || n > 23) return null;
			const base = n === 1 ? 'Every hour' : `Every ${n} hours`;
			return minVal === 0 ? base : `${base} at ${two(String(minVal))} past`;
		}
	}
	if (minVal === null || hourVal === null || mon !== '*') return null;
	const at = `${two(String(hourVal))}:${two(String(minVal))}${zone}`;
	if (dom === '*' && dow === '*') return `Every day at ${at}`;
	if (dom === '*' && (dow === '1-5' || dow === 'MON-FRI')) return `Weekdays at ${at}`;
	if (dom === '*' && /^[0-7]$/.test(dow)) return `Every ${DAYS[Number(dow) % 7]} at ${at}`;
	const domVal = intIn(dom, 1, 31);
	if (dow === '*' && domVal !== null) return `On day ${domVal} of every month at ${at}`;
	return null;
}
