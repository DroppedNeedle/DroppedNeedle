/**
 * Global state for the Discography Download modal.
 * Opened from artist cards, search results, artist menu, or discography headers.
 */
import { libraryStore } from '$lib/stores/library';
import type { LibraryPlace } from '$lib/features/library/state/place';

export type DiscographyReleaseKind = 'Album' | 'EP' | 'Single';

/** Maps a release primary type to its discography section, matching the server partition. */
export function releaseKind(type: string | null | undefined): DiscographyReleaseKind {
	switch (type?.trim().toLowerCase()) {
		case 'ep':
			return 'EP';
		case 'single':
			return 'Single';
		default:
			return 'Album';
	}
}

export type DiscographyRelease = {
	id: string;
	title: string;
	type?: string | null;
	year?: number | null;
	in_library?: boolean;
	requested?: boolean;
	/** Where it stands in the caller's library; one on the server joins it instead of downloading. */
	place?: LibraryPlace;
};

export type DiscographyDownloadShowOptions = {
	initialKind?: DiscographyReleaseKind;
	warming?: boolean;
};

/** Flattens grouped artist releases into modal items with current library membership merged in. */
export function toDiscographyReleases(grouped: {
	albums: DiscographyRelease[];
	eps: DiscographyRelease[];
	singles: DiscographyRelease[];
}): DiscographyRelease[] {
	const mapGroup = (items: DiscographyRelease[], fallbackType: DiscographyReleaseKind) =>
		items.map((r) => ({
			id: r.id,
			title: r.title,
			type: r.type?.trim() || fallbackType,
			year: r.year,
			in_library: libraryStore.isInLibrary(r.id) || r.in_library,
			requested: r.requested || libraryStore.isRequested(r.id),
			place: r.place
		}));
	return [
		...mapGroup(grouped.albums, 'Album'),
		...mapGroup(grouped.eps, 'EP'),
		...mapGroup(grouped.singles, 'Single')
	];
}

let open = $state(false);
let loading = $state(false);
let error = $state<string | null>(null);
let warming = $state(false);
let initialKind = $state<DiscographyReleaseKind | undefined>(undefined);
let artistName = $state('');
let artistId = $state('');
let releases = $state.raw<DiscographyRelease[]>([]);
let openSeq = $state(0);
let requestToken = 0;

export const discographyDownloadStore = {
	get open() {
		return open;
	},
	get loading() {
		return loading;
	},
	get error() {
		return error;
	},
	get warming() {
		return warming;
	},
	get initialKind() {
		return initialKind;
	},
	get artistName() {
		return artistName;
	},
	get artistId() {
		return artistId;
	},
	get releases() {
		return releases;
	},
	get openSeq() {
		return openSeq;
	},

	show(
		name: string,
		id: string,
		items: DiscographyRelease[],
		options?: DiscographyDownloadShowOptions
	) {
		requestToken += 1;
		open = true;
		loading = false;
		error = null;
		warming = options?.warming ?? false;
		initialKind = options?.initialKind;
		artistName = name;
		artistId = id;
		releases = items;
		openSeq += 1;
	},

	showLoading(name: string, id: string, kind?: DiscographyReleaseKind): number {
		requestToken += 1;
		open = true;
		loading = true;
		error = null;
		warming = false;
		initialKind = kind;
		artistName = name;
		artistId = id;
		releases = [];
		openSeq += 1;
		return requestToken;
	},

	setLoaded(token: number, items: DiscographyRelease[], isWarming = false): boolean {
		if (token !== requestToken || !open) return false;
		loading = false;
		error = null;
		warming = isWarming;
		releases = items;
		return true;
	},

	setError(token: number, message: string): boolean {
		if (token !== requestToken || !open) return false;
		loading = false;
		error = message;
		return true;
	},

	close() {
		requestToken += 1;
		open = false;
		loading = false;
		error = null;
		warming = false;
		initialKind = undefined;
		artistName = '';
		artistId = '';
		releases = [];
	}
};
