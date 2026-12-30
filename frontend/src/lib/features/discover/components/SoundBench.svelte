<!--
	By ear: the sound bench, the one instrument on Discover. A metal plate
	with the embossed "Found by sound" label on its top edge. Left, what it is
	tuned to: a library track (the person's most played of the last 30 days
	to start with) and Change track. Middle, the scope drawing the tuned
	track's stored sound over the seed's, and the tuner with the tracks that
	sound like the seed set out as stations by their distance. Right, the
	How close meter, the Tune knob that steps from station to station, the
	tuned track in words with its closeness, and Start radio, a station
	grown from the tuned track. While that station plays, the tray steers it
	(More like this, Not this) and stops it, and the white trace follows the
	player. With sound analysis off the bench, its heading included, is not
	drawn at all.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import { goto } from '$app/navigation';
	import {
		AudioWaveform,
		Ban,
		ListPlus,
		Map as MapIcon,
		Minus,
		Pause,
		Play,
		Plus,
		Radio,
		Route,
		X
	} from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { withBasePath } from '$lib/utils/basePath';
	import { curatedSoundTagLabel } from '$lib/features/library/state/rules/types';
	import {
		soundTrackToQueueItem,
		type SoundViewScope
	} from '$lib/features/sound/queries/soundQueries.svelte';
	import {
		soundHubTrackContextItems,
		type SoundSeedTrack
	} from '$lib/features/sound/state/soundMenu';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Knob from '$lib/ui/Knob.svelte';
	import Meter from '$lib/ui/Meter.svelte';
	import { formatDurationSec, isValidMbid } from '$lib/utils/formatting';
	import Modal from '$lib/ui/Modal.svelte';
	import Panel from '$lib/ui/Panel.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import Scope from '$lib/ui/Scope.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import TunerScale from '$lib/ui/TunerScale.svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import {
		isStationItem,
		launchRadio,
		playingStation,
		steerRadio
	} from '$lib/features/player/playback/launchRadio';
	import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { toastStore } from '$lib/stores/toast';
	import {
		ALCHEMY_CUT_OFF,
		BENCH_CUT_OFF,
		getBenchTrackSearchQuery,
		getSimilarTracksQuery,
		getSoundAlchemyQuery,
		getTrackSoundQuery,
		soundOff,
		type AlchemyNovelty,
		type BenchTrack,
		type Closeness
	} from '../queries/soundBench.svelte';
	import type { SoundBench as Bench } from '../queries/types';

	interface Props {
		bench: Bench;
		/** Library scope (`mine` default, or `server`). */
		view?: SoundViewScope;
		/** Optional deep-linked local track id (`?tab=bench&seed=<id>`). */
		initialSeedId?: string | null;
		/** Optional navigation-state track metadata for instant frame-1 hydration. */
		initialSeedTrack?: SoundSeedTrack | null;
		/** Optional callback fired when the user switches the seed track. */
		onseedchange?: (trackId: string) => void;
		/** Drawn above the bench, and gone with it. */
		head?: Snippet;
	}

	let {
		bench,
		view = 'mine',
		initialSeedId = null,
		initialSeedTrack = null,
		onseedchange,
		head
	}: Props = $props();

	const NOVELTY_OPTIONS: { value: AlchemyNovelty; label: string }[] = [
		{ value: 'familiar', label: 'Familiar' },
		{ value: 'balanced', label: 'Balanced' },
		{ value: 'deep_cuts', label: 'Deep cuts' }
	];

	type BenchStation = {
		track_id: string;
		title: string;
		artist_name: string;
		album_id: string;
		album_title?: string | null;
		art_missing: boolean;
		duration_seconds?: number | null;
		distance: number;
		closeness: Closeness;
		playable: boolean;
		shared_tags: string[];
	};
	/** The closeness word on a station's button. */
	const WORDS: Record<Closeness, string> = {
		very_close: 'very close',
		close: 'close',
		further: 'a little like it'
	};
	/** The tray's line, in front of the seed's title. */
	const SOUNDS: Record<Closeness, string> = {
		very_close: 'Sounds very close to',
		close: 'Sounds close to',
		further: 'Sounds a little like'
	};

	type BenchSeed = Omit<BenchTrack, 'art_missing'> & {
		art_missing?: boolean;
		release_group_mbid?: string | null;
		cover_url?: string | null;
	};

	function queueItemToBenchSeed(item: QueueItem): BenchSeed {
		const localAlbumId = item.localAlbumId?.trim() ?? '';
		return {
			track_id: item.trackSourceId,
			title: item.trackName,
			artist_name: item.artistName,
			album_id: localAlbumId,
			release_group_mbid:
				!localAlbumId && !item.coverUrl && isValidMbid(item.albumId) ? item.albumId : null,
			cover_url: localAlbumId ? null : item.coverUrl,
			album_title: item.albumName || null,
			art_missing: item.artMissing ?? !item.coverUrl,
			duration_seconds: item.duration ? Math.round(item.duration) : null
		};
	}

	// 3-slot Sound Alchemy state: + A (base vibe), + B (blend in), - C (subtract out)
	let picked = $state<BenchSeed | null>(null);
	let blendB = $state<BenchSeed | null>(null);
	let blendBWeight = $state(0.7);
	let avoidC = $state<BenchSeed | null>(null);
	let avoidCWeight = $state(0.6);
	let novelty = $state<AlchemyNovelty>('balanced');
	let followNowPlaying = $state(false);

	let lastInitialSeedId: string | null = null;
	$effect(() => {
		const next = initialSeedId?.trim() || null;
		if (next !== lastInitialSeedId) {
			lastInitialSeedId = next;
			if (!next || picked?.track_id !== next) {
				picked = null;
				tunedId = null;
			}
		}
	});

	// Follow Now Playing locks slot + A to whichever local track is currently playing.
	$effect(() => {
		if (!followNowPlaying) return;
		const item = playerStore.currentQueueItem;
		if (!item || item.sourceType !== 'local' || !item.trackSourceId) return;
		if (picked?.track_id === item.trackSourceId) return;
		picked = queueItemToBenchSeed(item);
		tunedId = null;
		onseedchange?.(item.trackSourceId);
	});

	const deepLinkedSeed = $derived.by<BenchSeed | null>(() => {
		const id = initialSeedId?.trim();
		if (!id) return null;
		if (bench.seed?.track_id === id) return bench.seed;
		if (initialSeedTrack?.id === id) {
			return {
				track_id: id,
				title: initialSeedTrack.title,
				artist_name: initialSeedTrack.artist_name,
				album_id: initialSeedTrack.album_id,
				release_group_mbid: initialSeedTrack.release_group_mbid ?? null,
				cover_url: initialSeedTrack.cover_url ?? null,
				album_title: initialSeedTrack.album_title ?? null,
				art_missing: initialSeedTrack.art_missing,
				duration_seconds: initialSeedTrack.duration_seconds
					? Math.round(initialSeedTrack.duration_seconds)
					: null
			};
		}
		const inQueue = playerStore.queue.find(
			(item) => item.sourceType === 'local' && item.trackSourceId === id
		);
		if (inQueue) return queueItemToBenchSeed(inQueue);
		return {
			track_id: id,
			title: '',
			artist_name: '',
			album_id: '',
			album_title: null,
			art_missing: true,
			duration_seconds: null
		};
	});
	const seedBase = $derived<BenchSeed | null>(picked ?? deepLinkedSeed ?? bench.seed ?? null);
	const activeSeedId = $derived(seedBase?.track_id ?? null);

	const nowPlayingLocal = $derived.by<BenchSeed | null>(() => {
		const item = playerStore.currentQueueItem;
		if (!item || item.sourceType !== 'local' || !item.trackSourceId) return null;
		if (item.trackSourceId === activeSeedId) return null;
		return queueItemToBenchSeed(item);
	});

	function useNowPlaying() {
		if (!nowPlayingLocal) return;
		picked = nowPlayingLocal;
		tunedId = null;
		onseedchange?.(nowPlayingLocal.track_id);
	}

	const useAlchemy = $derived(
		Boolean(blendB || avoidC || novelty !== 'balanced' || view === 'server')
	);
	const activeCutOff = $derived(useAlchemy ? ALCHEMY_CUT_OFF : BENCH_CUT_OFF);
	const needsSeedHydration = $derived(
		Boolean(seedBase && (!seedBase.title || bench.analysis_version === 0))
	);
	const similarQuery = getSimilarTracksQuery(
		() => activeSeedId,
		() => !useAlchemy || needsSeedHydration,
		() => view
	);
	const alchemyQuery = getSoundAlchemyQuery(
		() => ({
			seedA: activeSeedId,
			seedB: blendB?.track_id ?? null,
			seedBWeight: blendBWeight,
			avoidC: avoidC?.track_id ?? null,
			avoidCWeight: avoidCWeight,
			novelty,
			view
		}),
		() => useAlchemy
	);
	const seed = $derived.by<BenchSeed | null>(() => {
		if (!seedBase) return null;
		if (seedBase.title) return seedBase;
		const hydrated = similarQuery.data?.seed;
		if (hydrated && hydrated.track_id === seedBase.track_id) {
			return {
				track_id: hydrated.track_id,
				title: hydrated.title,
				artist_name: hydrated.artist_name,
				album_id: hydrated.album_id,
				album_title: hydrated.album_title ?? null,
				art_missing: hydrated.art_missing,
				duration_seconds:
					hydrated.duration_seconds != null ? Math.round(hydrated.duration_seconds) : null
			};
		}
		return seedBase;
	});
	const hydratingSeed = $derived(
		Boolean(seed && !seed.title && (similarQuery.isPending || alchemyQuery.isPending))
	);
	const seedDisplayTitle = $derived(seed?.title || 'this track');
	const stations = $derived<BenchStation[]>(
		useAlchemy
			? (alchemyQuery.data?.tracks ?? []).map((t) => ({
					...t,
					art_missing: Boolean(t.art_missing)
				}))
			: (similarQuery.data?.tracks ?? []).map((t) => ({
					...t,
					art_missing: Boolean(t.art_missing)
				}))
	);
	const alchemyTopTags = $derived(useAlchemy ? (alchemyQuery.data?.top_tags ?? []) : []);
	const off = $derived(soundOff(useAlchemy ? alchemyQuery.error : similarQuery.error));

	let tunedId = $state<string | null>(null);
	const tuned = $derived(stations.find((s) => s.track_id === tunedId) ?? stations[0] ?? null);
	const tunedAt = $derived(tuned ? stations.indexOf(tuned) : 0);

	// Prefer the live analysis_version reported by the backend over any stale initial prop.
	const version = () => similarQuery.data?.analysis_version ?? bench.analysis_version;
	const seedSound = getTrackSoundQuery(() => activeSeedId, version);
	const tunedSound = getTrackSoundQuery(() => tuned?.track_id ?? null, version);
	const seedMeasures = $derived(seedSound.data?.measures ?? []);
	// The white trace keeps its last shape while the next one loads, so it morphs.
	let shownMeasures = $state<number[] | null>(null);
	$effect(() => {
		const next = tunedSound.data?.measures;
		if (next) shownMeasures = next;
		else if (!tuned) shownMeasures = null;
	});

	const nameOf = (track: { title: string; artist_name: string }) =>
		`${track.title} by ${track.artist_name}`;
	const length = (seconds: number | null | undefined) =>
		seconds && seconds > 0 ? formatDurationSec(Math.round(seconds), '') : null;

	function tune(id: string) {
		tunedId = id;
	}

	// ---------- radio ----------

	const integrations = useIntegrationStatus();
	let starting = $state(false);
	/** The track the bench's playing station grew from. */
	let stationFrom = $state<string | null>(null);
	const playing = $derived.by(() => {
		const station = playingStation();
		return !!stationFrom && station?.seed_type === 'track' && station.seed_id === stationFrom;
	});

	async function startRadio() {
		if (!tuned || starting) return;
		starting = true;
		try {
			const started = await launchRadio(
				{ seed_type: 'track', seed_id: tuned.track_id },
				!!integrations.current.youtube_api
			);
			if (started) stationFrom = tuned.track_id;
		} finally {
			starting = false;
		}
	}

	// Steering works on the station's own library track playing now.
	const steerable = $derived.by(() => {
		const item = playing ? playerStore.currentQueueItem : null;
		return item && isStationItem(item) && item.sourceType === 'local' ? item : null;
	});

	function steer(kind: 'more_like' | 'not_this') {
		if (steerable) void steerRadio(kind, steerable);
	}

	const pulse = $derived(
		playing && playerStore.isPlaying && playerStore.nowPlaying?.sourceType !== 'youtube'
			? () => tryGetAudioEngine()?.getFrequencyData() ?? null
			: null
	);

	// ---------- change track (slots +A, +B, -C) ----------

	/** How long typing rests before the library is searched, ms. */
	const SEARCH_REST_MS = 250;
	let choosingSlot = $state<'a' | 'b' | 'c' | null>(null);
	const choosing = $derived(choosingSlot !== null);
	let search = $state('');
	let searched = $state('');
	$effect(() => {
		const text = choosing ? search : '';
		const wait = setTimeout(() => (searched = text), SEARCH_REST_MS);
		return () => clearTimeout(wait);
	});
	const searchQuery = getBenchTrackSearchQuery(
		() => searched,
		() => view
	);
	type Found = NonNullable<typeof searchQuery.data>['items'][number];

	function openPicker(slot: 'a' | 'b' | 'c') {
		choosingSlot = slot;
		search = '';
		searched = '';
	}

	function choose(track: Found) {
		const next: BenchSeed = {
			track_id: track.id,
			title: track.title,
			artist_name: track.artist_name,
			album_id: track.album_id,
			album_title: track.album_title,
			art_missing: track.art_missing,
			duration_seconds: track.duration_seconds ? Math.round(track.duration_seconds) : null
		};
		if (choosingSlot === 'b') {
			blendB = next;
		} else if (choosingSlot === 'c') {
			avoidC = next;
		} else {
			followNowPlaying = false;
			picked = next;
			onseedchange?.(track.id);
		}
		tunedId = null;
		choosingSlot = null;
		search = '';
	}

	function playTunedTrack() {
		if (!tuned || !tuned.playable) return;
		playerStore.playQueue([soundTrackToQueueItem(tuned)], 0, false);
	}

	function queueTunedTrack() {
		if (!tuned || !tuned.playable) return;
		playerStore.addMultipleToQueue([soundTrackToQueueItem(tuned)]);
		toastStore.show({ message: `Added "${tuned.title}" to queue`, type: 'info' });
	}

	function seeTunedOnMap() {
		if (!tuned?.album_id) return;
		void goto(
			withBasePath(
				`/sound?tab=map&album=${encodeURIComponent(tuned.album_id)}&track=${encodeURIComponent(tuned.track_id)}`
			)
		);
	}

	function openJourneyFromTuned() {
		if (!tuned) return;
		const state: App.PageState = {
			soundSeedTrack: {
				id: tuned.track_id,
				title: tuned.title,
				artist_name: tuned.artist_name,
				album_id: tuned.album_id,
				album_title: tuned.album_title,
				art_missing: tuned.art_missing,
				duration_seconds: tuned.duration_seconds ?? null
			}
		};
		void goto(withBasePath(`/sound?tab=journey&from=${encodeURIComponent(tuned.track_id)}`), {
			state
		});
	}

	const pickerTitle = $derived(
		choosingSlot === 'b'
			? 'Blend in track (+ B)'
			: choosingSlot === 'c'
				? 'Subtract track (- C)'
				: 'Change track'
	);
</script>

{#if !off}
	{@render head?.()}
	<Panel as="section" look="metal" padding="lg" class="dn-bench" aria-labelledby="dn-bench-title">
		<Tape look="embossed" class="dn-bench__tape">Found by sound</Tape>

		<div class="dn-bench__plate">
			<AudioWaveform class="dn-bench__mark" aria-hidden="true" />
			<h2 id="dn-bench-title" class="dn-bench__title">By ear</h2>
			<p class="dn-bench__lede">More like one track, found by how your own files sound.</p>
			<hr class="dn-bench__rule" />
			<p class="dn-bench__label">+ A · Base vibe</p>
			{#if seed && seed.title}
				<div class="dn-bench__seed">
					<AlbumImage
						albumId={seed.album_id}
						mbid={seed.release_group_mbid ?? ''}
						customUrl={seed.cover_url ?? null}
						artMissing={seed.art_missing}
						alt={seed.album_title ?? seed.title}
						size="sm"
						rounded="sm"
						className="dn-bench__seed-cover"
					/>
					<div class="min-w-0">
						<p class="dn-bench__seed-title">{seed.title}</p>
						<p class="dn-bench__small">{seed.artist_name}</p>
						<p class="dn-bench__small">
							{#if length(seed.duration_seconds)}{`${length(seed.duration_seconds)} - `}{/if}On your
							shelves
						</p>
					</div>
				</div>
			{:else if hydratingSeed}
				<div class="flex w-full items-center gap-3" role="status" aria-label="Loading seed track">
					<div class="skeleton size-14 shrink-0"></div>
					<div class="min-w-0 flex-1 space-y-1.5">
						<div class="skeleton h-4 w-3/4"></div>
						<div class="skeleton h-3 w-1/2"></div>
					</div>
				</div>
			{:else if seed}
				<p class="dn-bench__note">Tuned to linked track from your shelves.</p>
			{:else}
				<p class="dn-bench__note">Pick one of your tracks to tune to.</p>
			{/if}
			<div class="flex flex-wrap items-center gap-2">
				<Button variant="caps" size="sm" onclick={() => openPicker('a')}>Change track</Button>
				{#if nowPlayingLocal}
					<Button variant="caps-link" size="sm" onclick={useNowPlaying}>Use now playing</Button>
				{/if}
			</div>

			<ToggleRow leading label="Follow now playing" bind:checked={followNowPlaying} />

			<hr class="dn-bench__rule" />

			<!-- Alchemy Blend (+ B) and Subtract (- C) slots -->
			<div class="dn-bench__slots" role="group" aria-label="Sound Alchemy blend slots">
				<div class="dn-bench__slot">
					<div class="dn-bench__slot-head">
						<span class="dn-bench__label">+ B · Blend in</span>
						{#if blendB}
							<IconButton
								variant="ghost"
								size="xs"
								icon={X}
								label="Clear blend track"
								onclick={() => {
									blendB = null;
									tunedId = null;
								}}
							/>
						{/if}
					</div>
					{#if blendB}
						<p class="dn-bench__slot-name">{blendB.title}</p>
						<p class="dn-bench__small truncate">{blendB.artist_name}</p>
						<label class="dn-bench__weight">
							<span>Weight {Math.round(blendBWeight * 100)}%</span>
							<input
								type="range"
								min="0.1"
								max="2.0"
								step="0.1"
								bind:value={blendBWeight}
								aria-label="Blend B weight"
							/>
						</label>
					{:else}
						<Button variant="outline" size="xs" icon={Plus} onclick={() => openPicker('b')}>
							Add + B
						</Button>
					{/if}
				</div>

				<div class="dn-bench__slot">
					<div class="dn-bench__slot-head">
						<span class="dn-bench__label">- C · Subtract</span>
						{#if avoidC}
							<IconButton
								variant="ghost"
								size="xs"
								icon={X}
								label="Clear subtract track"
								onclick={() => {
									avoidC = null;
									tunedId = null;
								}}
							/>
						{/if}
					</div>
					{#if avoidC}
						<p class="dn-bench__slot-name">{avoidC.title}</p>
						<p class="dn-bench__small truncate">{avoidC.artist_name}</p>
						<label class="dn-bench__weight">
							<span>Subtract {Math.round(avoidCWeight * 100)}%</span>
							<input
								type="range"
								min="0.1"
								max="1.5"
								step="0.1"
								bind:value={avoidCWeight}
								aria-label="Subtract C weight"
							/>
						</label>
					{:else}
						<Button variant="outline" size="xs" icon={Minus} onclick={() => openPicker('c')}>
							Add - C
						</Button>
					{/if}
				</div>
			</div>

			<div class="dn-bench__novelty">
				<span class="dn-bench__label">Novelty</span>
				<SegmentedChoice
					label="Alchemy novelty"
					size="xs"
					options={NOVELTY_OPTIONS}
					value={novelty}
					onchange={(next) => {
						novelty = next;
						tunedId = null;
					}}
				/>
			</div>
		</div>

		<div class="dn-bench__middle">
			{#if seed}
				<Scope
					class="dn-bench__scope"
					label={tuned
						? `How ${seedDisplayTitle} and ${tuned.title} sound, drawn over each other`
						: `How ${seedDisplayTitle} sounds`}
					seed={seedMeasures}
					seedKey={seed.track_id}
					tuned={tuned ? shownMeasures : null}
					{pulse}
				/>
				<p class="dn-bench__legend" aria-hidden="true">
					<span class="dn-bench__key" data-trace="seed">{seed.title || 'Seed track'}</span>
					{#if tuned}<span class="dn-bench__key" data-trace="tuned">{tuned.title}</span>{/if}
				</p>
				{#if alchemyTopTags.length > 0}
					<p class="dn-bench__small">
						Blend profile: {alchemyTopTags.map(curatedSoundTagLabel).join(' · ')}
					</p>
				{/if}
				{#if useAlchemy}
					<QueryBoundary
						query={alchemyQuery}
						what="the tracks that sound like it"
						isEmpty={(data) => data.tracks.length === 0}
					>
						{#snippet children(data)}
							<TunerScale
								label="Tracks that sound like {seedDisplayTitle}"
								stations={data.tracks.map((s) => ({
									...s,
									id: s.track_id,
									name: `${nameOf(s)}, ${WORDS[s.closeness]}`
								}))}
								tuned={tuned?.track_id ?? null}
								ontune={tune}
								max={activeCutOff}
							>
								{#snippet cover(station)}
									<AlbumImage
										albumId={station.album_id}
										artMissing={station.art_missing}
										alt=""
										size="xs"
										rounded="full"
									/>
								{/snippet}
							</TunerScale>
						{/snippet}
						{#snippet empty()}
							<p class="dn-bench__note">Nothing in your library matches that alchemy blend yet.</p>
						{/snippet}
						{#snippet loading()}
							<div class="dn-bench__tuner-wait"></div>
						{/snippet}
						{#snippet failed(error, retry)}
							{#if error instanceof ApiError && error.status === 404}
								<p class="dn-bench__note">One of these tracks has not been analysed yet.</p>
							{:else if !soundOff(error)}
								<ServiceErrorState {error} what="the tracks that sound like it" onretry={retry} />
							{/if}
						{/snippet}
					</QueryBoundary>
				{:else}
					<QueryBoundary
						query={similarQuery}
						what="the tracks that sound like it"
						isEmpty={(data) => data.tracks.length === 0}
					>
						{#snippet children(data)}
							<TunerScale
								label="Tracks that sound like {seedDisplayTitle}"
								stations={data.tracks.map((s) => ({
									...s,
									id: s.track_id,
									name: `${nameOf(s)}, ${WORDS[s.closeness]}`
								}))}
								tuned={tuned?.track_id ?? null}
								ontune={tune}
								max={activeCutOff}
							>
								{#snippet cover(station)}
									<AlbumImage
										albumId={station.album_id}
										artMissing={station.art_missing}
										alt=""
										size="xs"
										rounded="full"
									/>
								{/snippet}
							</TunerScale>
						{/snippet}
						{#snippet empty()}
							<p class="dn-bench__note">Nothing in your library sounds close to this one yet.</p>
						{/snippet}
						{#snippet loading()}
							<div class="dn-bench__tuner-wait"></div>
						{/snippet}
						{#snippet failed(error, retry)}
							{#if error instanceof ApiError && error.status === 404}
								<p class="dn-bench__note">This track has not been analysed yet.</p>
							{:else if !soundOff(error)}
								<ServiceErrorState {error} what="the tracks that sound like it" onretry={retry} />
							{/if}
						{/snippet}
					</QueryBoundary>
				{/if}
			{/if}
		</div>

		<div class="dn-bench__right">
			{#if tuned && seed}
				<div class="dn-bench__dials">
					<Meter
						label="{tuned.title}: {SOUNDS[tuned.closeness].toLowerCase()} {seedDisplayTitle}"
						value={1 - Math.min(1, tuned.distance / activeCutOff)}
						caption="How close"
					/>
					<Knob
						label="Tune"
						size="sm"
						lit="sound"
						min={0}
						max={Math.max(stations.length - 1, 0)}
						dots={Math.max(stations.length, 2)}
						value={tunedAt}
						onchange={(at) => tune(stations[at]?.track_id ?? tuned.track_id)}
						format={(at) => (stations[at] ? nameOf(stations[at]) : '')}
					/>
				</div>
				<Panel look="tray" padding="sm" class="dn-bench__tray">
					<div class="dn-bench__tuned">
						<AlbumImage
							albumId={tuned.album_id}
							artMissing={tuned.art_missing}
							alt={tuned.album_title ?? tuned.title}
							size="sm"
							rounded="sm"
							className="dn-bench__tuned-cover"
						/>
						<div class="min-w-0 flex-1">
							<p class="dn-bench__tuned-title">{tuned.title}</p>
							<p class="dn-bench__small">{tuned.artist_name}</p>
						</div>
						<ContextMenu
							items={soundHubTrackContextItems(tuned)}
							size="xs"
							label="Actions for {tuned.title}"
						/>
					</div>
					<p class="dn-bench__close" aria-live="polite">
						<AudioWaveform class="dn-bench__close-mark" aria-hidden="true" />
						<span>{SOUNDS[tuned.closeness]} {seedDisplayTitle}</span>
					</p>
					<div class="dn-bench__track-actions">
						<Button
							variant="outline"
							size="xs"
							icon={Play}
							disabled={!tuned.playable}
							onclick={playTunedTrack}
						>
							Play track
						</Button>
						<Button
							variant="outline"
							size="xs"
							icon={ListPlus}
							disabled={!tuned.playable}
							onclick={queueTunedTrack}
						>
							Add to queue
						</Button>
					</div>
				</Panel>
				{#if playing}
					{#if steerable}
						<div class="dn-bench__steer">
							<Button variant="outline" size="sm" icon={Plus} onclick={() => steer('more_like')}>
								More like this
							</Button>
							<Button variant="outline" size="sm" icon={Ban} onclick={() => steer('not_this')}>
								Not this
							</Button>
						</div>
					{/if}
					<Button variant="caps" size="sm" icon={Pause} onclick={() => playerStore.stop()}>
						Stop radio
					</Button>
				{:else}
					<Button
						variant="primary"
						size="display-sm"
						icon={Radio}
						class="w-full"
						loading={starting}
						onclick={startRadio}
					>
						Start radio
					</Button>
				{/if}
				<div class="flex flex-wrap items-center gap-x-4 gap-y-1">
					<Button variant="caps-link" size="sm" icon={Route} onclick={openJourneyFromTuned}>
						Journey from here
					</Button>
					{#if tuned.album_id}
						<Button variant="caps-link" size="sm" icon={MapIcon} onclick={seeTunedOnMap}>
							See on Map
						</Button>
					{/if}
				</div>
			{/if}
		</div>
	</Panel>
{/if}

<Modal
	open={choosing}
	onrequestclose={() => (choosingSlot = null)}
	title={pickerTitle}
	size="md"
	closeButton
>
	<TextField label="Find one of your tracks" type="search" bind:value={search} />
	{#if searched.trim().length >= 2}
		<QueryBoundary query={searchQuery} what="your tracks">
			{#snippet children(page)}
				<ul class="dn-bench__found">
					{#each page.items as track (track.id)}
						<li>
							<Button variant="ghost" size="sm" class="w-full" onclick={() => choose(track)}>
								<span class="dn-bench__found-row">
									<span class="truncate font-semibold">{track.title}</span>
									<span class="truncate text-muted">{track.artist_name}</span>
								</span>
							</Button>
						</li>
					{/each}
				</ul>
			{/snippet}
			{#snippet empty()}
				<p class="dn-bench__note mt-3">None of your tracks match that.</p>
			{/snippet}
		</QueryBoundary>
	{/if}
</Modal>

<style>
	:global(.dn-bench) {
		display: grid;
		grid-template-columns: minmax(12rem, 15rem) minmax(0, 1fr) minmax(15rem, 18rem);
		gap: 1.75rem;
		align-items: start;
	}
	:global(.dn-bench__tape) {
		position: absolute;
		top: -0.875rem;
		right: 3.5rem;
	}

	.dn-bench__plate {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.5rem;
	}
	.dn-bench__plate :global(.dn-bench__mark) {
		width: 2rem;
		height: 2rem;
		color: var(--color-secondary);
	}
	.dn-bench__title {
		margin: 0;
		font-family: var(--font-display);
		font-size: 2.75rem;
		line-height: 1;
		text-transform: uppercase;
		color: var(--color-secondary);
	}
	.dn-bench__lede,
	.dn-bench__label,
	.dn-bench__small,
	.dn-bench__legend {
		font-family: var(--font-mono);
		text-transform: uppercase;
		letter-spacing: 0.14em;
	}
	.dn-bench__lede {
		margin: 0;
		font-size: 0.75rem;
		line-height: 1.6;
		color: var(--color-muted);
	}
	.dn-bench__rule {
		width: 100%;
		margin: 0.5rem 0;
		border: 0;
		border-top: 1px solid var(--dn-line);
	}
	.dn-bench__label {
		margin: 0;
		font-size: 0.75rem;
		font-weight: 600;
	}
	.dn-bench__seed,
	.dn-bench__tuned {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-width: 0;
	}
	.dn-bench__seed :global(.dn-bench__seed-cover),
	.dn-bench__tuned :global(.dn-bench__tuned-cover) {
		width: 3.5rem;
		height: 3.5rem;
		flex: none;
	}
	.dn-bench__seed-title,
	.dn-bench__tuned-title {
		margin: 0;
		font-weight: 600;
		overflow-wrap: anywhere;
	}
	.dn-bench__small {
		margin: 0;
		font-size: 0.75rem;
		color: var(--color-muted);
	}
	.dn-bench__note {
		margin: 0;
		font-size: 0.875rem;
		color: var(--color-muted);
	}

	.dn-bench__middle {
		display: flex;
		flex-direction: column;
		gap: 0.625rem;
		min-width: 0;
	}
	.dn-bench__middle :global(.dn-bench__scope) {
		height: 15rem;
	}
	.dn-bench__legend {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.375rem 1.25rem;
		margin: 0;
		font-size: 0.75rem;
		color: var(--color-muted);
	}
	.dn-bench__key {
		display: inline-flex;
		align-items: center;
		gap: 0.5rem;
		color: var(--color-base-content);
	}
	.dn-bench__key::before {
		content: '';
		width: 1.25rem;
		height: 2px;
		border-radius: 1px;
	}
	.dn-bench__key[data-trace='seed']::before {
		background: var(--color-secondary);
	}
	.dn-bench__key[data-trace='tuned']::before {
		background: currentColor;
	}

	.dn-bench__right {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}
	.dn-bench__dials {
		display: flex;
		align-items: flex-start;
		justify-content: space-between;
		gap: 1rem;
	}
	.dn-bench__right :global(.dn-bench__tray) {
		display: flex;
		flex-direction: column;
		gap: 0.875rem;
	}
	.dn-bench__close {
		display: flex;
		align-items: flex-start;
		gap: 0.5rem;
		margin: 0;
		font-size: 0.875rem;
	}
	.dn-bench__close :global(.dn-bench__close-mark) {
		width: 1rem;
		height: 1rem;
		flex: none;
		margin-top: 0.125rem;
		color: var(--color-secondary);
	}
	.dn-bench__steer,
	.dn-bench__track-actions {
		display: grid;
		grid-template-columns: 1fr 1fr;
		gap: 0.5rem;
	}
	.dn-bench__slots {
		display: flex;
		flex-direction: column;
		gap: 0.625rem;
		width: 100%;
	}
	.dn-bench__slot {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		padding: 0.5rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background-color: var(--color-base-200);
	}
	.dn-bench__slot-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.375rem;
	}
	.dn-bench__slot-name {
		margin: 0;
		font-size: 0.8125rem;
		font-weight: 600;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-bench__weight {
		display: flex;
		flex-direction: column;
		gap: 0.125rem;
		margin-top: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		color: var(--color-muted);
	}
	.dn-bench__weight input {
		width: 100%;
		accent-color: var(--color-secondary);
	}
	.dn-bench__novelty {
		display: flex;
		flex-direction: column;
		gap: 0.375rem;
		width: 100%;
		margin-top: 0.25rem;
	}

	.dn-bench__tuner-wait {
		height: 5.5rem;
		border-radius: 0.75rem;
		background: var(--dn-vinyl);
	}
	.dn-bench__found {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		margin: 0.75rem 0 0;
		padding: 0;
		list-style: none;
	}
	.dn-bench__found-row {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		min-width: 0;
		width: 100%;
		text-align: left;
	}

	/* a phone stacks the bench: plate, scope, tuner, the dials side by side, the tray */
	@media (max-width: 1023px) {
		:global(.dn-bench) {
			grid-template-columns: minmax(0, 1fr);
			gap: 1.25rem;
		}
		:global(.dn-bench__tape) {
			right: 1.5rem;
		}
		.dn-bench__title {
			font-size: 2.25rem;
		}
		.dn-bench__middle :global(.dn-bench__scope) {
			height: 10rem;
		}
		.dn-bench__dials {
			justify-content: space-around;
		}
	}
</style>
