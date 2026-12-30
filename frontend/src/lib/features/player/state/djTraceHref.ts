import type { QueueItem } from '$lib/features/player/playback/types';
import { withBasePath } from '$lib/utils/basePath';

/**
 * Returns the relevant Sound Hub route when clicking a DJ-queued track's plum
 * trace line, or null when the item has no actionable Sound Hub target.
 */
export function djTraceHref(item: QueueItem | null | undefined): string | null {
	if (!item?.djMode) return null;
	const localTrackId =
		item.sourceIds?.local ?? (item.sourceType === 'local' ? item.trackSourceId : null);
	const albumId = item.localAlbumId?.trim() || (item.sourceType === 'local' ? item.albumId : '');
	if (item.djMode === 'bridge' && localTrackId) {
		return withBasePath(`/sound?tab=journey&from=${encodeURIComponent(localTrackId)}`);
	}
	if (item.djMode === 'timepiece') {
		if (albumId) {
			const trackPart = localTrackId ? `&track=${encodeURIComponent(localTrackId)}` : '';
			return withBasePath(`/sound?tab=map&album=${encodeURIComponent(albumId)}${trackPart}`);
		}
		return withBasePath('/sound?tab=clock');
	}
	if (item.djMode === 'scout' && !localTrackId) {
		return withBasePath('/discover');
	}
	if (albumId) {
		const trackPart = localTrackId ? `&track=${encodeURIComponent(localTrackId)}` : '';
		return withBasePath(`/sound?tab=map&album=${encodeURIComponent(albumId)}${trackPart}`);
	}
	if (localTrackId) {
		return withBasePath(`/sound?tab=bench&seed=${encodeURIComponent(localTrackId)}`);
	}
	return withBasePath('/sound');
}
