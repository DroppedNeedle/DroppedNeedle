<!--
	One of Home's built-in widgets, drawn for the look, rows and covers per
	row the board hands it: the Your Music card, the drop zone, Now playing,
	the Discover teaser, and the shelves Home's answer carries. While Home's
	answer loads a shelf holds its place with a skeleton of its own shape.
	Whether a widget shows at all is the board's call, from `available`.
-->
<script lang="ts">
	import type { BoardLook } from '$lib/ui/board/layout';
	import CarouselSkeleton from '$lib/ui/CarouselSkeleton.svelte';
	import HomeSection from '$lib/features/discover/components/HomeSection.svelte';
	import NewFromYourArtists from '$lib/features/discover/components/NewFromYourArtists.svelte';
	import WeeklyExploration from '$lib/features/discover/components/WeeklyExploration.svelte';
	import DiscoverTeaserBand from '$lib/features/discover/components/DiscoverTeaserBand.svelte';
	import { genreRows } from '$lib/features/discover/components/sectionRows';
	import type { HomeResponse, SectionKey } from '$lib/features/discover/queries/types';
	import GenreGrid from '$lib/features/genre/components/GenreGrid.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { BuiltinHomeWidget } from '../queries/layouts.svelte';
	import HomeSectionNowPlaying from './HomeSectionNowPlaying.svelte';
	import ImportCard from './ImportCard.svelte';
	import YourMusicCard from './YourMusicCard.svelte';

	interface Props {
		widget: BuiltinHomeWidget;
		look: BoardLook;
		rows: number;
		perRow: number;
		/** Home's answer; undefined while it first loads. */
		home: HomeResponse | undefined;
		/** In the first screen: the first covers load without waiting. */
		eager?: boolean;
	}

	let { widget, look, rows, perRow, home, eager = false }: Props = $props();

	// where a shelf's head links to, and which shelves skip the hover preview
	const SHELF_LINKS: Partial<Record<SectionKey, { link: string; showPreview?: boolean }>> = {
		popular_albums: { link: '/popular' },
		trending_artists: { link: '/trending' },
		your_top_albums: { link: '/your-top', showPreview: false },
		recently_added: { link: '/library/albums', showPreview: false },
		library_artists: { link: '/library/artists' },
		library_albums: { link: '/library/albums' },
		latest_releases: { link: '/library/albums?sort=release_date', showPreview: false }
	};

	// New from your artists' rows for 1, 2 and 3 rows; the rest are a click away
	const RELEASES = [6, 10, 14];

	const content = $derived(home?.sections.find((section) => section.key === widget)?.content);
	const board = $derived({ look, rows, perRow });
	const shelfLink = $derived(SHELF_LINKS[widget as SectionKey]);
</script>

{#if widget === 'your_music_card'}
	<YourMusicCard {look} />
{:else if widget === 'import_card'}
	<ImportCard />
{:else if widget === 'now_playing_card'}
	<HomeSectionNowPlaying />
{:else if widget === 'discover_preview_card'}
	{#if home?.discover_preview}<DiscoverTeaserBand preview={home.discover_preview} />{/if}
{:else if !home}
	<div style:--dn-per={look === 'narrow' ? 1 : perRow} aria-hidden="true">
		<div class="skeleton skeleton-shimmer mb-4 h-7 w-40"></div>
		{#if look === 'narrow'}
			<div class="grid gap-2">
				{#each { length: [3, 5, 8][rows - 1] ?? 3 } as _, i (i)}
					<div class="skeleton skeleton-shimmer h-10 w-full"></div>
				{/each}
			</div>
		{:else}
			<div class="grid gap-5">
				{#each { length: rows } as _, i (i)}
					<CarouselSkeleton count={perRow} cardWidth="dn-board-tile" />
				{/each}
			</div>
		{/if}
	</div>
{:else if content?.shape === 'weekly'}
	<WeeklyExploration section={content.weekly} madeFrom="home_shelf" {board} />
{:else if content?.shape === 'new_releases'}
	<NewFromYourArtists
		releases={content.new_releases.releases.slice(0, RELEASES[rows - 1] ?? 6)}
		updatedAt={content.new_releases.updated_at ?? null}
		href={withBasePath('/discover/new-releases')}
		columns={look === 'wide' || look === 'full' ? 2 : 1}
	/>
{:else if content?.shape === 'shelf' && widget === 'genre_list'}
	<GenreGrid title={content.shelf.title} genres={genreRows(content.shelf)} board={{ look, rows }} />
{:else if content?.shape === 'shelf'}
	<HomeSection
		section={content.shelf}
		headerLink={shelfLink?.link}
		showPreview={shelfLink?.showPreview}
		{eager}
		madeFrom="home_shelf"
		{board}
	/>
{/if}
