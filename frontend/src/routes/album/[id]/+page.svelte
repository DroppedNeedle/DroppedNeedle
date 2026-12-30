<script lang="ts">
	import { untrack } from 'svelte';
	import { SvelteURLSearchParams } from 'svelte/reactivity';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { getAlbumBasicQuery } from '$lib/features/album/queries/AlbumQueries.svelte';
	import { editionSheet } from '$lib/features/library/components/edition/editionSheetState.svelte';
	import {
		cacheCanonicalLibraryAlbumDetail,
		getLibraryAlbumCopiesQuery,
		getLibraryAlbumDetailQuery,
		getLibraryAlbumStatusQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { albumHref, isKnownLocalAlbumId, markKnownLocalAlbumId } from '$lib/utils/entityRoutes';
	import { isValidMbid } from '$lib/utils/formatting';
	import LocalAlbumPage from '$lib/features/album/components/LocalAlbumPage.svelte';
	import ProviderAlbumPage from '$lib/features/album/components/ProviderAlbumPage.svelte';
	import AlbumHeroSkeleton from '$lib/features/album/components/AlbumHeroSkeleton.svelte';

	interface Props {
		data: { albumId: string };
	}

	let { data }: Props = $props();
	// The status names the local album the asked id is, or the one holding it
	// when the id is a release group, whose page is the matched one. The id is
	// read as a local album only when the status names it, or cannot be read.
	const statusQuery = getLibraryAlbumStatusQuery(() => data.albumId);
	const localById = $derived(
		statusQuery.data ? statusQuery.data.album_id === data.albumId : statusQuery.isError
	);
	const statusSettled = $derived(statusQuery.data !== undefined || statusQuery.isError);
	$effect(() => {
		if (statusQuery.data?.album_id === data.albumId) {
			markKnownLocalAlbumId(data.albumId);
		}
	});
	// Warm the MusicBrainz basic read in parallel with library status for UUID ids
	// so ProviderAlbumPage hydrates straight from the shared TanStack cache.
	getAlbumBasicQuery(
		() => authStore.user?.id,
		() =>
			isValidMbid(data.albumId) && !localById && !isKnownLocalAlbumId(data.albumId)
				? data.albumId
				: ''
	);
	const localQuery = getLibraryAlbumDetailQuery(() => (localById ? data.albumId : ''));
	const localAlbum = $derived(localQuery.data);
	// A guess its files contradict owns no group: the album is its own page.
	const providerAlbumId = $derived(
		localAlbum && !localAlbum.guess_contradicted ? (localAlbum.release_group_mbid ?? null) : null
	);
	const matchedElsewhere = $derived(providerAlbumId !== null && providerAlbumId !== data.albumId);
	// An empty duplicate stays open on its own page when another live copy of
	// the same release group exists, instead of bouncing to the live copy.
	const needsCopiesCheck = $derived(
		Boolean(localAlbum && localAlbum.track_count === 0 && matchedElsewhere)
	);
	const copiesQuery = getLibraryAlbumCopiesQuery(() =>
		needsCopiesCheck && localAlbum ? localAlbum.id : ''
	);
	const copiesSettled = $derived(
		!needsCopiesCheck || copiesQuery.data !== undefined || copiesQuery.isError
	);
	const hasLiveSibling = $derived(
		(copiesQuery.data?.items ?? []).some((copy) => copy.track_count > 0)
	);
	// An edition chosen in the sheet can match a local album to a release
	// group; the page follows it there once the sheet is closed.
	const shouldRedirect = $derived(
		matchedElsewhere &&
			!editionSheet.open &&
			(!needsCopiesCheck || (copiesSettled && !hasLiveSibling))
	);

	$effect(() => {
		if (localAlbum && shouldRedirect) {
			void cacheCanonicalLibraryAlbumDetail(localAlbum);
			// The query (`?edition=choose`) goes along to the album's page, and a
			// live matched copy preserves its own id via `?copy=` so it opens itself.
			const params = new SvelteURLSearchParams(untrack(() => page.url.search));
			if (localAlbum.track_count > 0 && !params.has('copy')) {
				params.set('copy', localAlbum.id);
			}
			const search = params.toString();
			void goto(`${albumHref(providerAlbumId ?? data.albumId)}${search ? `?${search}` : ''}`, {
				replaceState: true
			});
		}
	});
</script>

{#if !statusSettled || localQuery.isLoading || (needsCopiesCheck && !copiesSettled) || shouldRedirect}
	<AlbumHeroSkeleton tracks />
{:else if localAlbum && (!providerAlbumId || matchedElsewhere)}
	<LocalAlbumPage albumId={localAlbum.id} />
{:else}
	<ProviderAlbumPage {data} {localAlbum} />
{/if}
