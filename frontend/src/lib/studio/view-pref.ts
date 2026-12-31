// The Studio opens in Flow; the code view is an opt-in each person keeps (audit P0, spec 15:
// DSL text is for experts). Only the person's own choice is remembered, per user and browser.
import type { StudioViewMode } from './studio.svelte';

const MODES: readonly StudioViewMode[] = ['flow', 'split', 'code'];

function key(userId: string | null | undefined): string {
	return `runtara.studio.view.${userId || 'anonymous'}`;
}

export function readStudioView(userId: string | null | undefined): StudioViewMode | null {
	try {
		const raw = globalThis.localStorage?.getItem(key(userId));
		return MODES.includes(raw as StudioViewMode) ? (raw as StudioViewMode) : null;
	} catch {
		return null;
	}
}

export function writeStudioView(userId: string | null | undefined, mode: StudioViewMode): void {
	try {
		globalThis.localStorage?.setItem(key(userId), mode);
	} catch {
		// Storage can be unavailable (private mode, quota); the choice then lasts for this visit.
	}
}
