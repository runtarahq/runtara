import { describe, expect, it } from 'vitest';
import { navTabsFor } from './nav-tabs';

describe('navTabsFor (SYN-968)', () => {
	it('leaves space pages and the editor to draw their own header', () => {
		for (const id of [
			'/(app)',
			'/(app)/activity',
			'/(app)/library/[kind]',
			'/(app)/s/[...rest]',
			'/(app)/workflows/[id]/edit'
		]) {
			expect(navTabsFor(id), id).toBe(false);
		}
	});

	it('gives the operational pages the bar, marking the tab they belong to', () => {
		expect(navTabsFor('/(app)/runs/[id]')).toEqual({ current: 'activity' });
		expect(navTabsFor('/(app)/workflows/[id]')).toEqual({ current: 'library' });
		expect(navTabsFor('/(app)/workflows/[id]/records')).toEqual({ current: 'library' });
		expect(navTabsFor('/(app)/connections/[id]')).toEqual({
			current: 'library',
			kind: 'connections'
		});
		for (const id of [
			'/(app)/waiting',
			'/(app)/waiting/questions',
			'/(app)/settings',
			'/(app)/settings/members',
			'/(app)/new',
			'/(app)/connect'
		]) {
			expect(navTabsFor(id), id).toEqual({ current: null });
		}
	});

	it('draws nothing outside the console or for an unknown route', () => {
		expect(navTabsFor(null)).toBe(false);
		expect(navTabsFor('/welcome')).toBe(false);
	});
});
