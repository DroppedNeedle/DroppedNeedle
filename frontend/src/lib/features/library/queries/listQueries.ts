import type {
	LibraryReviewParams,
	LibraryV3AlbumsParams,
	LibraryV3ArtistsParams,
	LibraryV3CursorParams,
	LibraryV3PageParams,
	LibraryV3TracksParams
} from './LibraryQueryKeyFactory';

/** A review list filter as the server's query fields (paging aside). */
export function reviewFilterQuery(params: Omit<LibraryReviewParams, 'limit'>) {
	return {
		...(params.search ? { search: params.search } : {}),
		...(params.reasonCode ? { reason_code: params.reasonCode } : {}),
		...(params.rootId ? { root_id: params.rootId } : {}),
		...(params.policy ? { policy: params.policy } : {}),
		...(params.jobState ? { job_state: params.jobState } : {}),
		...(params.hideActiveJobs ? { exclude_active_jobs: true } : {}),
		...(params.createdFrom !== undefined ? { created_from: params.createdFrom } : {}),
		...(params.createdTo !== undefined ? { created_to: params.createdTo } : {}),
		...(params.withCandidates ? { with_candidates: true } : {}),
		...(params.sort ? { sort: params.sort } : {})
	};
}

/** Identification reviews, one page, pending unless the filter names a state. */
export function reviewsQuery(params: LibraryReviewParams, cursor?: string) {
	return {
		state: params.state ?? ('pending' as const),
		limit: params.limit,
		...(cursor ? { cursor } : {}),
		...reviewFilterQuery(params)
	};
}

// The track bound and the caller's stars, shared by the long lists.
function boundQuery(params: { minTracks?: number; tracksBelow?: boolean }) {
	if (!params.minTracks || params.minTracks <= 1) return {};
	return {
		min_tracks: params.minTracks,
		...(params.tracksBelow ? { tracks_mode: 'below' as const } : {})
	};
}

function ratingQuery(params: Pick<LibraryV3AlbumsParams, 'rating' | 'ratingMode'>) {
	if (!params.rating) return {};
	return {
		rating: params.rating,
		...(params.ratingMode === 'at_most' ? { rating_mode: 'at_most' as const } : {})
	};
}

// No view is the caller's library, the server's default.
export function viewQuery(params: Pick<LibraryV3AlbumsParams, 'view'>) {
	return params.view ? { view: params.view } : {};
}

/** Active album list filters formatted for bulk `from-view` endpoints. */
export function albumSelectionFilter(params: LibraryV3AlbumsParams) {
	return {
		...(params.missingTracks ? { missing_tracks: true } : {}),
		...(params.q ? { q: params.q } : {}),
		...(params.artistId ? { artist_id: params.artistId } : {}),
		...(params.decade !== undefined ? { decade: params.decade } : {}),
		...(params.format ? { format: params.format } : {}),
		...(params.formats?.length ? { formats: params.formats.join(',') } : {}),
		...(params.formats?.length && params.formatMode === 'without'
			? { format_mode: 'without' as const }
			: {}),
		...boundQuery(params),
		...ratingQuery(params),
		...(params.favorites ? { favorites: true } : {}),
		...(params.ruleGroup ? { rule_group: params.ruleGroup } : {})
	};
}

// The long lists read by cursor: `after` is the `next` of the page before.
export function albumsQuery(params: LibraryV3AlbumsParams, after: string | null) {
	return {
		...(params.includeServerPlays ? { include_server_plays: true } : {}),
		...viewQuery(params),
		limit: params.limit,
		...(after ? { after } : {}),
		...(params.sort ? { sort: params.sort } : {}),
		...(params.order ? { order: params.order } : {}),
		...albumSelectionFilter(params)
	};
}

export function artistsQuery(params: LibraryV3ArtistsParams, after: string | null) {
	return {
		...viewQuery(params),
		limit: params.limit,
		...(after ? { after } : {}),
		...(params.sort ? { sort: params.sort } : {}),
		...(params.order ? { order: params.order } : {}),
		...(params.q ? { q: params.q } : {}),
		...(params.scope ? { scope: params.scope } : {}),
		...boundQuery(params),
		...ratingQuery(params),
		...(params.favorites ? { favorites: true } : {}),
		...(params.ruleGroup ? { rule_group: params.ruleGroup } : {}),
		...(params.includePlayStats ? { include_play_stats: true } : {}),
		...(params.includeServerPlays ? { include_server_plays: true } : {})
	};
}

export function tracksQuery(params: LibraryV3TracksParams, after: string | null) {
	return {
		...viewQuery(params),
		limit: params.limit,
		...(after ? { after } : {}),
		...(params.sort ? { sort: params.sort } : {}),
		...(params.order ? { order: params.order } : {}),
		...(params.q ? { q: params.q } : {}),
		...(params.albumId ? { album_id: params.albumId } : {}),
		...(params.artistId ? { artist_id: params.artistId } : {}),
		...(params.genre ? { genre: params.genre } : {}),
		...(params.formats?.length ? { formats: params.formats.join(',') } : {}),
		...(params.formats?.length && params.formatMode === 'without'
			? { format_mode: 'without' as const }
			: {}),
		...ratingQuery(params),
		...(params.favorites ? { favorites: true } : {}),
		...(params.ruleGroup ? { rule_group: params.ruleGroup } : {}),
		...(params.includePlayStats ? { include_play_stats: true } : {}),
		...(params.includeServerPlays ? { include_server_plays: true } : {})
	};
}

export function pageQuery(params: LibraryV3PageParams) {
	return {
		...(params.limit !== undefined ? { limit: params.limit } : {}),
		...(params.offset !== undefined ? { offset: params.offset } : {})
	};
}

export function cursorQuery(params: LibraryV3CursorParams) {
	return {
		...(params.limit !== undefined ? { limit: params.limit } : {}),
		...(params.after ? { after: params.after } : {})
	};
}
