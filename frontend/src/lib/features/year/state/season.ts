import { createUserChoice } from '$lib/stores/userChoice.svelte';

const dismissedYears = createUserChoice<number[]>({
	keyPrefix: 'droppedneedle-year-ticket-dismissed',
	fallback: [],
	parse: (raw) => {
		if (!raw) return [];
		const parsed: unknown = JSON.parse(raw);
		return Array.isArray(parsed)
			? parsed.filter((year): year is number => typeof year === 'number' && Number.isInteger(year))
			: [];
	}
});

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

export function isYearTicketDismissed(userId: string, year: number): boolean {
	if (!userId) return false;
	return dismissedYears.valueFor(userId).includes(year);
}

export function dismissYearTicket(userId: string, year: number): void {
	if (!userId) return;
	const current = dismissedYears.valueFor(userId);
	if (current.includes(year)) return;
	dismissedYears.setFor(userId, [...current, year]);
}
