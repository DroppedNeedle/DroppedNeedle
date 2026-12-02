const DISMISS_PREFIX = 'droppedneedle-year-ticket-dismissed:';

export interface YearTicketTarget {
	year: number;
	path: string;
}

/**
 * The year-in-review ticket sits on Home from 1 December through 15 January
 * in the device's local calendar. December points at the current year; early
 * January points at the year that just finished. Outside that window it
 * returns null so Home skips both rendering and the years query.
 */
export function yearTicketTarget(now: Date = new Date()): YearTicketTarget | null {
	const month = now.getMonth();
	const year = now.getFullYear();

	if (month === 11) {
		return { year, path: '/your-year' };
	}

	if (month === 0 && now.getDate() <= 15) {
		const previousYear = year - 1;
		return { year: previousYear, path: `/your-year/${previousYear}` };
	}

	return null;
}

function dismissKey(userId: string, year: number): string {
	return `${DISMISS_PREFIX}${userId}:${year}`;
}

export function isYearTicketDismissed(userId: string, year: number): boolean {
	if (!userId || typeof localStorage === 'undefined') return false;
	try {
		return localStorage.getItem(dismissKey(userId, year)) === '1';
	} catch {
		return false;
	}
}

export function dismissYearTicket(userId: string, year: number): void {
	if (!userId || typeof localStorage === 'undefined') return;
	try {
		localStorage.setItem(dismissKey(userId, year), '1');
	} catch {
		// Private browsing or full storage: keep going without persisting.
	}
}
