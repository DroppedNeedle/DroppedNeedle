<!--
	Flagship /sound hub shell.
	Mounts Expressive ListPageHeader (FritFrame ON via AuthenticatedAppShell),
	Off state (admin setup Paper Island vs non-admin note), Indexing warm-up and
	progressive non-blocking banner, LibraryViewSwitch on view-aware tabs, and
	URL-synced Tabs across Sound Map, Journeys, By Ear Bench, Listening Clock,
	and Sound Tags.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { createQuery } from '@tanstack/svelte-query';
	import { AudioWaveform, Clock, Map as MapIcon, Route, Tags } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import type SoundBenchType from '$lib/features/discover/components/SoundBench.svelte';
	import { getDiscoverHomeV3QueryOptions } from '$lib/features/discover/queries/DiscoverV3Queries.svelte';
	import type { SoundBench as BenchModel } from '$lib/features/discover/queries/types';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import LibraryViewSwitch, {
		type LibraryView
	} from '$lib/features/library/components/LibraryViewSwitch.svelte';
	import { isCuratedSoundTag } from '$lib/features/library/state/rules/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import {
		getSoundClockQuery,
		getSoundMapQuery,
		getSoundStatusQuery,
		getSoundTagsQuery,
		type CuratedSoundTag,
		type SoundViewScope
	} from '../queries/soundQueries.svelte';
	import type SoundClockTabType from './SoundClockTab.svelte';
	import SoundIndexingBanner from './SoundIndexingBanner.svelte';
	import type SoundJourneysTabType from './SoundJourneysTab.svelte';
	import type SoundMapTabType from './SoundMapTab.svelte';
	import SoundOffCard from './SoundOffCard.svelte';
	import type SoundTagsTabType from './SoundTagsTab.svelte';

	type SoundHubTab = 'map' | 'journey' | 'bench' | 'clock' | 'tags';

	const VALID_TABS: readonly SoundHubTab[] = ['map', 'journey', 'bench', 'clock', 'tags'];
	const VALID_STEPS = new Set([5, 7, 12, 16]);
	const MAP_MIN_ALBUMS = 5;
	const JOURNEY_MIN_TRACKS = 2;

	const TABS: TabItem<SoundHubTab>[] = [
		{ id: 'map', label: 'Sound Map', icon: MapIcon },
		{ id: 'journey', label: 'Journeys', icon: Route },
		{ id: 'bench', label: 'By Ear Bench', icon: AudioWaveform },
		{ id: 'clock', label: 'Listening Clock', icon: Clock },
		{ id: 'tags', label: 'Sound Tags', icon: Tags }
	];

	const SOUND_TAB_LOADERS = {
		map: () => import('./SoundMapTab.svelte'),
		journey: () => import('./SoundJourneysTab.svelte'),
		bench: () => import('$lib/features/discover/components/SoundBench.svelte'),
		clock: () => import('./SoundClockTab.svelte'),
		tags: () => import('./SoundTagsTab.svelte')
	} as const;

	type SoundTabLoaders = {
		map: () => Promise<{ default: typeof SoundMapTabType }>;
		journey: () => Promise<{ default: typeof SoundJourneysTabType }>;
		bench: () => Promise<{ default: typeof SoundBenchType }>;
		clock: () => Promise<{ default: typeof SoundClockTabType }>;
		tags: () => Promise<{ default: typeof SoundTagsTabType }>;
	};

	interface Props {
		/** Optional override for lazy tab loaders (used by browser tests). */
		tabLoaders?: Partial<SoundTabLoaders>;
	}

	let { tabLoaders }: Props = $props();

	const integrations = useIntegrationStatus();
	const statusQuery = getSoundStatusQuery();
	const discoverQuery = createQuery(() => ({
		...getDiscoverHomeV3QueryOptions(authStore.user?.id),
		enabled:
			statusQuery.data?.enabled === true &&
			(statusQuery.data?.analysed_count ?? 0) > 0 &&
			activeTab === 'bench' &&
			!seedParam &&
			Boolean(authStore.user?.id)
	}));

	// URL-driven hub state (bi-directionally synced via replaceState).
	const activeTab = $derived.by<SoundHubTab>(() => {
		const raw = page.url.searchParams.get('tab');
		if (raw && (VALID_TABS as readonly string[]).includes(raw)) return raw as SoundHubTab;
		return 'map';
	});

	const showParam = $derived<LibraryView | undefined>(
		page.url.searchParams.get('show') === 'server' ? 'server' : undefined
	);
	const viewScope = $derived<SoundViewScope>(showParam === 'server' ? 'server' : 'mine');

	const seedParam = $derived(page.url.searchParams.get('seed')?.trim() || '');
	const fromParam = $derived(page.url.searchParams.get('from')?.trim() || '');
	const toParam = $derived(page.url.searchParams.get('to')?.trim() || '');
	const stepsParam = $derived.by(() => {
		const n = Number(page.url.searchParams.get('steps'));
		return VALID_STEPS.has(n) ? n : 7;
	});
	const albumParam = $derived(page.url.searchParams.get('album')?.trim() || '');
	const trackParam = $derived(page.url.searchParams.get('track')?.trim() || '');
	const selectedTags = $derived.by<CuratedSoundTag[]>(() => {
		const raw = page.url.searchParams.get('tag') ?? '';
		return raw
			.split(',')
			.map((slug) => slug.trim())
			.filter((slug, index, all): slug is CuratedSoundTag => {
				return isCuratedSoundTag(slug) && all.indexOf(slug) === index;
			})
			.slice(0, 3);
	});

	// Start the active tab's primary data read in parallel with statusQuery when
	// the shell already knows sound analysis is enabled, eliminating the 1-RTT
	// waterfall before the lazy tab chunk even finishes mounting.
	const soundPrefetchReady = $derived(
		integrations.current.sound_analysis === true &&
			statusQuery.data?.enabled !== false &&
			statusQuery.data?.state !== 'off' &&
			(statusQuery.data === undefined || statusQuery.data.analysed_count > 0)
	);
	getSoundMapQuery(
		() => viewScope,
		() =>
			soundPrefetchReady &&
			activeTab === 'map' &&
			(statusQuery.data === undefined || statusQuery.data.albums_mapped >= MAP_MIN_ALBUMS)
	);
	getSoundClockQuery(
		() => null,
		() => soundPrefetchReady && activeTab === 'clock'
	);
	getSoundTagsQuery(
		() => viewScope,
		() => selectedTags,
		() => soundPrefetchReady && activeTab === 'tags'
	);

	// Lazy-load each tab chunk on first activation so inactive tabs stay off /sound's entry bundle.
	let SoundMapTabComp = $state.raw<typeof SoundMapTabType | null>(null);
	let SoundJourneysTabComp = $state.raw<typeof SoundJourneysTabType | null>(null);
	let SoundBenchComp = $state.raw<typeof SoundBenchType | null>(null);
	let SoundClockTabComp = $state.raw<typeof SoundClockTabType | null>(null);
	let SoundTagsTabComp = $state.raw<typeof SoundTagsTabType | null>(null);
	let failedTab = $state<SoundHubTab | null>(null);
	let tabLoadAttempt = $state(0);

	function isTabLoaded(tab: SoundHubTab): boolean {
		switch (tab) {
			case 'map':
				return SoundMapTabComp !== null;
			case 'journey':
				return SoundJourneysTabComp !== null;
			case 'bench':
				return SoundBenchComp !== null;
			case 'clock':
				return SoundClockTabComp !== null;
			case 'tags':
				return SoundTagsTabComp !== null;
		}
	}

	$effect(() => {
		void tabLoadAttempt;
		const tab = activeTab;
		if (isTabLoaded(tab)) {
			untrack(() => {
				if (failedTab === tab) failedTab = null;
			});
			return;
		}
		let cancelled = false;
		untrack(() => {
			if (failedTab === tab) failedTab = null;
		});
		const load = tabLoaders?.[tab] ?? SOUND_TAB_LOADERS[tab];
		void load()
			.then((mod) => {
				if (cancelled) return;
				switch (tab) {
					case 'map':
						SoundMapTabComp = mod.default as typeof SoundMapTabType;
						break;
					case 'journey':
						SoundJourneysTabComp = mod.default as typeof SoundJourneysTabType;
						break;
					case 'bench':
						SoundBenchComp = mod.default as typeof SoundBenchType;
						break;
					case 'clock':
						SoundClockTabComp = mod.default as typeof SoundClockTabType;
						break;
					case 'tags':
						SoundTagsTabComp = mod.default as typeof SoundTagsTabType;
						break;
				}
			})
			.catch(() => {
				if (!cancelled) failedTab = tab;
			});
		return () => {
			cancelled = true;
		};
	});

	const isViewAwareTab = $derived(
		activeTab === 'map' || activeTab === 'journey' || activeTab === 'tags'
	);

	function updateUrl(patch: Record<string, string | null>) {
		const nextUrl = new URL(page.url);
		for (const [key, value] of Object.entries(patch)) {
			if (!value) nextUrl.searchParams.delete(key);
			else nextUrl.searchParams.set(key, value);
		}
		void goto(nextUrl, {
			replaceState: true,
			noScroll: true,
			keepFocus: true,
			state: page.state
		});
	}

	function selectTab(next: SoundHubTab) {
		updateUrl({ tab: next === 'map' ? null : next });
	}

	function handleViewChange(next: LibraryView | null) {
		updateUrl({ show: next === 'server' ? 'server' : null });
	}

	const headerSubtitle = $derived.by(() => {
		const s = statusQuery.data;
		if (!s || !s.enabled) return 'Map, bridge and tune your library by how it sounds';
		const trackWord = s.analysed_count === 1 ? 'analysed track' : 'analysed tracks';
		const albumWord = s.albums_mapped === 1 ? 'album' : 'albums';
		return `${s.analysed_count.toLocaleString()} ${trackWord} · ${s.albums_mapped.toLocaleString()} ${albumWord}`;
	});

	const seedTrackState = $derived(page.state.soundSeedTrack ?? null);

	const benchModel = $derived.by<BenchModel>(() => {
		const sections = discoverQuery.data?.sections ?? [];
		for (const section of sections) {
			if (section.content.shape === 'sound_bench') {
				return section.content.sound_bench;
			}
		}
		return {
			analysis_version: 1,
			model: statusQuery.data?.model_label ?? '',
			seed: null
		};
	});
</script>

<div class="min-h-[calc(100vh-200px)]">
	<ListPageHeader title="Sound" ticket="DN / CC 3.2 - SND" subtitle={headerSubtitle} longSubtitle />

	<div class="space-y-6 px-4 pb-12 sm:px-6 lg:px-8">
		<QueryBoundary query={statusQuery} what="the Sound engine">
			{#snippet children(status)}
				{#if !status.enabled || status.state === 'off'}
					<SoundOffCard isAdmin={authStore.isAdmin} totalTracks={status.total_tracks} />
				{:else if status.analysed_count === 0}
					<SoundIndexingBanner {status} compact={false} />
				{:else}
					{#if status.remaining_count > 0}
						<SoundIndexingBanner {status} compact={true} />
					{/if}

					<Tabs
						tabs={TABS}
						selected={activeTab}
						onselect={selectTab}
						label="Sound tools"
						idPrefix="sound-hub"
						look="box"
						scroll
					>
						{#snippet aside()}
							{#if isViewAwareTab}
								<div class="dn-sound-scope">
									<LibraryViewSwitch
										value={showParam}
										showNobody={false}
										onchange={handleViewChange}
									/>
								</div>
							{/if}
						{/snippet}

						<div class="pt-5">
							{#if failedTab === activeTab}
								<Card variant="note" padding="md">
									<p class="flex flex-wrap items-center gap-2 text-sm" role="alert">
										Couldn't load this tab.
										<Button variant="caps-link" size="xs" onclick={() => (tabLoadAttempt += 1)}>
											Try again
										</Button>
									</p>
								</Card>
							{:else if activeTab === 'map'}
								{#if status.albums_mapped < MAP_MIN_ALBUMS}
									<Card variant="note" padding="md">
										<p class="text-sm">
											The 2D Sound Map unlocks once at least {MAP_MIN_ALBUMS} albums have been analysed
											({status.albums_mapped} of {MAP_MIN_ALBUMS} ready so far). By Ear, Journeys and
											Sound Tags are already open above.
										</p>
									</Card>
								{:else if SoundMapTabComp}
									<SoundMapTabComp
										view={viewScope}
										spotlightTags={selectedTags}
										initialAlbumId={albumParam}
										initialTrackId={trackParam}
										journeyFromId={fromParam}
										journeyToId={toParam}
										journeySteps={stepsParam}
										enabled={true}
										ontagschange={(tags) =>
											updateUrl({ tag: tags.length > 0 ? tags.join(',') : null })}
										onalbumchange={(id) =>
											updateUrl({
												album: id || null,
												track: id && id === albumParam ? trackParam || null : null
											})}
										onopenjourney={(from, to, steps) =>
											updateUrl({ tab: 'journey', from, to, steps: String(steps) })}
										onclearroute={() => updateUrl({ from: null, to: null, steps: null })}
									/>
								{:else}
									<div class="skeleton h-96 w-full rounded-box" aria-busy="true"></div>
								{/if}
							{:else if activeTab === 'journey'}
								{#if status.analysed_count < JOURNEY_MIN_TRACKS}
									<Card variant="note" padding="md">
										<p class="text-sm">
											Sonic Journeys unlock once at least {JOURNEY_MIN_TRACKS} tracks have been analysed.
										</p>
									</Card>
								{:else if SoundJourneysTabComp}
									<SoundJourneysTabComp
										view={viewScope}
										fromTrackId={fromParam}
										toTrackId={toParam}
										steps={stepsParam}
										initialSeedTrack={seedTrackState}
										enabled={true}
										onparamschange={({ from, to, steps }) =>
											updateUrl({
												from: from || null,
												to: to || null,
												steps: steps === 7 ? null : String(steps)
											})}
										onplotonmap={(from, to, steps) =>
											updateUrl({ tab: null, from, to, steps: String(steps) })}
									/>
								{:else}
									<div class="skeleton h-72 w-full rounded-box" aria-busy="true"></div>
								{/if}
							{:else if activeTab === 'bench'}
								{#if SoundBenchComp}
									<SoundBenchComp
										bench={benchModel}
										initialSeedId={seedParam || null}
										initialSeedTrack={seedTrackState}
										onseedchange={(id) => updateUrl({ seed: id || null })}
									/>
								{:else}
									<div class="skeleton h-72 w-full rounded-box" aria-busy="true"></div>
								{/if}
							{:else if activeTab === 'clock'}
								{#if SoundClockTabComp}
									<SoundClockTabComp enabled={true} />
								{:else}
									<div class="skeleton h-72 w-full rounded-box" aria-busy="true"></div>
								{/if}
							{:else if activeTab === 'tags'}
								{#if SoundTagsTabComp}
									<SoundTagsTabComp
										view={viewScope}
										{selectedTags}
										enabled={true}
										ontagschange={(next) =>
											updateUrl({ tag: next.length > 0 ? next.join(',') : null })}
										onlocateonmap={(tags) =>
											updateUrl({ tab: null, tag: tags.length > 0 ? tags.join(',') : null })}
									/>
								{:else}
									<div class="skeleton h-72 w-full rounded-box" aria-busy="true"></div>
								{/if}
							{/if}
						</div>
					</Tabs>
				{/if}
			{/snippet}
		</QueryBoundary>
	</div>
</div>

<style>
	.dn-sound-scope {
		display: flex;
		width: 100%;
	}
	.dn-sound-scope :global(> *) {
		width: 100%;
	}
	@media (min-width: 1024px) {
		.dn-sound-scope {
			width: auto;
		}
		.dn-sound-scope :global(> *) {
			width: auto;
		}
	}
</style>
