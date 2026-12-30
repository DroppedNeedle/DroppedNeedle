import { describe, expect, it } from 'vitest';
import {
	formatCalendarStamp,
	formatScheduledLong,
	formatScheduledShort,
	isFutureReleaseDate,
	normalizeScheduledDate
} from './releaseDate';

const NOW = new Date(Date.UTC(2026, 9, 4, 12, 0, 0)); // 2026-10-04 UTC

describe('releaseDate helpers', () => {
	it('normalizes strictly future YYYY-MM-DD and YYYY-MM and rejects past, year-only, and invalid dates', () => {
		expect(normalizeScheduledDate('2026-10-16', NOW)).toBe('2026-10-16');
		expect(normalizeScheduledDate('2027-11', NOW)).toBe('2027-11-01');
		expect(normalizeScheduledDate('2026-10', NOW)).toBeNull();
		expect(normalizeScheduledDate('2026-10-04', NOW)).toBeNull();
		expect(normalizeScheduledDate('2027', NOW)).toBeNull();
		expect(normalizeScheduledDate('2027-02-30', NOW)).toBeNull();
		expect(isFutureReleaseDate('2026-10-16', NOW)).toBe(true);
		expect(isFutureReleaseDate('2026-10', NOW)).toBe(false);
	});

	it('formats exact dates with countdowns and partial months without fabricating a day', () => {
		expect(formatCalendarStamp('2026-10-05', NOW)).toBe('OCT 5 · TOMORROW');
		expect(formatCalendarStamp('2026-10-16', NOW)).toBe('OCT 16 · IN 12 DAYS');
		expect(formatCalendarStamp('2027-11', NOW)).toBe('NOV 2027 · MONTH TBA');
		expect(formatScheduledShort('2026-10-16', NOW)).toBe('Oct 16');
		expect(formatScheduledShort('2028-10-16', NOW)).toBe('Oct 16, 2028');
		expect(formatScheduledLong('2027-10-16')).toBe('Oct 16, 2027');
	});
});
