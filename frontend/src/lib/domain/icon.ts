// Space icons (06): one emoji in place of the two-letter monogram.

/** A short, work-flavoured set to pick from; any other emoji can be typed or pasted. */
export const SUGGESTED_ICONS = [
	'📣',
	'💼',
	'📦',
	'💶',
	'🎧',
	'👥',
	'🛠️',
	'⚙️',
	'📊',
	'📈',
	'🧾',
	'🏦',
	'🚚',
	'🏭',
	'🛒',
	'🏷️',
	'✉️',
	'💬',
	'📅',
	'📝',
	'📚',
	'🔒',
	'🧪',
	'🤖',
	'🌍',
	'🇪🇺',
	'🇺🇸',
	'🏢',
	'🎯',
	'🚀',
	'⭐',
	'❤️'
] as const;

const segmenter = new Intl.Segmenter(undefined, { granularity: 'grapheme' });
const EMOJI = /\p{Extended_Pictographic}|\p{Regional_Indicator}/u;

/**
 * Reads what a person typed as an icon: empty means no icon; one emoji is kept as it is;
 * anything else (letters, two emoji) is not an icon.
 */
export function parseIcon(input: string): { ok: true; icon: string | null } | { ok: false } {
	const s = input.trim();
	if (!s) return { ok: true, icon: null };
	const parts = [...segmenter.segment(s)];
	if (parts.length !== 1 || !EMOJI.test(s)) return { ok: false };
	return { ok: true, icon: s };
}
