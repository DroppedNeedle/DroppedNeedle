<script lang="ts">
	import { goto } from '$app/navigation';
	import { getBasicArtistQuery } from '$lib/features/artist/queries/ArtistQueries.svelte';
	import {
		cacheCanonicalLibraryArtistDetail,
		getLibraryArtistDetailQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import {
		artistHref,
		isKnownLocalArtistId,
		markKnownLocalArtistId
	} from '$lib/utils/entityRoutes';
	import { isValidMbid } from '$lib/utils/formatting';
	import LocalArtistPage from '$lib/features/artist/components/LocalArtistPage.svelte';
	import ProviderArtistPage from '$lib/features/artist/components/ProviderArtistPage.svelte';

	interface Props {
		data: { artistId: string };
	}

	let { data }: Props = $props();
	const localQuery = getLibraryArtistDetailQuery(() => data.artistId);
	const localArtist = $derived(localQuery.data ?? undefined);
	const providerArtistId = $derived(localArtist?.artist_mbid ?? null);
	$effect(() => {
		if (localArtist && localArtist.id === data.artistId && providerArtistId !== data.artistId) {
			markKnownLocalArtistId(data.artistId);
		}
	});
	// Warm the MusicBrainz basic read in parallel with local detail for UUID ids
	// so ProviderArtistPage hydrates straight from the shared TanStack cache.
	getBasicArtistQuery(
		() => data.artistId,
		() =>
			isValidMbid(data.artistId) &&
			!isKnownLocalArtistId(data.artistId) &&
			(!localArtist || providerArtistId === data.artistId)
	);
	const shouldRedirect = $derived(providerArtistId !== null && providerArtistId !== data.artistId);

	$effect(() => {
		if (localArtist && shouldRedirect) {
			void cacheCanonicalLibraryArtistDetail(localArtist);
			void goto(artistHref(providerArtistId ?? data.artistId), { replaceState: true });
		}
	});
</script>

{#if localQuery.isLoading || shouldRedirect}
	<div class="w-full max-w-7xl mx-auto px-2 py-4 sm:px-4 sm:py-8 lg:px-8">
		<div class="flex items-end gap-6">
			<div class="skeleton h-48 w-48 rounded-full"></div>
			<div class="mb-4 w-full max-w-xl space-y-4">
				<div class="skeleton h-12 w-3/4"></div>
				<div class="skeleton h-6 w-1/2"></div>
			</div>
		</div>
	</div>
{:else if localArtist && !providerArtistId}
	<LocalArtistPage artistId={localArtist.id} />
{:else}
	<ProviderArtistPage {data} {localArtist} />
{/if}
