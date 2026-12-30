<!--
	One of Home's built-in widgets, drawn for the look, rows and covers per
	row the board hands it: the Your Music card, the drop zone, Now playing,
	the Discover teaser, and the shelves Home's answer carries. While Home's
	answer loads a shelf holds its place with a skeleton of its own shape.
	Whether a widget shows at all is the board's call, from `available`.
-->
<script lang="ts" module>
	import type { Component } from 'svelte';

	type LazyBuiltinKey =
		| 'listening_clock'
		| 'discover_preview_card'
		| 'weekly_exploration'
		| 'new_from_your_artists'
		| 'genre_list';

	// eslint-disable-next-line @typescript-eslint/no-explicit-any
	type AnyComponent = Component<any>;

	const LAZY_BUILTINS: Record<LazyBuiltinKey, () => Promise<{ default: AnyComponent }>> = {
		listening_clock: () => import('./ListeningClockWidget.svelte'),
		discover_preview_card: () =>
			import('$lib/features/discover/components/DiscoverTeaserBand.svelte'),
		weekly_exploration: () => import('$lib/features/discover/components/WeeklyExploration.svelte'),
		new_from_your_artists: () =>
			import('$lib/features/discover/components/NewFromYourArtists.svelte'),
		genre_list: () => import('$lib/features/genre/components/GenreGrid.svelte')
	};

	// eslint-disable-next-line svelte/prefer-svelte-reactivity
	const loadedBuiltins = new Map<LazyBuiltinKey, AnyComponent>();

	function isLazyBuiltin(key: string): key is LazyBuiltinKey {
		return Object.prototype.hasOwnProperty.call(LAZY_BUILTINS, key);
	}

	function loadLazyBuiltin(key: LazyBuiltinKey): Promise<AnyComponent> {
		const cached = loadedBuiltins.get(key);
		if (cached) return Promise.resolve(cached);
		return LAZY_BUILTINS[key]().then((mod) => {
			loadedBuiltins.set(key, mod.default);
			return mod.default;
		});
	}
</script>

<script lang="ts">
	import type { BoardLook } from '$lib/ui/board/layout';
	import Button from '$lib/ui/Button.svelte';
	import CarouselSkeleton from '$lib/ui/CarouselSkeleton.svelte';
	import HomeSection from '$lib/features/discover/components/HomeSection.svelte';
	import { genreRows } from '$lib/features/discover/components/sectionRows';
	import type { HomeResponse, SectionKey } from '$lib/features/discover/queries/types';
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

	// Kick off lazy chunk download as soon as the slot mounts so it races in parallel with /api/v3/home.
	// Read the module cache synchronously via $derived so cached chunks paint on frame 0 without flashing.
	let loadedLazy = $state.raw<AnyComponent | null>(null);
	let loadedFor = $state<LazyBuiltinKey | null>(null);
	let loadFailed = $state(false);
	let retryNonce = $state(0);

	const LazyWidget = $derived.by<AnyComponent | null>(() => {
		if (!isLazyBuiltin(widget)) return null;
		const cached = loadedBuiltins.get(widget);
		if (cached) return cached;
		return loadedFor === widget ? loadedLazy : null;
	});

	$effect(() => {
		void retryNonce;
		if (!isLazyBuiltin(widget)) {
			loadFailed = false;
			return;
		}
		if (loadedBuiltins.has(widget)) {
			loadFailed = false;
			return;
		}
		const target = widget;
		let cancelled = false;
		loadFailed = false;
		void loadLazyBuiltin(target)
			.then((comp) => {
				if (!cancelled) {
					loadedFor = target;
					loadedLazy = comp;
				}
			})
			.catch((error: unknown) => {
				console.error('Failed to load Home widget:', target, error);
				if (!cancelled) loadFailed = true;
			});
		return () => {
			cancelled = true;
		};
	});
</script>

{#snippet lazyError()}
	<p class="flex flex-wrap items-center gap-2 text-sm" role="alert">
		Couldn't load this widget.
		<Button variant="caps-link" size="xs" onclick={() => (retryNonce += 1)}>Retry</Button>
	</p>
{/snippet}

{#snippet shelfSkeleton()}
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
{/snippet}

{#if widget === 'your_music_card'}
	<YourMusicCard {look} />
{:else if widget === 'import_card'}
	<ImportCard />
{:else if widget === 'now_playing_card'}
	<HomeSectionNowPlaying />
{:else if widget === 'listening_clock'}
	{#if LazyWidget}
		<LazyWidget />
	{:else if loadFailed}
		{@render lazyError()}
	{:else}
		<div class="skeleton skeleton-shimmer h-36 w-full" aria-hidden="true"></div>
	{/if}
{:else if widget === 'discover_preview_card'}
	{#if home?.discover_preview}
		{#if LazyWidget}
			<LazyWidget preview={home.discover_preview} />
		{:else if loadFailed}
			{@render lazyError()}
		{:else}
			<div class="skeleton skeleton-shimmer h-28 w-full" aria-hidden="true"></div>
		{/if}
	{/if}
{:else if !home}
	{@render shelfSkeleton()}
{:else if content?.shape === 'weekly'}
	{#if LazyWidget}
		<LazyWidget section={content.weekly} madeFrom="home_shelf" {board} />
	{:else if loadFailed}
		{@render lazyError()}
	{:else}
		{@render shelfSkeleton()}
	{/if}
{:else if content?.shape === 'new_releases'}
	{#if LazyWidget}
		<LazyWidget
			releases={content.new_releases.releases.slice(0, RELEASES[rows - 1] ?? 6)}
			updatedAt={content.new_releases.updated_at ?? null}
			href={withBasePath('/discover/new-releases')}
			columns={look === 'wide' || look === 'full' ? 2 : 1}
		/>
	{:else if loadFailed}
		{@render lazyError()}
	{:else}
		<div class="skeleton skeleton-shimmer h-40 w-full" aria-hidden="true"></div>
	{/if}
{:else if content?.shape === 'shelf' && widget === 'genre_list'}
	{#if LazyWidget}
		<LazyWidget
			title={content.shelf.title}
			genres={genreRows(content.shelf)}
			board={{ look, rows }}
		/>
	{:else if loadFailed}
		{@render lazyError()}
	{:else}
		<div class="skeleton skeleton-shimmer h-36 w-full" aria-hidden="true"></div>
	{/if}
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
