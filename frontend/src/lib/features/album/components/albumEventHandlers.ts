import { goto } from '$app/navigation';
import { artistHref } from '$lib/utils/entityRoutes';
import type { AlbumBasicInfo } from '$lib/features/album/queries/types';
import type {
	YouTubeTrackLink,
	YouTubeLink,
	YouTubeQuotaStatus
} from '$lib/features/youtube/queries/types';
import { compareDiscTrack, getDiscTrackKey } from '$lib/features/player/playback/queueHelpers';
import { createRequestAlbumMutation } from '$lib/features/downloads/queries/DownloadMutations.svelte';

export interface EventHandlerDeps {
	getAlbum: () => AlbumBasicInfo | null;
	setAlbum: (a: AlbumBasicInfo) => void;
	/** The edition a curator picked, the only one a request sends. */
	getSelectedRelease?: () => string | null;
	setTrackLinks: (tl: YouTubeTrackLink[]) => void;
	getTrackLinks: () => YouTubeTrackLink[];
	setAlbumLink: (l: YouTubeLink) => void;
	setQuota?: (q: YouTubeQuotaStatus) => void;
	setRequesting: (v: boolean) => void;
	getRequesting: () => boolean;
	setShowDeleteModal: (v: boolean) => void;
	onRequestSuccess?: () => void;
}

export function createEventHandlers(deps: EventHandlerDeps) {
	// createEventHandlers runs inside the album page's component initialization, so
	// the TanStack mutation hook resolves its QueryClient context here.
	const pageRequest = createRequestAlbumMutation();

	function handleTrackGenerated(link: YouTubeTrackLink): void {
		const linkKey = getDiscTrackKey(link);
		deps.setTrackLinks(
			[...deps.getTrackLinks().filter((tl) => getDiscTrackKey(tl) !== linkKey), link].sort(
				compareDiscTrack
			)
		);
	}

	function handleTrackLinksUpdate(links: YouTubeTrackLink[]): void {
		deps.setTrackLinks([...links].sort(compareDiscTrack));
	}

	function handleAlbumLinkUpdate(link: YouTubeLink): void {
		deps.setAlbumLink(link);
	}

	function handleQuotaUpdate(q: YouTubeQuotaStatus): void {
		deps.setQuota?.(q);
	}

	async function handleRequest(): Promise<void> {
		const album = deps.getAlbum();
		if (!album || deps.getRequesting()) return;
		deps.setRequesting(true);
		try {
			const result = await pageRequest
				.mutateAsync({
					release_group_mbid: album.musicbrainz_id,
					artist_name: album.artist_name ?? undefined,
					album_title: album.title,
					year: album.year ?? undefined,
					artist_mbid: album.artist_id,
					release_mbid: deps.getSelectedRelease?.() ?? null,
					release_date: album.release_date ?? null,
					made_from: 'album_page'
				})
				.catch(() => null);
			const current = deps.getAlbum();
			if (result?.success && current) {
				deps.setAlbum({ ...current, requested: true });
				deps.onRequestSuccess?.();
			}
		} finally {
			deps.setRequesting(false);
		}
	}

	function handleDeleteClick(): void {
		deps.setShowDeleteModal(true);
	}

	function goToArtist(): void {
		const album = deps.getAlbum();
		if (album?.artist_id) goto(artistHref(album.artist_id));
	}

	return {
		handleTrackGenerated,
		handleTrackLinksUpdate,
		handleAlbumLinkUpdate,
		handleQuotaUpdate,
		handleRequest,
		handleDeleteClick,
		goToArtist
	};
}
