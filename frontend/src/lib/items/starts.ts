// What a workflow's start (a trigger) says about itself, and how a schedule is edited.
import type { InvocationTrigger, RunPermissions } from '#lib/api/types.js';
import { cronWords } from '#lib/domain/schedule.js';

export type StartKind = 'request' | 'schedule' | 'email' | 'app';

export function startKind(t: Pick<InvocationTrigger, 'trigger_type'>): StartKind {
	switch (t.trigger_type) {
		case 'CRON':
			return 'schedule';
		case 'EMAIL':
			return 'email';
		case 'APPLICATION':
			return 'app';
		default:
			return 'request';
	}
}

export const KIND_LABEL: Record<StartKind, string> = {
	request: 'Request',
	schedule: 'Schedule',
	email: 'Email',
	app: 'App'
};

export interface ScheduleConfig {
	expression: string;
	timezone: string;
}

export function scheduleOf(t: Pick<InvocationTrigger, 'configuration'>, fallbackZone: string) {
	const cfg = (t.configuration ?? {}) as Record<string, unknown>;
	return {
		expression: typeof cfg.expression === 'string' ? cfg.expression : '',
		timezone: typeof cfg.timezone === 'string' && cfg.timezone ? cfg.timezone : fallbackZone
	} satisfies ScheduleConfig;
}

/** Whether the run waits and answers the sender with its result. */
export function answersWithResult(t: Pick<InvocationTrigger, 'configuration'>): boolean {
	return ((t.configuration ?? {}) as Record<string, unknown>).synchronous === true;
}

/** The connection a request start checks its webhooks against, if any. */
export function checkedBy(t: Pick<InvocationTrigger, 'configuration'>): string | null {
	const id = ((t.configuration ?? {}) as Record<string, unknown>).connection_id;
	return typeof id === 'string' && id ? id : null;
}

/** The optional run label template configured on an HTTP request start. */
export function runLabelTemplate(t: Pick<InvocationTrigger, 'configuration'>): string {
	const tpl = ((t.configuration ?? {}) as Record<string, unknown>).run_label_template;
	return typeof tpl === 'string' ? tpl : '';
}

/** Optional narrowed run permissions configured on any start. */
export function permissionsOf(t: Pick<InvocationTrigger, 'configuration'>): RunPermissions | null {
	const cfg = t.configuration as { permissions?: RunPermissions | null } | null | undefined;
	const perms = cfg?.permissions;
	if (!perms || typeof perms !== 'object' || Array.isArray(perms)) return null;
	return perms;
}

/** The start's name as people read it. */
export function startTitle(t: InvocationTrigger, zone: string): string {
	if (t.name?.trim()) return t.name.trim();
	switch (startKind(t)) {
		case 'schedule': {
			const s = scheduleOf(t, zone);
			return (s.expression && cronWords(s.expression, '')) || 'A schedule';
		}
		case 'email':
			return 'An email';
		case 'app':
			return t.app ? `An event from ${t.app}` : 'An event from an app';
		default:
			return 'A request';
	}
}

// ------------------------------------------------------------------ schedule presets

export type Preset = 'hourly' | 'daily' | 'weekdays' | 'weekly' | 'custom';

export const PRESETS: { value: Preset; label: string }[] = [
	{ value: 'hourly', label: 'Every hour' },
	{ value: 'daily', label: 'Every day' },
	{ value: 'weekdays', label: 'Weekdays' },
	{ value: 'weekly', label: 'Every week' },
	{ value: 'custom', label: 'Custom' }
];

export const WEEKDAYS = [
	'Sunday',
	'Monday',
	'Tuesday',
	'Wednesday',
	'Thursday',
	'Friday',
	'Saturday'
];

export interface PresetState {
	preset: Preset;
	/** "HH:MM" */
	time: string;
	/** 0 = Sunday */
	weekday: number;
}

const pad = (n: number | string) => String(n).padStart(2, '0');

/** The preset a cron expression is, or `custom`. */
export function presetOf(expression: string): PresetState {
	const parts = expression.trim().split(/\s+/);
	const base: PresetState = { preset: 'custom', time: '06:00', weekday: 1 };
	let five: string[];
	if (parts.length === 5) {
		five = parts;
	} else if (parts.length === 6 && /^0+$/.test(parts[0])) {
		five = parts.slice(1);
	} else {
		return base;
	}
	const [min, hour, dom, mon, dow] = five;
	if (dom !== '*' || mon !== '*' || !/^\d+$/.test(min) || Number(min) > 59) return base;
	if (hour === '*' && dow === '*') return { ...base, preset: 'hourly', time: `00:${pad(min)}` };
	if (!/^\d+$/.test(hour) || Number(hour) > 23) return base;
	const time = `${pad(hour)}:${pad(min)}`;
	if (dow === '*') return { ...base, preset: 'daily', time };
	if (dow === '1-5' || dow.toUpperCase() === 'MON-FRI')
		return { ...base, preset: 'weekdays', time };
	if (/^[0-7]$/.test(dow)) return { preset: 'weekly', time, weekday: Number(dow) % 7 };
	const dowNameIdx = DOW_NAMES.indexOf(dow.toUpperCase());
	if (dowNameIdx >= 0) return { preset: 'weekly', time, weekday: dowNameIdx };
	return base;
}

/** The cron expression of a preset; `null` for `custom` (the cron is typed). */
export function cronOf(p: PresetState): string | null {
	const m = /^(\d{1,2}):(\d{2})$/.exec(p.time);
	const hour = m ? Math.min(23, Number(m[1])) : 6;
	const min = m ? Math.min(59, Number(m[2])) : 0;
	switch (p.preset) {
		case 'hourly':
			return `${min} * * * *`;
		case 'daily':
			return `${min} ${hour} * * *`;
		case 'weekdays':
			return `${min} ${hour} * * 1-5`;
		case 'weekly':
			return `${min} ${hour} * * ${p.weekday}`;
		default:
			return null;
	}
}

// ------------------------------------------------------------------ next runs

/** The values a cron field allows within [lo, hi], or null if it cannot be read. */
function field(spec: string, lo: number, hi: number, names?: string[]): Set<number> | null {
	const out = new Set<number>();
	const val = (s: string): number => {
		if (!s) return Number.NaN;
		const i = names?.indexOf(s.toUpperCase().slice(0, 3)) ?? -1;
		return i >= 0 ? i : /^\d+$/.test(s) ? Number(s) : Number.NaN;
	};
	for (const part of spec.split(',')) {
		const [range, stepText, extra] = part.split('/');
		if (extra !== undefined) return null;
		const step =
			stepText === undefined ? 1 : /^\d+$/.test(stepText) ? Number(stepText) : Number.NaN;
		if (!Number.isInteger(step) || step < 1) return null;
		let a: number;
		let b: number;
		if (range === '*') {
			a = lo;
			b = hi;
		} else if (range.includes('-')) {
			const bounds = range.split('-');
			if (bounds.length !== 2) return null;
			const [x, y] = bounds;
			a = val(x);
			b = val(y);
			if (names === DOW_NAMES && b === 0 && a > 0 && y.toUpperCase().slice(0, 3) === 'SUN') {
				b = 7;
			}
		} else {
			a = val(range);
			b = stepText === undefined ? a : hi;
		}
		if (![a, b].every(Number.isInteger) || a < lo || b > hi || a > b) return null;
		for (let v = a; v <= b; v += step) out.add(v);
	}
	return out;
}

const DOW_NAMES = ['SUN', 'MON', 'TUE', 'WED', 'THU', 'FRI', 'SAT'];

/** Whether an expression is a 5- or 6-part cron this page can read. */
export function validCron(expression: string): boolean {
	return parse(expression) !== null;
}

function parse(expression: string) {
	const parts = expression.trim().split(/\s+/);
	if (parts.length !== 5 && parts.length !== 6) return null;
	const [se, mi, ho, dm, mo, dw] = parts.length === 6 ? parts : ['0', ...parts];
	const sec = field(se, 0, 59);
	const min = field(mi, 0, 59);
	const hour = field(ho, 0, 23);
	const dom = field(dm, 1, 31);
	const mon = field(mo, 1, 12);
	const dowRaw = field(dw, 0, 7, DOW_NAMES);
	if (!sec || !min || !hour || !dom || !mon || !dowRaw) return null;
	const dow = new Set([...dowRaw].map((d) => d % 7));
	return { sec, min, hour, dom, mon, dow, domAny: dm === '*', dowAny: dw === '*' };
}

/** A zone's wall clock at an instant. */
function wall(at: number, timeZone: string) {
	const parts = new Intl.DateTimeFormat('en-US', {
		timeZone,
		hourCycle: 'h23',
		year: 'numeric',
		month: 'numeric',
		day: 'numeric',
		hour: 'numeric',
		minute: 'numeric',
		weekday: 'short'
	}).formatToParts(new Date(at));
	const get = (t: string) => parts.find((p) => p.type === t)?.value ?? '';
	return {
		y: Number(get('year')),
		mo: Number(get('month')),
		d: Number(get('day')),
		h: Number(get('hour')),
		mi: Number(get('minute')),
		dow: DOW_NAMES.indexOf(get('weekday').toUpperCase().slice(0, 3))
	};
}

/** The zone's offset from UTC at an instant, in minutes. */
function offsetAt(at: number, timeZone: string): number {
	const w = wall(at, timeZone);
	return (Date.UTC(w.y, w.mo - 1, w.d, w.h, w.mi) - Math.floor(at / 60000) * 60000) / 60000;
}

/** The next `count` times the schedule fires after `from`, in its zone; [] if unreadable. */
export function nextRuns(
	expression: string,
	timeZone: string,
	count = 3,
	from = Date.now()
): Date[] {
	const c = parse(expression);
	if (!c) return [];
	let zone = timeZone;
	try {
		new Intl.DateTimeFormat('en-US', { timeZone: zone });
	} catch {
		zone = 'UTC';
	}
	const out: Date[] = [];
	const start = wall(from, zone);
	const hours = [...c.hour].sort((a, b) => a - b);
	const mins = [...c.min].sort((a, b) => a - b);
	const secs = [...c.sec].sort((a, b) => a - b);
	// Walk the zone's calendar a day at a time (about two years at most).
	for (let i = 0; i < 800 && out.length < count; i++) {
		const day = new Date(Date.UTC(start.y, start.mo - 1, start.d + i));
		const y = day.getUTCFullYear();
		const mo = day.getUTCMonth() + 1;
		const d = day.getUTCDate();
		const dw = day.getUTCDay();
		if (!c.mon.has(mo)) continue;
		const domOk = c.dom.has(d);
		const dowOk = c.dow.has(dw);
		// Cron's rule: with both day fields restricted, either may match.
		const dayOk =
			c.domAny && c.dowAny ? true : c.domAny ? dowOk : c.dowAny ? domOk : domOk || dowOk;
		if (!dayOk) continue;
		const noon = Date.UTC(y, mo - 1, d, 12);
		const offset = offsetAt(noon, zone);
		for (const h of hours) {
			for (const m of mins) {
				for (const s of secs) {
					const at = Date.UTC(y, mo - 1, d, h, m, s) - offset * 60000;
					if (at <= from) continue;
					out.push(new Date(at));
					if (out.length >= count) return out;
				}
			}
		}
	}
	return out;
}

/** "Thu 3 Dec · 06:00" in the schedule's zone. */
export function runWords(at: Date, timeZone: string): string {
	try {
		const f = new Intl.DateTimeFormat('en-GB', {
			timeZone,
			weekday: 'short',
			day: 'numeric',
			month: 'short',
			hour: '2-digit',
			minute: '2-digit',
			hourCycle: 'h23'
		}).formatToParts(at);
		const g = (t: string) => f.find((p) => p.type === t)?.value ?? '';
		return `${g('weekday')} ${g('day')} ${g('month')} · ${g('hour')}:${g('minute')}`;
	} catch {
		return at.toISOString();
	}
}

/** Shell-safe example of sending a request to an address. */
export function curlLine(address: string): string {
	return `curl -X POST '${address}' -H 'content-type: application/json' -d '{"hello": "world"}'`;
}
