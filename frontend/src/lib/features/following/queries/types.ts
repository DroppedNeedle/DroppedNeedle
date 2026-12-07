import type { components } from '$lib/api/v3/openapi';

// Page shapes for the following hub. The v3 wire types are adapted into
// these in FollowAdapters.ts (`artist_mbid` read as `mbid`).
export type AutoDownloadState = components['schemas']['AutoDownloadState'];

export interface FollowStatus {
	followed: boolean;
	auto_download: boolean;
	auto_download_state: AutoDownloadState;
}

export interface FollowedArtist {
	mbid: string;
	name: string;
	image_url?: string | null;
	auto_download: boolean;
	auto_download_state: AutoDownloadState;
	followed_at: number;
}

export interface NewRelease {
	release_group_mbid: string;
	title: string;
	artist_name: string;
	artist_mbid: string;
	primary_type?: string | null;
	first_release_date?: string | null;
	in_library?: boolean;
}

export interface NewReleasesResponse {
	items: NewRelease[];
	total: number;
}

export type UnseenCountResponse = components['schemas']['UnseenCountResponse'];

// Concert shapes from the generated v3 contract.
export type Concert = components['schemas']['Concert'];
export type EventCity = components['schemas']['EventCity'];
export type EventCitiesResponse = components['schemas']['EventCitiesResponse'];
export type CitySearchResult = components['schemas']['CitySearchResult'];
