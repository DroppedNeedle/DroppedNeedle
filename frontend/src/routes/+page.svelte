<script lang="ts">
	import { Download, Music, CircleAlert, Settings } from 'lucide-svelte';
	import HomeSection from '$lib/features/discover/components/HomeSection.svelte';
	import NewFromYourArtists from '$lib/features/discover/components/NewFromYourArtists.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import WeeklyExploration from '$lib/features/discover/components/WeeklyExploration.svelte';
	import ServicePromptCard, {
		promptsFor
	} from '$lib/features/discover/components/ServicePromptCard.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import GenreGrid from '$lib/features/genre/components/GenreGrid.svelte';
	import LiveUpdatingBadge from '$lib/ui/LiveUpdatingBadge.svelte';
	import type {
		ChartSection as HomeSectionType,
		NewReleaseSheet,
		SectionKey,
		SectionZone,
		WeeklyExploration as WeeklyExplorationSectionType
	} from '$lib/features/discover/queries/types';
	import { shelfOf, zoneSections } from '$lib/features/discover/queries/sections';
	import CarouselSkeleton from '$lib/ui/CarouselSkeleton.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { genreRows } from '$lib/features/discover/components/sectionRows';
	import { formatLastUpdated, getGreeting } from '$lib/utils/formatting';
	import { isDismissed } from '$lib/features/discover/state/dismissedPrompts';
	import HomeSectionNowPlaying from '$lib/features/home/components/HomeSectionNowPlaying.svelte';
	import HomeEntryCards from '$lib/features/home/components/HomeEntryCards.svelte';
	import HomeEmptyLibrary from '$lib/features/home/components/HomeEmptyLibrary.svelte';
	import DiscoverTeaserBand from '$lib/features/discover/components/DiscoverTeaserBand.svelte';
	import YearHomeTicket from '$lib/features/year/components/YearHomeTicket.svelte';
	import { getHomeQuery } from '$lib/features/home/queries/home.svelte';
	import { useDiscoverActivity } from '$lib/features/discover/queries/DiscoverDemand.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import {
		getSectionPrefsQuery,
		isHomeCard,
		switchesFor,
		type HomeCard
	} from '$lib/features/settings/queries/section-prefs.svelte';

	useDiscoverActivity(() => ({ feature: 'home' }));

	const homeQuery = getHomeQuery();
	const homePrefs = getSectionPrefsQuery();
	const preferences = $derived(switchesFor(homePrefs.data?.pages.home ?? [], authStore.isTrusted));
	const hidden = $derived(
		new Set(preferences.filter((entry) => !entry.enabled).map((entry) => entry.key))
	);
	// a section that cannot show here (an unlinked service) counts as off
	const isOff = (entry: (typeof preferences)[number]) => !entry.enabled || !entry.available;
	const allHidden = $derived(preferences.length > 0 && preferences.every(isOff));
	// every shelf off: the page's cards may still show, but no shelf is coming
	const shelvesOff = $derived(
		preferences.length > 0 && preferences.filter((entry) => !isHomeCard(entry.key)).every(isOff)
	);
	// every card shows until the switches are read, so nothing below moves up
	const show = (key: HomeCard) => !hidden.has(key);
	// the server leaves switched-off sections out, and a save refetches Home
	const homeData = $derived(homeQuery.data);
	const loading = $derived(homeQuery.isLoading);
	const isUpdating = $derived(homeQuery.isRefetching);
	const lastUpdated = $derived(homeQuery.dataUpdatedAt ? new Date(homeQuery.dataUpdatedAt) : null);

	type Block =
		| {
				key: SectionKey;
				kind: 'section';
				section: HomeSectionType;
				link?: string;
				showPreview?: boolean;
		  }
		| { key: SectionKey; kind: 'weekly'; section: WeeklyExplorationSectionType }
		| { key: SectionKey; kind: 'releases'; sheet: NewReleaseSheet };

	// rows New from your artists shows on Home; the rest are a click away
	const HOME_RELEASES = 6;

	// where a shelf's header links to, and which shelves skip the hover preview
	const SHELF_LINKS: Partial<Record<SectionKey, { link: string; showPreview?: boolean }>> = {
		popular_albums: { link: '/popular' },
		trending_artists: { link: '/trending' },
		your_top_albums: { link: '/your-top', showPreview: false },
		recently_added: { link: '/library/albums', showPreview: false },
		library_artists: { link: '/library/artists' },
		library_albums: { link: '/library/albums' },
		latest_releases: { link: '/library/albums?sort=release_date', showPreview: false }
	};

	function blocks(zone: SectionZone): Block[] {
		return zoneSections(homeData?.sections, zone).flatMap((entry): Block[] => {
			const { content, key } = entry;
			if (content.shape === 'weekly') return [{ key, kind: 'weekly', section: content.weekly }];
			if (content.shape === 'new_releases')
				return [{ key, kind: 'releases', sheet: content.new_releases }];
			if (content.shape !== 'shelf') return [];
			const shelf = SHELF_LINKS[key];
			return [
				{
					key,
					kind: 'section',
					section: content.shelf,
					link: shelf ? withBasePath(shelf.link) : undefined,
					showPreview: shelf?.showPreview
				}
			];
		});
	}

	let whatsHotBlocks = $derived(blocks('whats_hot'));
	let forYouBlocks = $derived(blocks('for_you'));
	let genreList = $derived(shelfOf(homeData?.sections, 'genre_list'));
	let postGenreSections = $derived(blocks('your_library'));
	let hasContent = $derived((homeData?.sections.length ?? 0) > 0);
	let servicePrompts = $derived(promptsFor(homeData?.service_prompts || [], authStore.isAdmin));
	// skeletons hold the shelves' place, unless every shelf is off
	let shelvesLoading = $derived(loading && !homeData && !shelvesOff);
	let downloadClientConfigured = $derived(homeData?.integration_status?.download_client ?? true);
	let downloadClientPrompt = $derived(servicePrompts.find((p) => p.service === 'download-client'));
	// the welcome card stands in for the other cards until a download source is set
	let welcome = $derived(!downloadClientConfigured && !!downloadClientPrompt);

	const getOtherPrompts = () => {
		return servicePrompts.filter((p) => p.service !== 'download-client' && !isDismissed(p.service));
	};
	let otherPrompts = $derived(getOtherPrompts());

	function handlePromptDismiss(_service: string) {
		otherPrompts = getOtherPrompts();
	}
</script>

<svelte:head>
	<title>Home - DroppedNeedle</title>
</svelte:head>

{#snippet releases(sheet: NewReleaseSheet)}
	<section class="mb-6 sm:mb-8">
		<NewFromYourArtists
			releases={sheet.releases.slice(0, HOME_RELEASES)}
			updatedAt={sheet.updated_at ?? null}
			href={withBasePath('/discover/new-releases')}
		/>
	</section>
{/snippet}

<div class="min-h-[calc(100vh-200px)]">
	<header
		class="flex flex-col gap-4 px-4 pt-8 pb-6 sm:px-6 sm:pt-10 sm:pb-8 md:flex-row md:items-start md:justify-between lg:px-8"
	>
		<div class="min-w-0">
			<h1 class="greeting font-display text-title">
				<Music class="greeting-note" aria-hidden="true" />
				{getGreeting()}
			</h1>
			{#if !allHidden}
				<p class="mt-3 max-w-xl text-base text-muted">
					Discover music, explore your library, and find new favorites.
				</p>
			{/if}
		</div>
		<div class="flex flex-col gap-4 md:shrink-0 md:flex-row md:items-center md:gap-5 lg:gap-6">
			<div
				class="order-1 flex shrink-0 items-center justify-between gap-4 md:order-2 md:flex-col md:items-end md:pt-2"
			>
				{#if !allHidden && (isUpdating || homeData?.refreshing)}
					<LiveUpdatingBadge label="Refreshing" />
				{:else if !allHidden && lastUpdated && !loading}
					<span class="header-meta text-muted">Updated {formatLastUpdated(lastUpdated)}</span>
				{/if}
				<a
					href={withBasePath('/settings?tab=home')}
					class="header-meta customise ml-auto md:ml-0"
					title="Choose which sections appear here"
				>
					<Settings class="size-4" aria-hidden="true" />
					Customise
				</a>
			</div>
			{#if show('year_in_review_card')}
				<YearHomeTicket class="order-2 md:order-1" />
			{/if}
		</div>
	</header>

	{#if show('your_music_card') || (authStore.isTrusted && show('import_card'))}
		<div class="mb-8 px-4 sm:mb-10 sm:px-6 lg:px-8">
			<HomeEntryCards showMusic={show('your_music_card')} showImport={show('import_card')} />
		</div>
	{/if}

	{#if !allHidden && homeQuery.error && !homeData}
		<ServiceErrorState error={homeQuery.error} what="Home" onretry={() => homeQuery.refetch()} />
	{:else}
		<!-- a render error in any section degrades to the failed card below instead
		     of crashing the whole SPA (the #147 freeze) -->
		<svelte:boundary>
			<div
				class="space-y-6 px-4 sm:space-y-8 sm:px-6 lg:px-8"
				class:is-refreshing={homeData?.refreshing}
			>
				{#if welcome && downloadClientPrompt}
					<Card
						class="relative overflow-hidden border-2 border-accent/40 bg-linear-to-br from-accent/20 via-accent/10 to-base-200 shadow-xl"
					>
						<div class="flex flex-col items-center gap-2 py-6 text-center stagger-fade-in">
							<Music class="h-16 w-16 mb-4 animate-float text-accent" />
							<CardTitle class="block text-2xl sm:text-4xl lg:text-5xl font-bold mb-2">
								Welcome to <span class="text-primary">DroppedNeedle</span>!
							</CardTitle>
							<p class="text-muted max-w-lg mb-6">
								Connect a download source to fetch your requests. Until then, requests wait.
							</p>
							<div class="flex flex-wrap justify-center gap-2 mb-6">
								{#each downloadClientPrompt.features as feature (feature)}
									<span class="badge badge-accent badge-lg">{feature}</span>
								{/each}
							</div>
							<Button
								variant="accent"
								size="lg"
								icon={Download}
								href={withBasePath('/settings?tab=download-client')}
							>
								Configure Download Client
							</Button>
						</div>
					</Card>
				{/if}

				{#if otherPrompts.length > 0 && !welcome}
					<div class="space-y-3">
						{#each otherPrompts as prompt, i (`prompt-${i}`)}
							<ServicePromptCard {prompt} ondismiss={handlePromptDismiss} />
						{/each}
					</div>
				{/if}

				{#if show('now_playing_card')}<HomeSectionNowPlaying />{/if}

				{#if shelvesLoading}
					<section>
						<div class="skeleton skeleton-shimmer mb-4 h-6 w-40"></div>
						<CarouselSkeleton />
					</section>
				{:else}
					{#if whatsHotBlocks.length > 0}
						<div class="discover-section-enter">
							{#each whatsHotBlocks as block, i (block.key)}
								{#if block.kind === 'section'}
									<HomeSection
										section={block.section}
										headerLink={block.link}
										showPreview={block.showPreview}
										eager={i < 2}
										madeFrom="home_shelf"
									/>
								{:else if block.kind === 'weekly'}
									<WeeklyExploration section={block.section} madeFrom="home_shelf" />
								{:else}
									{@render releases(block.sheet)}
								{/if}
							{/each}
						</div>
					{/if}

					{#if show('discover_preview_card') && homeData?.discover_preview}
						<div class="discover-section-enter">
							<DiscoverTeaserBand preview={homeData.discover_preview} />
						</div>
					{/if}

					{#if forYouBlocks.length > 0}
						<div class="discover-section-enter">
							{#each forYouBlocks as block (block.key)}
								{#if block.kind === 'section'}
									<HomeSection
										section={block.section}
										headerLink={block.link}
										showPreview={block.showPreview}
										madeFrom="home_shelf"
									/>
								{:else if block.kind === 'weekly'}
									<WeeklyExploration section={block.section} madeFrom="home_shelf" />
								{:else}
									{@render releases(block.sheet)}
								{/if}
							{/each}
						</div>
					{/if}
				{/if}

				{#if shelvesLoading}
					<section>
						<div class="skeleton skeleton-shimmer mb-4 h-6 w-36"></div>
						<div
							class="grid grid-cols-2 gap-2 sm:grid-cols-3 sm:gap-3 md:grid-cols-4 lg:grid-cols-5"
						>
							{#each Array(10) as _, i (`genre-skeleton-${i}`)}
								<div class="skeleton skeleton-shimmer h-20 rounded-lg sm:h-24"></div>
							{/each}
						</div>
					</section>
				{:else if genreList}
					<GenreGrid title={genreList.title} genres={genreRows(genreList)} />
				{/if}

				{#if shelvesLoading}
					{#each Array(4) as _, i (`post-genre-skeleton-${i}`)}
						<section>
							<div class="skeleton skeleton-shimmer mb-4 h-6 w-32"></div>
							<CarouselSkeleton showSubtitle={false} />
						</section>
					{/each}
				{:else if postGenreSections.length > 0}
					<div class="discover-section-enter">
						{#each postGenreSections as block (block.key)}
							{#if block.kind === 'section'}
								<HomeSection
									section={block.section}
									headerLink={block.link}
									showPreview={block.showPreview}
									madeFrom="home_shelf"
								/>
							{:else if block.kind === 'releases'}
								{@render releases(block.sheet)}
							{/if}
						{/each}
					</div>
				{/if}

				<!-- every shelf off is the person's choice, not an empty library -->
				{#if !shelvesOff && !loading && !hasContent && servicePrompts.length === 0}
					<HomeEmptyLibrary />
				{/if}
			</div>

			{#snippet failed(_error, reset)}
				<div class="flex flex-col items-center justify-center py-12 sm:py-16">
					<CircleAlert class="mb-4 h-12 w-12 sm:mb-6 sm:h-14 sm:w-14 text-muted" />
					<h2 class="mb-2 text-center text-xl font-bold sm:text-2xl">Something Went Wrong</h2>
					<p class="mb-6 max-w-md px-4 text-center text-sm text-muted sm:text-base">
						Part of the Home page failed to render. The rest of the app still works.
					</p>
					<Button variant="primary" onclick={() => reset()}>Try Again</Button>
				</div>
			{/snippet}
		</svelte:boundary>
	{/if}
</div>

<style>
	.greeting {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		font-size: clamp(3.5rem, 18vw, 5.5rem);
		line-height: 0.92;
	}
	.greeting :global(.greeting-note) {
		display: none;
		width: 0.6em;
		height: 0.6em;
		flex-shrink: 0;
	}
	@media (min-width: 768px) {
		.greeting :global(.greeting-note) {
			display: block;
		}
	}

	.header-meta {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
	}
	.customise {
		min-height: 2rem;
		border-radius: 0.25rem;
		color: var(--dn-title);
	}
	.customise:hover {
		text-decoration: underline;
		text-underline-offset: 3px;
	}
</style>
