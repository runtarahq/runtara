import { describe, expect, it } from 'vitest';
import { cronWords } from './schedule';

describe('cronWords', () => {
	it('words the common schedules', () => {
		expect(cronWords('0 9 * * *')).toBe('Every day at 09:00 UTC');
		expect(cronWords('0 6 * * 1-5')).toBe('Weekdays at 06:00 UTC');
		expect(cronWords('30 7 * * 1', 'Europe/Berlin')).toBe('Every Monday at 07:30 Europe/Berlin');
		expect(cronWords('*/15 * * * *')).toBe('Every 15 minutes');
		expect(cronWords('0 * * * *')).toBe('Every hour');
		expect(cronWords('0 0 6 * * *')).toBe('Every day at 06:00 UTC');
		expect(cronWords('0 8 1 * *')).toBe('On day 1 of every month at 08:00 UTC');
		expect(cronWords('*/1 * * * *')).toBe('Every minute');
		expect(cronWords('0 */1 * * *')).toBe('Every hour');
		expect(cronWords('15 */2 * * *')).toBe('Every 2 hours at 15 past');
		expect(cronWords('0 9 * * 7')).toBe('Every Sunday at 09:00 UTC');
	});

	it('leaves what it does not understand alone', () => {
		expect(cronWords('0 6 * 1 *')).toBeNull();
		expect(cronWords('99 99 * * *')).toBeNull();
		expect(cronWords('0 9 32 * *')).toBeNull();
		expect(cronWords('*/0 * * * *')).toBeNull();
		expect(cronWords('nonsense')).toBeNull();
	});
});
