// Step IDs (durability keys, D1): 1–64 lowercase letters, digits and dashes. An explicit id
// outside the rule is refused by the compiler; a binding-derived one is normalized the same way
// `normalizeStepId` does. The console never reads meaning into an id's shape.

export const STEP_ID_MAX = 64;

const STEP_ID_RE = /^[a-z0-9-]{1,64}$/;

/** Whether `id` can be a step's explicit id. */
export function isValidStepId(id: string): boolean {
	return STEP_ID_RE.test(id);
}

/**
 * A name as the compiler turns it into a step id: lowercased, each run of other characters one
 * `-`, no leading or trailing `-` ("valid?" → "valid", "order_total" → "order-total"). Cut to
 * 64 characters; empty when nothing of the name is left.
 */
export function normalizeStepId(name: string): string {
	return name
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, '-')
		.replace(/^-+|-+$/g, '')
		.slice(0, STEP_ID_MAX)
		.replace(/-+$/g, '');
}

/** Why `id` can't be a step's explicit id, in words, with the nearest one that can; else null. */
export function stepIdProblem(id: string): string | null {
	if (isValidStepId(id)) return null;
	const near = normalizeStepId(id);
	const rule = 'Use 1 to 64 lowercase letters, digits and dashes';
	return near && near !== id
		? `“${id}” can’t be a step’s reference. ${rule}, like “${near}”.`
		: `“${id}” can’t be a step’s reference. ${rule}.`;
}

/**
 * Why a binding name can't name a step, in words; else null. The name may be any Lisp name
 * (the compiler normalizes it), but what it normalizes to must be a step id: something of it
 * left, and no more than 64 characters.
 */
export function bindingStepIdProblem(name: string): string | null {
	if (name === '_') return null; // discarded: no step is named by it
	const id = name
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, '-')
		.replace(/^-+|-+$/g, '');
	if (!id) return `“${name}” can’t be used as a name. Use at least one letter or digit.`;
	if (id.length > STEP_ID_MAX)
		return `“${name}” is too long for a name. Use at most ${STEP_ID_MAX} letters, digits and dashes.`;
	return null;
}
