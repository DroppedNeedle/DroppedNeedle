// What a source's chips may offer: only values the library answers, the
// genres, decades and formats it holds and the person's smart playlists.
import { createQuery } from '@tanstack/svelte-query';
import type { components } from '$lib/api/v3/openapi';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';
import { STALE_SLOW } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';
import { getCardReadQueryOptions } from '../bridge/reads';
import type { CanonicalReadId } from '../runtime/manifest';
import type { ChipOption } from '../visual/sources';

type S = components['schemas'];

export interface StudioChoices {
	readonly genres: ChipOption[];
	readonly decades: ChipOption[];
	readonly formats: ChipOption[];
	readonly smartLists: ChipOption[];
}

export function createStudioChoices(getEnabled: () => boolean): StudioChoices {
	const read = (id: CanonicalReadId) =>
		createQuery(() => {
			const uid = authStore.user?.id;
			const options = getCardReadQueryOptions(id, {}, uid);
			if (!options) {
				return {
					queryKey: CardQueryKeyFactory.read(uid, id),
					enabled: false,
					queryFn: () => Promise.resolve(undefined)
				};
			}
			return {
				...options,
				staleTime: STALE_SLOW,
				enabled: Boolean(uid) && getEnabled()
			};
		});
	const genres = read('library.genres');
	const decades = read('library.decades');
	const formats = read('library.formats');
	const smart = read('smart_playlists.list');

	return {
		get genres() {
			const data = genres.data as S['GenresResponse'] | undefined;
			return (data?.items ?? []).map((genre) => ({ value: genre.name, label: genre.name }));
		},
		get decades() {
			const data = decades.data as S['DecadesResponse'] | undefined;
			return (data?.items ?? []).map((decade) => ({
				value: String(decade.decade),
				label: decade.label
			}));
		},
		get formats() {
			const data = formats.data as S['AlbumFormatCounts'] | undefined;
			return (data?.items ?? []).map((format) => ({
				value: format.format.toLowerCase(),
				label: format.format.toUpperCase()
			}));
		},
		get smartLists() {
			const data = smart.data as S['SmartPlaylist'][] | undefined;
			return (Array.isArray(data) ? data : []).map((list) => ({
				value: list.id,
				label: list.name
			}));
		}
	};
}
