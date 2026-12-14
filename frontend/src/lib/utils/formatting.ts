export function count(n: number, one: string, many: string): string {
	return `${n.toLocaleString()} ${n === 1 ? one : many}`;
}

export function formatListenCount(count: number | null, compact = false): string {
	if (count == null) return '';
	const suffix = compact ? '' : ' plays';
	if (count >= 1_000_000_000) return `${(count / 1_000_000_000).toFixed(1)}B${suffix}`;
	if (count >= 1_000_000) return `${(count / 1_000_000).toFixed(1)}M${suffix}`;
	if (count >= 1_000) return `${(count / 1_000).toFixed(1)}K${suffix}`;
	return `${count}${suffix}`;
}

export function formatListenedAt(timestamp: string | null): string {
	return timestamp ? formatRelativeTime(new Date(timestamp)) : '';
}

export function formatDuration(ms?: number | null, fallback = '--:--'): string {
	if (ms == null || !Number.isFinite(ms) || ms <= 0) return fallback;
	return formatDurationSec(Math.floor(ms / 1000), fallback);
}

export function formatDurationSec(sec?: number | null, fallback = '--:--'): string {
	if (sec == null || !Number.isFinite(sec) || sec < 0) return fallback;
	const total = Math.floor(sec);
	const minutes = Math.floor(total / 60);
	const seconds = total % 60;
	return `${minutes}:${seconds.toString().padStart(2, '0')}`;
}

export function formatTotalDuration(ms?: number | null): string {
	if (!ms) return '';
	const totalSeconds = Math.floor(ms / 1000);
	const hours = Math.floor(totalSeconds / 3600);
	const minutes = Math.floor((totalSeconds % 3600) / 60);

	if (hours > 0) {
		return `${hours} hr ${minutes} min`;
	}
	return `${minutes} min`;
}

export function formatTotalDurationSec(sec?: number | null): string {
	if (!sec) return '';
	const hours = Math.floor(sec / 3600);
	const minutes = Math.floor((sec % 3600) / 60);

	if (hours > 0) {
		return `${hours} hr ${minutes} min`;
	}
	return `${minutes} min`;
}

export function formatRelativeTime(
	date: Date,
	options?: { lowercaseJustNow?: boolean; fallbackAfterDays?: number | null }
): string {
	const diffMs = Date.now() - date.getTime();
	const diffMins = Math.floor(diffMs / 60000);
	const diffHours = Math.floor(diffMins / 60);
	const diffDays = Math.floor(diffHours / 24);

	if (diffMins < 1) return options?.lowercaseJustNow ? 'just now' : 'Just now';
	if (diffMins < 60) return `${diffMins}m ago`;
	if (diffHours < 24) return `${diffHours}h ago`;
	const limit = options?.fallbackAfterDays === undefined ? 7 : options.fallbackAfterDays;
	if (limit === null || diffDays < limit) return `${diffDays}d ago`;
	return date.toLocaleDateString();
}

export function isValidMbid(id: string | null | undefined): boolean {
	if (!id) return false;
	const UUID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
	return UUID_PATTERN.test(id);
}

export function formatLastUpdated(date: Date | null): string {
	return date ? formatRelativeTime(date, { fallbackAfterDays: 1 }) : '';
}

export function formatBytes(bytes: number | null | undefined): string {
	if (!bytes || bytes <= 0) return '0 B';
	const units = ['B', 'KB', 'MB', 'GB', 'TB'];
	const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
	const value = bytes / Math.pow(1024, i);
	return `${value.toFixed(value >= 10 || i === 0 ? 0 : 1)} ${units[i]}`;
}

/** A greeting for the time of day. */
export function getGreeting(): string {
	const hour = new Date().getHours();
	if (hour < 12) return 'Good morning';
	if (hour < 18) return 'Good afternoon';
	return 'Good evening';
}
