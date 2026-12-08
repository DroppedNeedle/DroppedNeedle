import type { RequestItem, RequestKind } from '$lib/features/requests/queries/types';

export type RequestsTab =
	'active' | 'history' | 'wanted' | 'approvals' | 'auto-download' | 'upgrades';

export function itemKind(item: Pick<RequestItem, 'request_kind'>): RequestKind {
	return item.request_kind === 'track' ? 'track' : 'album';
}

export function requestKey(mbid: string, requestKind: RequestKind): string {
	return `${requestKind}:${mbid}`;
}

export function itemRequestKey(item: Pick<RequestItem, 'musicbrainz_id' | 'request_kind'>): string {
	return requestKey(item.musicbrainz_id, itemKind(item));
}

/**
 * Formats a remaining duration in seconds for request cards.
 * - `'in'` (default): scheduled retry/check copy ("any moment now", "in 5 min", "in 2 h", "in 3 d").
 * - `'remaining'`: active transfer copy ("any moment", "< 1 min", "5 min", "1h 20m", "2h").
 */
export function formatEta(seconds: number, style: 'in' | 'remaining' = 'in'): string {
	if (style === 'in') {
		if (seconds <= 60) return 'any moment now';
		if (seconds < 3600) return `in ${Math.round(seconds / 60)} min`;
		if (seconds < 86400) return `in ${Math.round(seconds / 3600)} h`;
		return `in ${Math.round(seconds / 86400)} d`;
	}
	if (seconds <= 0) return 'any moment';
	const mins = Math.floor(seconds / 60);
	if (mins < 1) return '< 1 min';
	if (mins < 60) return `${mins} min`;
	const hrs = Math.floor(mins / 60);
	const rem = mins % 60;
	return rem > 0 ? `${hrs}h ${rem}m` : `${hrs}h`;
}
