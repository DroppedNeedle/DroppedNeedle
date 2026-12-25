<!--
	Flagship /sound hub shell.
	Mounts Expressive ListPageHeader (FritFrame ON via AuthenticatedAppShell),
	Off state (admin setup Paper Island vs non-admin note), Indexing warm-up and
	progressive non-blocking banner, LibraryViewSwitch on view-aware tabs, and
	URL-synced Tabs across Sound Map, Journeys, By Ear Bench, Listening Clock,
	and Sound Tags.
-->
<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';
	import { AudioWaveform, Clock, Map as MapIcon, Route, Tags } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import SoundBench from '$lib/features/discover/components/SoundBench.svelte';
	import { getDiscoverHomeV3QueryOptions } from '$lib/features/discover/queries/DiscoverV3Queries.svelte';
	import type { SoundBench as BenchModel } from '$lib/features/discover/queries/types';
	import LibraryViewSwitch, {
		type LibraryView
	} from '$lib/features/library/components/LibraryViewSwitch.svelte';
	import { isCuratedSoundTag } from '$lib/features/library/state/rules/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import {
		getSoundStatusQuery,
		type CuratedSoundTag,
		type SoundViewScope
	} from '../queries/soundQueries.svelte';
	import SoundClockTab from './SoundClockTab.svelte';
	import SoundIndexingBanner from './SoundIndexingBanner.svelte';
	import SoundJourneysTab from './SoundJourneysTab.svelte';
	import SoundMapTab from './SoundMapTab.svelte';
	import SoundOffCard from './SoundOffCard.svelte';
	import SoundTagsTab from './SoundTagsTab.svelte';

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
		return `${s.analysed_count.toLocaleString()} ${trackWord} · ${s.albums_mapped.toLocaleString()} ${albumWord} · ${s.model_label}`;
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
			model: statusQuery.data?.model_label ?? 'MSD MusiCNN',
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
							{#if activeTab === 'map'}
								{#if status.albums_mapped < MAP_MIN_ALBUMS}
									<Card variant="note" padding="md">
										<p class="text-sm">
											The 2D Sound Map unlocks once at least {MAP_MIN_ALBUMS} albums have been analysed
											({status.albums_mapped} of {MAP_MIN_ALBUMS} ready so far). By Ear, Journeys and
											Sound Tags are already open above.
										</p>
									</Card>
								{:else}
									<SoundMapTab
										view={viewScope}
										spotlightTags={selectedTags}
										initialAlbumId={albumParam}
										journeyFromId={fromParam}
										journeyToId={toParam}
										journeySteps={stepsParam}
										enabled={true}
										ontagschange={(tags) =>
											updateUrl({ tag: tags.length > 0 ? tags.join(',') : null })}
										onalbumchange={(id) => updateUrl({ album: id || null })}
										onopenjourney={(from, to, steps) =>
											updateUrl({ tab: 'journey', from, to, steps: String(steps) })}
										onclearroute={() => updateUrl({ from: null, to: null, steps: null })}
									/>
								{/if}
							{:else if activeTab === 'journey'}
								{#if status.analysed_count < JOURNEY_MIN_TRACKS}
									<Card variant="note" padding="md">
										<p class="text-sm">
											Sonic Journeys unlock once at least {JOURNEY_MIN_TRACKS} tracks have been analysed.
										</p>
									</Card>
								{:else}
									<SoundJourneysTab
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
								{/if}
							{:else if activeTab === 'bench'}
								<SoundBench
									bench={benchModel}
									initialSeedId={seedParam || null}
									initialSeedTrack={seedTrackState}
									onseedchange={(id) => updateUrl({ seed: id || null })}
								/>
							{:else if activeTab === 'clock'}
								<SoundClockTab enabled={true} />
							{:else if activeTab === 'tags'}
								<SoundTagsTab
									view={viewScope}
									{selectedTags}
									enabled={true}
									ontagschange={(next) =>
										updateUrl({ tag: next.length > 0 ? next.join(',') : null })}
									onlocateonmap={(tags) =>
										updateUrl({ tab: null, tag: tags.length > 0 ? tags.join(',') : null })}
								/>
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
