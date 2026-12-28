const MONTHS_SHORT = [
	'Jan',
	'Feb',
	'Mar',
	'Apr',
	'May',
	'Jun',
	'Jul',
	'Aug',
	'Sep',
	'Oct',
	'Nov',
	'Dec'
] as const;

const DAY_MS = 86_400_000;

export type ParsedReleaseDate =
	| {
			kind: 'exact';
			year: number;
			month: number;
			day: number;
			iso: string;
			utcMs: number;
	  }
	| {
			kind: 'month';
			year: number;
			month: number;
			firstIso: string;
			utcMs: number;
	  };

function pad2(n: number): string {
	return String(n).padStart(2, '0');
}

function pad4(n: number): string {
	return String(n).padStart(4, '0');
}

/** UTC `YYYY-MM-DD` string for `now`. */
export function todayUtc(now: Date = new Date()): string {
	return `${pad4(now.getUTCFullYear())}-${pad2(now.getUTCMonth() + 1)}-${pad2(now.getUTCDate())}`;
}

/**
 * Parse a MusicBrainz release date (`YYYY-MM-DD` or `YYYY-MM`).
 * Rejects year-only (`YYYY`), empty, and impossible calendar dates (`2027-02-30`).
 */
export function parseReleaseDate(raw: string | null | undefined): ParsedReleaseDate | null {
	if (!raw) return null;
	const trimmed = raw.trim();
	const exact = /^(\d{4})-(\d{2})-(\d{2})$/.exec(trimmed);
	if (exact) {
		const year = Number(exact[1]);
		const month = Number(exact[2]);
		const day = Number(exact[3]);
		if (year < 1 || month < 1 || month > 12 || day < 1 || day > 31) return null;
		const utcMs = Date.UTC(year, month - 1, day);
		const check = new Date(utcMs);
		if (
			check.getUTCFullYear() !== year ||
			check.getUTCMonth() !== month - 1 ||
			check.getUTCDate() !== day
		) {
			return null;
		}
		return {
			kind: 'exact',
			year,
			month,
			day,
			iso: `${pad4(year)}-${pad2(month)}-${pad2(day)}`,
			utcMs
		};
	}
	const partial = /^(\d{4})-(\d{2})$/.exec(trimmed);
	if (partial) {
		const year = Number(partial[1]);
		const month = Number(partial[2]);
		if (year < 1 || month < 1 || month > 12) return null;
		const utcMs = Date.UTC(year, month - 1, 1);
		return {
			kind: 'month',
			year,
			month,
			firstIso: `${pad4(year)}-${pad2(month)}-01`,
			utcMs
		};
	}
	return null;
}

/**
 * Normalize a future release date (`YYYY-MM-DD` or future `YYYY-MM`) to the
 * canonical UTC `YYYY-MM-DD` date the server schedules on, or `null` when
 * non-future, year-only, or invalid.
 */
export function normalizeScheduledDate(
	raw: string | null | undefined,
	now: Date = new Date()
): string | null {
	const parsed = parseReleaseDate(raw);
	if (!parsed) return null;
	const today = todayUtc(now);
	const iso = parsed.kind === 'exact' ? parsed.iso : parsed.firstIso;
	return iso > today ? iso : null;
}

/** True when `raw` is a valid strictly-future `YYYY-MM-DD` or `YYYY-MM` date. */
export function isFutureReleaseDate(
	raw: string | null | undefined,
	now: Date = new Date()
): boolean {
	return normalizeScheduledDate(raw, now) !== null;
}

/**
 * Honest mono calendar-slip stamp for upcoming release tiles:
 * - Exact `YYYY-MM-DD`: `OCT 16 · IN 12 DAYS` (or `TOMORROW`)
 * - Partial `YYYY-MM`: `NOV 2027 · MONTH TBA` (never fabricates a day)
 */
export function formatCalendarStamp(
	raw: string | null | undefined,
	now: Date = new Date()
): string {
	const parsed = parseReleaseDate(raw);
	if (!parsed) return raw?.trim() ?? '';
	const mon = MONTHS_SHORT[parsed.month - 1].toUpperCase();
	if (parsed.kind === 'month') {
		return `${mon} ${parsed.year} · MONTH TBA`;
	}
	const todayMs = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate());
	const days = Math.round((parsed.utcMs - todayMs) / DAY_MS);
	const dateLabel =
		days > 365 || days <= 0 ? `${mon} ${parsed.day}, ${parsed.year}` : `${mon} ${parsed.day}`;
	if (days === 1) return `${dateLabel} · TOMORROW`;
	if (days > 1) return `${dateLabel} · IN ${days} DAYS`;
	return dateLabel;
}

/** Compact human date for chips and toasts (`Oct 16` or `Oct 16, 2027`). */
export function formatScheduledShort(
	iso: string | null | undefined,
	now: Date = new Date()
): string {
	const parsed = parseReleaseDate(iso);
	if (!parsed) return iso?.trim() ?? '';
	const mon = MONTHS_SHORT[parsed.month - 1];
	if (parsed.kind === 'month') {
		return `${mon} ${parsed.year}`;
	}
	const todayMs = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate());
	const days = Math.round((parsed.utcMs - todayMs) / DAY_MS);
	if (parsed.year === now.getUTCFullYear() || (days > 0 && days <= 300)) {
		return `${mon} ${parsed.day}`;
	}
	return `${mon} ${parsed.day}, ${parsed.year}`;
}

/** Full human date with year (`Oct 16, 2027`) for RequestCard and ApprovalsTab. */
export function formatScheduledLong(iso: string | null | undefined): string {
	const parsed = parseReleaseDate(iso);
	if (!parsed) return iso?.trim() ?? '';
	const mon = MONTHS_SHORT[parsed.month - 1];
	if (parsed.kind === 'month') {
		return `${mon} ${parsed.year}`;
	}
	return `${mon} ${parsed.day}, ${parsed.year}`;
}
