import { describe, expect, it, vi } from 'vitest';
import { management } from '#lib/api/client.js';
import { runPhrase, starterColumn } from '#lib/run/run-label.js';
import { app } from './app.svelte';
import { personName } from './people.svelte';
import { session } from './session.svelte';

describe('who a subject is, by name', () => {
	it('reads the members once and names a run by who started it', async () => {
		const people = vi.spyOn(management, 'people').mockResolvedValue({
			members: [
				{
					id: 'auth0|lena',
					name: 'Lena',
					email: 'lena@acme.example',
					role: 'owner',
					joinedAt: '2026-12-01T00:00:00Z',
					you: true
				},
				{
					id: 'auth0|sam',
					name: null,
					email: 'sam@acme.example',
					role: 'member',
					joinedAt: '2026-12-01T00:00:00Z',
					you: false
				}
			],
			invitations: []
		});
		expect(personName(null)).toBeNull();
		expect(personName('auth0|lena')).toBeNull();
		await vi.waitFor(() => expect(personName('auth0|lena')).toBe('Lena'));
		expect(personName('auth0|sam')).toBe('sam@acme.example');
		expect(personName('auth0|gone')).toBeNull();
		expect(people).toHaveBeenCalledTimes(1);

		const at = '2026-12-01T10:58:00Z';
		expect(runPhrase({ startedBy: 'manual', startedByUser: 'auth0|lena', startedAt: at })).toMatch(
			/^the run Lena started /
		);
		expect(runPhrase({ startedBy: 'manual', startedAt: at })).toMatch(/^the run started by hand /);
	});

	it('falls back to workspace.me or session.me when members list is empty in local auth mode (SYN-979)', () => {
		const prevMe = session.me;
		const prevWs = app.workspace;
		try {
			session.me = {
				org_id: 'evaluation',
				user_id: 'local',
				email: null as unknown as string,
				name: null as unknown as string,
				role: 'owner',
				scope: 'full',
				permissions: {}
			};
			app.workspace = {
				tenantId: 'evaluation',
				name: 'Acme Ops',
				description: '',
				topSpaceId: 'sp_top',
				timeZone: 'UTC',
				host: 'http://localhost',
				me: { id: 'local', name: 'Local User', initials: 'LU', teamIds: [] }
			};
			expect(personName('local')).toBe('Local User');
			expect(starterColumn({ startedBy: 'manual', startedByUser: 'local' })).toBe('Local User');
		} finally {
			session.me = prevMe;
			app.workspace = prevWs;
		}
	});
});
