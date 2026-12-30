import type { QueueItem } from './types';

/**
 * Whether `item` comes from a mixed or generated context (radio, mix, crate,
 * playlist, Queue DJ, or loose manual addition) rather than a contiguous album
 * playback. Untagged tracks (`trackNumber <= 0`) outside a contiguous album
 * context are never treated as consecutive album tracks.
 */
function isOutsideAlbumContext(item: QueueItem): boolean {
	if (item.djMode) return true;
	if (item.playlistTrackId) return true;
	if (item.playedFrom && item.playedFrom.kind !== 'album') return true;
	if (item.queueOrigin === 'manual' && item.playedFrom?.kind !== 'album') return true;
	return false;
}

/**
 * Whether `next` follows `previous` on the same album: the same album id,
 * distinct tracks (never repeat-one of the same `trackSourceId`), and the next
 * track on the same disc or track 1 of the next disc. A missing disc counts as
 * disc 1. Two distinct neighbours from one untagged album (`trackNumber <= 0`)
 * still count as following while inside a contiguous album context, preserving
 * gapless untagged album playback without misclassifying mixed queues.
 */
export function followsOnAlbum(previous: QueueItem, next: QueueItem): boolean {
	if (!previous.albumId || previous.albumId !== next.albumId) return false;
	if (previous.trackSourceId && previous.trackSourceId === next.trackSourceId) return false;
	if (!(previous.trackNumber > 0) || !(next.trackNumber > 0)) {
		return !isOutsideAlbumContext(previous) && !isOutsideAlbumContext(next);
	}
	const disc = previous.discNumber || 1;
	const nextDisc = next.discNumber || 1;
	if (nextDisc === disc) return next.trackNumber === previous.trackNumber + 1;
	return nextDisc === disc + 1 && next.trackNumber === 1;
}
