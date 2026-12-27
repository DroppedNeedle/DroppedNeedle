<!--
	The ordered Discover sections under the weekly set: JumpTabs strip, wide and
	paired half-width shelves, error boundary, and the Playlist Discovery modal.
-->
<script lang="ts">
	import {
		CircleAlert,
		LayoutGrid,
		Library,
		Music,
		SlidersHorizontal,
		Sparkles
	} from 'lucide-svelte';
	import GenreGrid from '$lib/features/genre/components/GenreGrid.svelte';
	import { getSectionPrefsQuery } from '$lib/features/settings/queries/section-prefs.svelte';
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import Button, { type KitIcon } from '$lib/ui/Button.svelte';
	import CarouselSkeleton from '$lib/ui/CarouselSkeleton.svelte';
	import JumpTabs from '$lib/ui/JumpTabs.svelte';
	import SectionDivider from '$lib/ui/SectionDivider.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { getDiscoverHomeV3Query } from '../queries/DiscoverV3Queries.svelte';
	import {
		gapsOf,
		mixesOf,
		newReleasesOf,
		ownShelvesOf,
		shelfOf,
		shelvesOf,
		stateOf,
		weeklyOf
	} from '../queries/sections';
	import type {
		ChartSection,
		Gap,
		NewReleaseSheet,
		OwnShelves,
		PageSection,
		SectionKey,
		SectionState,
		SectionZone,
		SoundBench as Bench
	} from '../queries/types';
	import { soundAnalysisHint } from '../state/soundAnalysisHint.svelte';
	import DailyMixes from './DailyMixes.svelte';
	import DiscoverPlaylistBand from './DiscoverPlaylistBand.svelte';
	import FromYourShelves from './FromYourShelves.svelte';
	import GapsShelf from './GapsShelf.svelte';
	import HomeSection from './HomeSection.svelte';
	import NewFromYourArtists from './NewFromYourArtists.svelte';
	import PlayableSection from './PlayableSection.svelte';
	import PlaylistDiscoveryModal from './PlaylistDiscoveryModal.svelte';
	import RadioCard from './RadioCard.svelte';
	import SectionStateLine from './SectionStateLine.svelte';
	import SoundAnalysisHint from './SoundAnalysisHint.svelte';
	import SoundBenchTeaser from './SoundBenchTeaser.svelte';
	import WeeklyExploration from './WeeklyExploration.svelte';
	import { albumRows, genreRows } from './sectionRows';

	interface Props {
		discoverQuery: ReturnType<typeof getDiscoverHomeV3Query>;
	}

	let { discoverQuery }: Props = $props();

	let playlistDiscoverOpen = $state(false);

	const sectionPrefsQuery = getSectionPrefsQuery();
	const discoverPrefs = $derived(sectionPrefsQuery.data?.pages?.discover ?? []);
	// client-only chrome: the backend can't blank an action card, so filter here
	const playlistDiscoveryEnabled = $derived(
		discoverPrefs.find((s) => s.key === 'playlist_discovery')?.enabled ?? true
	);
	const discoverData = $derived(discoverQuery.data ?? null);
	const sectionsUpdating = $derived(!!discoverData?.refreshing);

	const sections = $derived(discoverData?.sections);
	const weekly = $derived(weeklyOf(sections));
	const dailyMixes = $derived(mixesOf(sections));
	const radioSections = $derived(shelvesOf(sections, 'radio_sections'));
	const gaps = $derived(gapsOf(sections));
	const genreList = $derived(shelfOf(sections, 'genre_list'));
	const sectionStates = $derived(discoverData?.section_states ?? []);
	// while sound analysis is off, an admin sees a note in By ear's place
	const soundHint = soundAnalysisHint();

	// A section that is not on the page but says how it stands takes its
	// place in its zone, named and ordered as the section settings list it.
	type Entry = { key: SectionKey; zone: SectionZone; section: PageSection | null };
	let entries = $derived.by((): Entry[] => {
		const shown = new Set((sections ?? []).map((section) => section.key));
		const rank = new Map(discoverPrefs.map((pref, i) => [pref.key, i]));
		const absent = sectionStates
			.filter((state) => !shown.has(state.key) && rank.has(state.key))
			.filter((state) => state.key !== 'weekly_set')
			.map((state): Entry => ({ key: state.key, zone: state.zone, section: null }));
		const list: Entry[] = [
			...(sections ?? []).map((section) => ({ key: section.key, zone: section.zone, section })),
			...absent
		];
		if (soundHint.show && !list.some((entry) => entry.key === 'sound_bench'))
			list.push({ key: 'sound_bench', zone: 'from_your_library', section: null });
		const at = (key: SectionKey) => rank.get(key) ?? Number.MAX_SAFE_INTEGER;
		return list.sort((a, b) => at(a.key) - at(b.key));
	});
	const titleOfSection = (key: SectionKey) => discoverPrefs.find((p) => p.key === key)?.title ?? '';

	// Each section is a block with a width: a wide block takes a row of its
	// own, and two half blocks next to each other share one.
	type Kicker = { label: string; icon: KitIcon };
	type Block = {
		id: string;
		width: 'wide' | 'half';
		/** The zone strip's link, for the first block of a zone. */
		nav?: { id: string; label: string };
		kicker?: Kicker;
		/** How the section stands, when it is not plainly built. */
		state?: SectionState;
	} & (
		| { kind: 'weekly' | 'playlist' }
		| { kind: 'mixes' | 'radio' | 'genres-browse' }
		| { kind: 'shelf'; shelf: ChartSection; key: SectionKey; playable: boolean }
		| { kind: 'new-releases'; sheet: NewReleaseSheet }
		| { kind: 'gaps'; gaps: Gap[] }
		| { kind: 'own-shelves'; shelves: OwnShelves }
		| { kind: 'sound-bench'; bench: Bench }
		| { kind: 'sound-hint' }
		| { kind: 'state'; title: string; state: SectionState }
	);

	const ZONES: Partial<Record<SectionZone, { id: string; nav: string } & Kicker>> = {
		made_for_you: { id: 'zone-made', nav: 'Made For You', label: 'Made For You', icon: Sparkles },
		new_and_fresh: { id: 'zone-fresh', nav: 'New', label: 'New & Fresh', icon: Music },
		from_your_library: {
			id: 'zone-library',
			nav: 'Your Library',
			label: 'From Your Library',
			icon: Library
		},
		browse_genres: { id: 'zone-genres', nav: 'Genres', label: 'Browse Genres', icon: LayoutGrid }
	};

	// zones that come before the playlist band
	const EARLY_ZONES = new Set<SectionZone>(['essentials', 'for_you']);

	let blocks = $derived.by(() => {
		const list: Block[] = [];
		const seenZones: SectionZone[] = [];
		let playlistPlaced = false;
		const placePlaylist = () => {
			if (playlistPlaced) return;
			playlistPlaced = true;
			if (playlistDiscoveryEnabled)
				list.push({
					id: 'zone-playlist',
					kind: 'playlist',
					width: 'wide',
					nav: { id: 'zone-playlist', label: 'Playlist' }
				});
		};

		for (const { key, zone, section } of entries) {
			if (key === 'weekly_set') continue;
			if (!EARLY_ZONES.has(zone)) placePlaylist();

			const zoneInfo = ZONES[zone];
			const id = `section-${key}`;
			const kicker = zoneInfo ? { label: zoneInfo.label, icon: zoneInfo.icon } : undefined;
			// the first block a zone places carries its strip link; a zone's
			// later wide blocks drop the repeated kicker
			const place = (block: Block) => {
				if (zoneInfo && !seenZones.includes(zone)) {
					seenZones.push(zone);
					block.id = zoneInfo.id;
					block.nav = { id: zoneInfo.id, label: zoneInfo.nav };
				} else if (block.width === 'wide') {
					block.kicker = undefined;
				}
				list.push(block);
			};
			const state = stateOf(sectionStates, key) ?? undefined;

			if (!section) {
				if (key === 'sound_bench' && !state && soundHint.show)
					place({ id, kind: 'sound-hint', width: 'half', kicker });
				else if (state)
					place({ id, kind: 'state', width: 'half', kicker, title: titleOfSection(key), state });
				continue;
			}
			const { content } = section;
			const placed = list.length;

			if (key === 'weekly_exploration') {
				if (weekly)
					list.push({
						id: 'zone-weekly',
						kind: 'weekly',
						width: 'half',
						nav: { id: 'zone-weekly', label: 'Weekly' }
					});
			} else if (key === 'daily_mixes' || key === 'radio_sections') {
				if ((key === 'daily_mixes' ? dailyMixes : radioSections).length)
					place({
						id,
						kind: key === 'daily_mixes' ? 'mixes' : 'radio',
						width: 'wide',
						kicker
					});
			} else if (key === 'genre_list') {
				if (genreList) place({ id, kind: 'genres-browse', width: 'half', kicker });
			} else if (content.shape === 'new_releases') {
				place({ id, kind: 'new-releases', width: 'wide', kicker, sheet: content.new_releases });
			} else if (content.shape === 'gaps') {
				place({ id, kind: 'gaps', width: 'wide', kicker, gaps: content.gaps });
			} else if (content.shape === 'own_shelves') {
				place({ id, kind: 'own-shelves', width: 'wide', kicker, shelves: content.own_shelves });
			} else if (content.shape === 'sound_bench') {
				place({ id, kind: 'sound-bench', width: 'wide', kicker, bench: content.sound_bench });
			} else if (content.shape === 'shelf') {
				place({
					id,
					kind: 'shelf',
					width: 'half',
					kicker,
					shelf: content.shelf,
					key,
					playable: zone === 'new_and_fresh'
				});
			}
			if (state && list.length > placed) list[placed].state = state;
		}
		placePlaylist();
		return list;
	});

	// consecutive half blocks pair up; a half with no half neighbour runs wide
	let rows = $derived.by(() => {
		const out: Block[][] = [];
		for (let i = 0; i < blocks.length; i++) {
			const block = blocks[i];
			const next = blocks[i + 1];
			if (block.width === 'half' && next?.width === 'half') {
				out.push([block, next]);
				i++;
			} else {
				out.push([block]);
			}
		}
		return out;
	});

	let zones = $derived(blocks.flatMap((block) => (block.nav ? [block.nav] : [])));

	// covers the page already shows, for the playlist band's sleeves: the
	// gaps first, then the person's own shelves, the new releases and the mixes
	let bandCovers = $derived.by(() => {
		const own = ownShelvesOf(sections);
		const ids = [
			...gaps.flatMap((gap) => [gap.album, ...gap.held]),
			...(own ? [...own.played_a_lot, ...own.never_played].map((row) => row.album) : []),
			...(newReleasesOf(sections)?.releases ?? []).map((row) => row.album),
			...dailyMixes.flatMap((mix) => mix.tracks.map((track) => track.album)),
			...radioSections.flatMap((shelf) => albumRows(shelf))
		]
			.map((album) => album.musicbrainz_id)
			.filter((id): id is string => !!id);
		return ids.filter((id, i) => ids.indexOf(id) === i).slice(0, 4);
	});
</script>

{#if discoverQuery.error && !discoverData}
	<div class="dn-discover-col">
		<ServiceErrorState
			error={discoverQuery.error}
			what="Discover"
			onretry={() => discoverQuery.refetch()}
		/>
	</div>
{:else if !discoverData}
	<div class="dn-discover-col space-y-8 pt-10" aria-label="Loading Discover sections">
		{#each ['Made For You', 'New & Fresh'] as label (label)}
			<section>
				<SectionDivider {label} updating />
				<CarouselSkeleton />
			</section>
		{/each}
	</div>
{:else}
	<!-- a render error in any section degrades to the failed card below instead
	     of crashing the whole SPA (the #147 freeze) -->
	<svelte:boundary>
		<div class="dn-discover__under">
			<JumpTabs sections={zones} look="pills" label="Jump to a discover section">
				{#snippet actions()}
					<Button
						variant="ghost"
						size="xs"
						icon={SlidersHorizontal}
						href={profileHref('discover-sections')}
						title="Choose which sections appear here"
					>
						<span class="hidden sm:inline">Customise</span>
					</Button>
				{/snippet}
			</JumpTabs>

			<div class="dn-discover-col dn-discover-rows">
				{#each rows as row (row.map((block) => block.id).join('+'))}
					<div class="dn-discover-row" class:dn-discover-row--pair={row.length === 2}>
						{#each row as block, i (block.id)}
							<div
								id={block.id}
								class="dn-discover-block scroll-mt-32"
								class:dn-discover-block--ruled={i === 1 && block.kind === 'genres-browse'}
							>
								{@render blockBody(block, row.length === 2)}
							</div>
						{/each}
					</div>
				{/each}
			</div>
		</div>

		{#snippet failed(_error, reset)}
			<div class="flex flex-col items-center justify-center py-12 sm:py-16">
				<CircleAlert class="mb-4 h-12 w-12 sm:mb-6 sm:h-14 sm:w-14 text-muted" />
				<p class="mb-6 max-w-md px-4 text-center text-sm text-muted sm:text-base">
					Part of the Discover page failed to render. The rest of the app still works.
				</p>
				<Button variant="primary" onclick={() => reset()}>Try Again</Button>
			</div>
		{/snippet}
	</svelte:boundary>
{/if}

{#snippet kickerRow(kicker: Kicker | undefined)}
	{#if kicker}
		{@const Icon = kicker.icon}
		<SectionDivider label={kicker.label} updating={sectionsUpdating}>
			{#snippet icon()}<Icon class="h-3.5 w-3.5" />{/snippet}
		</SectionDivider>
	{/if}
{/snippet}

{#snippet blockStateLine(block: Block)}
	{#if block.state && block.kind !== 'state'}
		<div class="mb-3">
			<SectionStateLine status={block.state} />
		</div>
	{/if}
{/snippet}

{#snippet blockBody(block: Block, paired: boolean)}
	{@const stateLine = block.state && block.kind !== 'state' ? blockStateLine : undefined}
	{#if block.kind === 'weekly' && weekly}
		<WeeklyExploration madeFrom="discover_shelf" section={weekly} updating={sectionsUpdating}>
			{#snippet stateLine()}{@render blockStateLine(block)}{/snippet}
		</WeeklyExploration>
	{:else if block.kind === 'playlist'}
		<DiscoverPlaylistBand covers={bandCovers} onopen={() => (playlistDiscoverOpen = true)} />
	{:else if block.kind === 'mixes'}
		{@render kickerRow(block.kicker)}
		<DailyMixes mixes={dailyMixes}>
			{#snippet stateLine()}{@render blockStateLine(block)}{/snippet}
		</DailyMixes>
	{:else if block.kind === 'radio'}
		{@render kickerRow(block.kicker)}
		<SectionHead title="Radio Stations" />
		{@render stateLine?.(block)}
		<div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
			{#each radioSections as radio, i (`radio-${radio.radio_seed_id}-${i}`)}
				<RadioCard
					seedType={radio.radio_seed_type ?? 'artist'}
					seedId={radio.radio_seed_id ?? ''}
					initialSection={radio}
				/>
			{/each}
		</div>
	{:else if block.kind === 'shelf'}
		{@render kickerRow(block.kicker)}
		{#if block.playable}
			<PlayableSection section={block.shelf} sectionKey={block.key} compact={paired}>
				{#snippet stateLine()}{@render blockStateLine(block)}{/snippet}
			</PlayableSection>
		{:else}
			<HomeSection madeFrom="discover_shelf" section={block.shelf} compact={paired}>
				{#snippet stateLine()}{@render blockStateLine(block)}{/snippet}
			</HomeSection>
		{/if}
	{:else if block.kind === 'new-releases'}
		{@render kickerRow(block.kicker)}
		<NewFromYourArtists
			releases={block.sheet.releases}
			updatedAt={block.sheet.updated_at ?? null}
			href={withBasePath('/discover/new-releases')}
		>
			{#snippet stateLine()}{@render blockStateLine(block)}{/snippet}
		</NewFromYourArtists>
	{:else if block.kind === 'gaps'}
		{@render kickerRow(block.kicker)}
		<GapsShelf gaps={block.gaps}>
			{#snippet stateLine()}{@render blockStateLine(block)}{/snippet}
		</GapsShelf>
	{:else if block.kind === 'own-shelves'}
		{@render kickerRow(block.kicker)}
		<FromYourShelves shelves={block.shelves}>
			{#snippet stateLine()}{@render blockStateLine(block)}{/snippet}
		</FromYourShelves>
	{:else if block.kind === 'sound-bench'}
		<SoundBenchTeaser bench={block.bench}>
			{#snippet head()}{@render kickerRow(block.kicker)}{/snippet}
		</SoundBenchTeaser>
	{:else if block.kind === 'sound-hint'}
		{@render kickerRow(block.kicker)}
		<SoundAnalysisHint look="note" />
	{:else if block.kind === 'genres-browse' && genreList}
		{@render kickerRow(block.kicker)}
		<div class="dn-discover-genres" class:dn-discover-genres--paired={paired}>
			<GenreGrid title={genreList.title} genres={genreRows(genreList)}>
				{#snippet stateLine()}{@render blockStateLine(block)}{/snippet}
			</GenreGrid>
		</div>
	{:else if block.kind === 'state'}
		{@render kickerRow(block.kicker)}
		<SectionHead title={block.title} />
		<SectionStateLine status={block.state} />
	{/if}
{/snippet}

<PlaylistDiscoveryModal bind:open={playlistDiscoverOpen} />

<style>
	.dn-discover-col {
		max-width: 85rem;
		margin-inline: auto;
		padding-inline: 1rem;
	}
	@media (min-width: 768px) {
		.dn-discover-col {
			padding-inline: 1.5rem;
		}
	}
	@media (min-width: 1024px) {
		.dn-discover-col {
			padding-inline: 2rem;
		}
	}

	.dn-discover__under {
		margin-top: 3.5rem;
	}

	.dn-discover-rows {
		display: flex;
		flex-direction: column;
		gap: 2.5rem;
		padding-top: 1.5rem;
	}

	/* two half sections share a row on a wide screen; one column on a phone */
	.dn-discover-row {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 2.5rem 2rem;
	}
	@media (min-width: 1024px) {
		.dn-discover-row--pair {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}

	.dn-discover-block {
		min-width: 0;
	}
	/* a section's divider starts the block, so it needs no space above */
	.dn-discover-block > :global(:first-child.flex) {
		padding-top: 0;
	}

	/* the genre tiles beside the pills sit past a rule */
	@media (min-width: 1024px) {
		.dn-discover-block--ruled {
			padding-left: 2rem;
			margin-left: -1rem;
			border-left: 1px solid var(--dn-line);
		}
		.dn-discover-genres--paired :global(.genre-grid) {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}
</style>
