import {
	getMyAppearanceQuery,
	trackPopularityFlames
} from '$lib/features/profile/queries/appearance.svelte';
import type { TrackPopularityTier, TrackPopularityTiers } from '$lib/media/trackPopularity';
import { isValidMbid } from '$lib/utils/formatting';
import {
	getAlbumTrackPopularityQuery,
	MAX_POPULARITY_RECORDINGS
} from '../queries/AlbumQueries.svelte';

/**
 * A tracklist's flames as the person chose them in Appearance. `tiers` is
 * left out while flames are off or the tracklist has no recordings, so the
 * rows keep no slot; otherwise it is there from the start, empty while
 * counts load. `legend` names the tiers the choice can show, whatever the
 * counts say, so the head band never comes and goes. Counts are read only
 * once `ready` says the tracklist is the one the page keeps.
 */
export function createTrackPopularity(
	getRecordingMbids: () => (string | null | undefined)[],
	ready: () => boolean = () => true
) {
	const appearance = getMyAppearanceQuery();
	const mode = $derived(appearance.data ? trackPopularityFlames(appearance.data) : null);
	const ids = $derived.by(() => {
		const sorted = getRecordingMbids()
			.flatMap((id) => (id && isValidMbid(id) ? [id.toLowerCase()] : []))
			.sort();
		return sorted.filter((id, index) => id !== sorted[index - 1]);
	});
	const query = getAlbumTrackPopularityQuery(
		() => ids,
		() => mode,
		ready
	);
	const on = $derived(
		mode !== null && mode !== 'off' && ids.length > 0 && ids.length <= MAX_POPULARITY_RECORDINGS
	);
	const tiers = $derived<TrackPopularityTiers | undefined>(on ? (query.data ?? {}) : undefined);
	const legend = $derived<TrackPopularityTier[]>(
		!on ? [] : mode === 'all' ? ['widely_played', 'album_standout'] : ['album_standout']
	);
	return {
		get tiers() {
			return tiers;
		},
		get legend() {
			return legend;
		}
	};
}
