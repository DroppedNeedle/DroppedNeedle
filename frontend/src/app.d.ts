declare global {
	namespace App {
		interface Error {
			message: string;
			/** Set when the page failed because of the server or the network, not the page. */
			kind?: 'busy' | 'unreachable';
		}
		interface PageState {
			/** A page opened from the phone's list, in Settings or Profile, so Back returns to it. */
			fromList?: boolean;
			/** Optional track metadata passed when deep-linking into /sound (`?seed=` or `?from=`). */
			soundSeedTrack?: {
				id: string;
				title: string;
				artist_name: string;
				album_id: string;
				release_group_mbid?: string | null;
				cover_url?: string | null;
				album_title?: string | null;
				art_missing?: boolean;
				duration_seconds?: number | null;
			};
		}
	}
}

export {};
