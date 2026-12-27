<!--
	Tab 2 of /sound: Sonic Journeys.
	Pick start track A, destination track B, and step count (5 / 7 / 12 / 16).
	Prints the stepping-stone route inside a PaperPanel with ReceiptStrip summary,
	1px vertical connector rail, tabular smoothness badges, 1-click weakest-link
	step upgrade, live playing-hop highlight, Save playlist, and Plot on Map.
-->
<script lang="ts">
	import { ArrowLeftRight, ListPlus, MapPin, Play } from 'lucide-svelte';
	import { untrack } from 'svelte';
	import { SvelteMap } from 'svelte/reactivity';
	import { goto } from '$app/navigation';
	import { ApiError } from '$lib/api/errors';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import ReceiptStrip, { type ReceiptCell } from '$lib/ui/ReceiptStrip.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { withBasePath } from '$lib/utils/basePath';
	import { formatDurationSec, isValidMbid } from '$lib/utils/formatting';
	import { hasShortcutModifier } from '$lib/utils/keyboard';
	import {
		createBuildSoundJourneyMutation,
		createInspectSoundMapMutation,
		createSaveSoundPlaylistMutation,
		getSoundMapQuery,
		soundTrackToQueueItem,
		type JourneyResponse,
		type SoundMapAlbumDetail,
		type SoundViewScope
	} from '../queries/soundQueries.svelte';
	import type { SoundSeedTrack } from '../state/soundMenu';
	import { prefersReducedMotion } from './soundMapAtlas';
	import { buildAcousticSparkline, pickSuggestedTripSeeds } from './soundJourneyTrips';
	import SoundJourneyEndpointPicker from './SoundJourneyEndpointPicker.svelte';
	import SoundJourneySuggestedTrips, {
		type HydratedSuggestedTrip,
		type JourneyPickedTrack
	} from './SoundJourneySuggestedTrips.svelte';

	type PickedTrack = JourneyPickedTrack;

	interface Props {
		view: SoundViewScope;
		fromTrackId: string;
		toTrackId: string;
		steps: number;
		initialSeedTrack?: SoundSeedTrack | null;
		enabled: boolean;
		onparamschange: (next: { from: string; to: string; steps: number }) => void;
		onplotonmap: (from: string, to: string, steps: number) => void;
	}

	let {
		view,
		fromTrackId,
		toTrackId,
		steps,
		initialSeedTrack = null,
		enabled,
		onparamschange,
		onplotonmap
	}: Props = $props();

	const STEP_OPTIONS = [
		{ value: '5', label: '5' },
		{ value: '7', label: '7' },
		{ value: '12', label: '12' },
		{ value: '16', label: '16' }
	];
	const NEXT_STEP_MAP: Record<number, number | null> = { 5: 7, 7: 12, 12: 16, 16: null };

	let pickedFrom = $state<PickedTrack | null>(null);
	let pickedTo = $state<PickedTrack | null>(null);

	const journeyMutation = createBuildSoundJourneyMutation();
	const savePlaylist = createSaveSoundPlaylistMutation();
	const inspectTripsMutation = createInspectSoundMapMutation();

	const mapQuery = getSoundMapQuery(
		() => view,
		() => enabled && !fromTrackId && !toTrackId
	);

	let journey = $state.raw<JourneyResponse | null>(null);
	let journeyError = $state<string | null>(null);
	let journeyErrorObj = $state.raw<unknown>(null);
	let retryNonce = $state(0);
	let lastRequestKey = '';

	const tripDetailCache = new SvelteMap<string, SoundMapAlbumDetail>();
	let prevTripView: SoundViewScope | null = null;
	$effect(() => {
		const cur = view;
		if (prevTripView !== null && prevTripView !== cur) {
			untrack(() => {
				tripDetailCache.clear();
				lastTripInspectKey = '';
			});
		}
		prevTripView = cur;
	});

	const hopRowEls: Record<number, HTMLLIElement | null> = {};
	function bindHopRow(node: HTMLLIElement, stepIndex: number) {
		hopRowEls[stepIndex] = node;
		return {
			destroy() {
				if (hopRowEls[stepIndex] === node) hopRowEls[stepIndex] = null;
			}
		};
	}

	let activeSparkIdx = $state(0);
	let hoveredSparkIdx = $state<number | null>(null);
	let focusedSparkIdx = $state<number | null>(null);
	const sparkBtnEls: Record<number, HTMLButtonElement | null> = {};
	function bindSparkBtn(node: HTMLButtonElement, idx: number) {
		let currentIdx = idx;
		sparkBtnEls[currentIdx] = node;
		return {
			update(nextIdx: number) {
				if (nextIdx === currentIdx) return;
				if (sparkBtnEls[currentIdx] === node) sparkBtnEls[currentIdx] = null;
				currentIdx = nextIdx;
				sparkBtnEls[currentIdx] = node;
			},
			destroy() {
				if (sparkBtnEls[currentIdx] === node) sparkBtnEls[currentIdx] = null;
				if (hoveredSparkIdx === currentIdx) hoveredSparkIdx = null;
				if (focusedSparkIdx === currentIdx) focusedSparkIdx = null;
			}
		};
	}

	function handleSparkKeydown(event: KeyboardEvent, idx: number) {
		if (event.defaultPrevented || hasShortcutModifier(event)) return;
		const count = sparkline?.bars.length ?? 0;
		if (count === 0) return;
		let nextIdx: number | null = null;
		if (event.key === 'ArrowRight') {
			nextIdx = (idx + 1) % count;
		} else if (event.key === 'ArrowLeft') {
			nextIdx = (idx - 1 + count) % count;
		} else if (event.key === 'Home') {
			nextIdx = 0;
		} else if (event.key === 'End') {
			nextIdx = count - 1;
		}
		if (nextIdx === null) return;
		event.preventDefault();
		event.stopPropagation();
		activeSparkIdx = nextIdx;
		sparkBtnEls[nextIdx]?.focus();
	}

	function scrollToHop(stepIndex: number) {
		const el = hopRowEls[stepIndex];
		if (!el) return;
		el.scrollIntoView({
			behavior: prefersReducedMotion() ? 'auto' : 'smooth',
			block: 'center'
		});
	}

	function queueItemToPickedTrack(item: QueueItem): PickedTrack {
		const localAlbumId = item.localAlbumId?.trim() ?? '';
		return {
			id: item.trackSourceId,
			title: item.trackName,
			artist_name: item.artistName,
			album_id: localAlbumId,
			release_group_mbid:
				!localAlbumId && !item.coverUrl && isValidMbid(item.albumId) ? item.albumId : null,
			cover_url: localAlbumId ? null : item.coverUrl,
			art_missing: item.artMissing ?? !item.coverUrl
		};
	}

	function queueTrackMeta(trackId: string): PickedTrack | null {
		if (!trackId) return null;
		const item = playerStore.queue.find(
			(entry) => entry.sourceType === 'local' && entry.trackSourceId === trackId
		);
		return item ? queueItemToPickedTrack(item) : null;
	}

	function seedStateMeta(trackId: string): PickedTrack | null {
		if (!trackId || initialSeedTrack?.id !== trackId) return null;
		return {
			id: trackId,
			title: initialSeedTrack.title,
			artist_name: initialSeedTrack.artist_name,
			album_id: initialSeedTrack.album_id,
			release_group_mbid: initialSeedTrack.release_group_mbid ?? null,
			cover_url: initialSeedTrack.cover_url ?? null,
			art_missing: initialSeedTrack.art_missing
		};
	}

	const hydratedFrom = $derived.by<PickedTrack | null>(() => {
		if (!fromTrackId) return null;
		const first = journey?.steps[0];
		if (first && first.track_id === fromTrackId) {
			return {
				id: first.track_id,
				title: first.title,
				artist_name: first.artist_name,
				album_id: first.album_id,
				art_missing: first.art_missing
			};
		}
		if (pickedFrom?.id === fromTrackId) return pickedFrom;
		return seedStateMeta(fromTrackId) ?? queueTrackMeta(fromTrackId);
	});

	const resolvedFrom = $derived<PickedTrack | null>(
		!fromTrackId
			? null
			: (hydratedFrom ?? {
					id: fromTrackId,
					title: 'Linked start track',
					artist_name: '',
					album_id: '',
					art_missing: true
				})
	);

	const hydratedTo = $derived.by<PickedTrack | null>(() => {
		if (!toTrackId) return null;
		const last = journey?.steps.at(-1);
		if (last && last.track_id === toTrackId) {
			return {
				id: last.track_id,
				title: last.title,
				artist_name: last.artist_name,
				album_id: last.album_id,
				art_missing: last.art_missing
			};
		}
		if (pickedTo?.id === toTrackId) return pickedTo;
		return seedStateMeta(toTrackId) ?? queueTrackMeta(toTrackId);
	});

	const resolvedTo = $derived<PickedTrack | null>(
		!toTrackId
			? null
			: (hydratedTo ?? {
					id: toTrackId,
					title: 'Linked destination track',
					artist_name: '',
					album_id: '',
					art_missing: true
				})
	);

	const nowPlayingLocal = $derived.by<PickedTrack | null>(() => {
		const item = playerStore.currentQueueItem;
		if (!item || item.sourceType !== 'local' || !item.trackSourceId) return null;
		return queueItemToPickedTrack(item);
	});

	const suggestedSeeds = $derived.by(() => {
		if (fromTrackId || toTrackId || mapQuery.isPlaceholderData) return [];
		return pickSuggestedTripSeeds(mapQuery.data, nowPlayingLocal?.album_id || null);
	});

	let lastTripInspectKey = '';
	$effect(() => {
		if (
			!enabled ||
			fromTrackId ||
			toTrackId ||
			mapQuery.isPlaceholderData ||
			suggestedSeeds.length === 0
		) {
			return;
		}
		const uniqueIds = Array.from(
			new Set(suggestedSeeds.flatMap((seed) => [seed.fromAlbumId, seed.toAlbumId]))
		);
		const missing = uniqueIds.filter((id) => !tripDetailCache.has(id)).slice(0, 6);
		if (missing.length === 0) return;
		const reqView = view;
		const reqKey = `${reqView}|${missing.join(',')}`;
		if (reqKey === lastTripInspectKey) return;
		lastTripInspectKey = reqKey;
		untrack(() => {
			void inspectTripsMutation
				.mutateAsync({ albumIds: missing, view: reqView })
				.then((res) => {
					if (reqView !== view) return;
					for (const item of res.albums) tripDetailCache.set(item.album_id, item);
				})
				.catch(() => {
					// Quietly leave Suggested Trips hidden if inspect fails.
				});
		});
	});

	const suggestedTrips = $derived.by<HydratedSuggestedTrip[]>(() => {
		if (fromTrackId || toTrackId || suggestedSeeds.length === 0) return [];
		const out: HydratedSuggestedTrip[] = [];
		for (const seed of suggestedSeeds) {
			const toDetail = tripDetailCache.get(seed.toAlbumId);
			if (!toDetail?.sample_track_id) continue;
			let fromTrack: PickedTrack;
			if (seed.kind === 'now_playing' && nowPlayingLocal) {
				fromTrack = nowPlayingLocal;
			} else {
				const fromDetail = tripDetailCache.get(seed.fromAlbumId);
				if (!fromDetail?.sample_track_id) continue;
				fromTrack = {
					id: fromDetail.sample_track_id,
					title: fromDetail.title,
					artist_name: fromDetail.artist_name,
					album_id: fromDetail.album_id,
					art_missing: fromDetail.art_missing
				};
			}
			const toTrack: PickedTrack = {
				id: toDetail.sample_track_id,
				title: toDetail.title,
				artist_name: toDetail.artist_name,
				album_id: toDetail.album_id,
				art_missing: toDetail.art_missing
			};
			if (fromTrack.id === toTrack.id) continue;
			out.push({
				key: seed.key,
				kind: seed.kind,
				fromRegion: seed.fromRegion,
				toRegion: seed.toRegion,
				from: fromTrack,
				to: toTrack
			});
		}
		return out;
	});

	const currentPlayingTrackId = $derived(
		playerStore.currentQueueItem?.sourceType === 'local'
			? playerStore.currentQueueItem.trackSourceId
			: null
	);

	$effect(() => {
		const attempt = retryNonce;
		if (!enabled || !fromTrackId || !toTrackId) {
			journey = null;
			journeyError = null;
			journeyErrorObj = null;
			lastRequestKey = '';
			return;
		}
		if (fromTrackId === toTrackId) {
			journey = null;
			journeyError = 'Pick two different tracks to build a journey.';
			journeyErrorObj = null;
			lastRequestKey = '';
			return;
		}
		const reqKey = `${fromTrackId}|${toTrackId}|${steps}|${view}|${attempt}`;
		if (reqKey === lastRequestKey) return;
		lastRequestKey = reqKey;
		journeyError = null;
		journeyErrorObj = null;
		untrack(() => {
			void journeyMutation
				.mutateAsync({ fromTrackId, toTrackId, steps, view })
				.then((result) => {
					if (lastRequestKey === reqKey) journey = result;
				})
				.catch((error: unknown) => {
					if (lastRequestKey !== reqKey) return;
					journey = null;
					if (error instanceof ApiError && error.status === 404) {
						journeyError =
							'One of those tracks has not been analysed yet. Pick analysed tracks from your library.';
					} else {
						journeyErrorObj = error;
					}
				});
		});
	});

	function retryJourney() {
		lastRequestKey = '';
		retryNonce += 1;
	}

	function selectFrom(track: PickedTrack) {
		pickedFrom = track;
		onparamschange({ from: track.id, to: toTrackId, steps });
	}

	function selectTo(track: PickedTrack) {
		pickedTo = track;
		onparamschange({ from: fromTrackId, to: track.id, steps });
	}

	function clearFrom() {
		pickedFrom = null;
		onparamschange({ from: '', to: toTrackId, steps });
	}

	function clearTo() {
		pickedTo = null;
		onparamschange({ from: fromTrackId, to: '', steps });
	}

	function swapEndpoints() {
		// Copy only genuinely resolved tracks; never copy loading fallback stubs into pickedFrom/pickedTo.
		const nextFrom = hydratedTo;
		const nextTo = hydratedFrom;
		pickedFrom = nextFrom;
		pickedTo = nextTo;
		onparamschange({ from: toTrackId, to: fromTrackId, steps });
	}

	function launchSuggestedTrip(trip: HydratedSuggestedTrip) {
		pickedFrom = trip.from;
		pickedTo = trip.to;
		onparamschange({ from: trip.from.id, to: trip.to.id, steps });
	}

	function smoothnessWord(pct: number): string {
		if (pct >= 85) return 'Very close';
		if (pct >= 68) return 'Close';
		if (pct >= 45) return 'Smooth shift';
		return 'Wide jump';
	}

	function playJourney(startTrackId?: string) {
		if (!journey) return;
		const playable = journey.steps.filter((step) => step.playable);
		if (playable.length === 0) return;
		const items = playable.map(soundTrackToQueueItem);
		const matched = startTrackId ? playable.findIndex((step) => step.track_id === startTrackId) : 0;
		const safeIndex = matched >= 0 ? matched : 0;
		playerStore.playQueue(items, safeIndex, false);
	}

	async function handleSavePlaylist() {
		if (!journey || journey.steps.length === 0 || savePlaylist.isPending) return;
		const playable = journey.steps.filter((step) => step.playable);
		if (playable.length === 0) {
			toastStore.show({ message: 'No playable tracks to save', type: 'info' });
			return;
		}
		const first = playable[0];
		const last = playable.at(-1);
		const name =
			first && last && first.track_id !== last.track_id
				? `${first.title} to ${last.title}`
				: 'Sonic Journey';
		try {
			const created = await savePlaylist.mutateAsync({ name, tracks: playable });
			toastStore.show({ message: `Saved "${created.name}"`, type: 'success' });
			void goto(withBasePath(`/playlists/${created.id}`));
		} catch (error) {
			toastStore.fromError(error, "Couldn't save this journey as a playlist");
		}
	}

	const receiptCells = $derived.by<ReceiptCell[]>(() => {
		if (!journey) return [];
		const totalSeconds = journey.steps.reduce((sum, step) => sum + (step.duration_seconds ?? 0), 0);
		const minutes = Math.max(1, Math.round(totalSeconds / 60));
		const cells: ReceiptCell[] = [
			{ figure: String(journey.steps.length), label: 'Hops' },
			{ figure: String(minutes), label: 'Min' }
		];
		if (journey.avg_smoothness_pct != null) {
			cells.push({ figure: `${journey.avg_smoothness_pct}%`, label: 'Avg match', total: true });
		}
		return cells;
	});

	const nextStepCount = $derived(NEXT_STEP_MAP[steps] ?? null);
	const hasWeakestHop = $derived(
		Boolean(journey && journey.max_hop_distance != null && journey.max_hop_distance > 0.15)
	);
	const sparkline = $derived(
		journey
			? buildAcousticSparkline(
					journey.steps,
					journey.weakest_hop_index,
					hasWeakestHop,
					journey.avg_smoothness_pct
				)
			: null
	);
	const clampedActiveSparkIdx = $derived(
		sparkline && sparkline.bars.length > 0 ? Math.min(activeSparkIdx, sparkline.bars.length - 1) : 0
	);
	const highlightedSparkIdx = $derived(hoveredSparkIdx ?? focusedSparkIdx);
</script>

<div class="space-y-6">
	<Card variant="bordered" padding="md" as="section" aria-label="Journey endpoints">
		<div class="dn-journey-pickers">
			<SoundJourneyEndpointPicker
				{view}
				heading="Start track (A)"
				searchLabel="Search start track"
				placeholder="Search a track in your library..."
				matchesLabel="Start track matches"
				clearLabel="Clear start track"
				selected={resolvedFrom}
				nowPlayingShortcut={nowPlayingLocal && nowPlayingLocal.id !== fromTrackId
					? nowPlayingLocal
					: null}
				onselect={selectFrom}
				onclear={clearFrom}
			/>

			<!-- Swap button -->
			<div class="flex items-end justify-center pb-1">
				<IconButton
					icon={ArrowLeftRight}
					variant="outline"
					size="sm"
					label="Swap start and destination tracks"
					class="max-lg:[&_svg]:rotate-90"
					disabled={!fromTrackId && !toTrackId}
					onclick={swapEndpoints}
				/>
			</div>

			<SoundJourneyEndpointPicker
				{view}
				heading="Destination track (B)"
				searchLabel="Search destination track"
				placeholder="Search where to land..."
				matchesLabel="Destination track matches"
				clearLabel="Clear destination track"
				selected={resolvedTo}
				nowPlayingShortcut={nowPlayingLocal && nowPlayingLocal.id !== toTrackId && fromTrackId
					? nowPlayingLocal
					: null}
				onselect={selectTo}
				onclear={clearTo}
			/>

			<!-- Steps selector -->
			<div class="space-y-2 lg:shrink-0">
				<span class="block font-mono text-xs font-semibold uppercase tracking-[0.12em] text-muted">
					Steps
				</span>
				<SegmentedChoice
					label="Journey steps"
					size="sm"
					options={STEP_OPTIONS}
					value={String(steps)}
					onchange={(next) =>
						onparamschange({ from: fromTrackId, to: toTrackId, steps: Number(next) })}
				/>
			</div>
		</div>
	</Card>

	{#if journeyErrorObj}
		<ServiceErrorState error={journeyErrorObj} what="This sonic journey" onretry={retryJourney} />
	{:else if journeyError}
		<Card variant="note" padding="md">
			<p class="text-sm">{journeyError}</p>
		</Card>
	{:else if !journey && journeyMutation.isPending}
		<div role="status" aria-busy="true" aria-label="Charting sonic journey">
			<PaperPanel>
				{#snippet head()}
					<div class="dn-journey-head">
						<div class="flex flex-wrap gap-6">
							<div class="space-y-1.5">
								<div class="skeleton h-6 w-12 rounded"></div>
								<div class="skeleton h-3 w-10 rounded"></div>
							</div>
							<div class="space-y-1.5">
								<div class="skeleton h-6 w-12 rounded"></div>
								<div class="skeleton h-3 w-10 rounded"></div>
							</div>
							<div class="space-y-1.5">
								<div class="skeleton h-6 w-14 rounded"></div>
								<div class="skeleton h-3 w-16 rounded"></div>
							</div>
						</div>
						<div class="flex gap-2">
							<div class="skeleton h-8 w-28 rounded-btn"></div>
							<div class="skeleton h-8 w-28 rounded-btn"></div>
						</div>
					</div>
				{/snippet}
				<div class="divide-y divide-paper-border">
					{#each Array(5) as _, i (i)}
						<div class="flex items-center gap-3 px-5 py-3">
							<div class="skeleton h-3 w-6 rounded"></div>
							<div class="skeleton size-11 shrink-0 rounded-none"></div>
							<div class="min-w-0 flex-1 space-y-1.5">
								<div class="skeleton h-4 w-44 max-w-full rounded"></div>
								<div class="skeleton h-3 w-28 max-w-full rounded"></div>
							</div>
							<div class="skeleton h-3 w-10 rounded"></div>
						</div>
					{/each}
				</div>
			</PaperPanel>
			<span class="sr-only">Charting stepping stones across your library</span>
		</div>
	{:else if journey && journey.steps.length > 0}
		{#if journey.steps.length < journey.requested_steps}
			<Card variant="note" padding="sm">
				<p class="text-xs">
					Found {journey.steps.length} of {journey.requested_steps} requested steps in this scope. Switch
					to On the server or choose tracks with more analysed neighbours for a longer bridge.
				</p>
			</Card>
		{/if}

		<div aria-busy={journeyMutation.isPending}>
			<PaperPanel>
				{#snippet head()}
					<div class="dn-journey-head">
						<ReceiptStrip
							flat
							cells={receiptCells}
							label="Journey summary"
							class="w-full sm:w-auto sm:min-w-64 sm:max-w-md sm:flex-1"
						/>
						{#if sparkline}
							<div class="dn-journey-spark" style:width="{sparkline.width}px">
								<svg
									viewBox="0 0 {sparkline.width} {sparkline.height}"
									class="dn-journey-spark__svg"
									role="img"
									aria-label={sparkline.description}
								>
									<line
										x1="2"
										y1={sparkline.height - 2.5}
										x2={sparkline.width - 2}
										y2={sparkline.height - 2.5}
										class="dn-journey-spark__base"
									/>
									{#each sparkline.bars as bar, idx (bar.stepIndex)}
										<rect
											x={bar.x}
											y={bar.y}
											width={bar.width}
											height={bar.height}
											class="dn-journey-spark__bar"
											class:is-weak={bar.isWeakest}
											class:is-active={highlightedSparkIdx === idx}
										/>
									{/each}
									{#if sparkline.bars.length >= 2}
										<polyline points={sparkline.polylinePoints} class="dn-journey-spark__arc" />
									{/if}
								</svg>
								<div
									class="dn-journey-spark__hits"
									data-keyboard-scope
									role="group"
									aria-label="Jump to journey transition"
								>
									{#each sparkline.bars as bar, idx (bar.stepIndex)}
										<button
											type="button"
											use:bindSparkBtn={idx}
											class="dn-journey-spark__hit"
											tabindex={clampedActiveSparkIdx === idx ? 0 : -1}
											title="Hop {bar.hopNumber} - {bar.pct}% match"
											aria-label="Jump to hop {bar.hopNumber}, {bar.pct}% match"
											onpointerenter={() => (hoveredSparkIdx = idx)}
											onpointerleave={() => {
												if (hoveredSparkIdx === idx) hoveredSparkIdx = null;
											}}
											onfocus={() => {
												activeSparkIdx = idx;
												focusedSparkIdx = idx;
											}}
											onblur={() => {
												if (focusedSparkIdx === idx) focusedSparkIdx = null;
											}}
											onkeydown={(event) => handleSparkKeydown(event, idx)}
											onclick={() => {
												activeSparkIdx = idx;
												scrollToHop(bar.stepIndex);
											}}
										></button>
									{/each}
								</div>
							</div>
						{/if}
						<div class="flex flex-wrap items-center gap-2">
							<Button variant="primary" size="sm" icon={Play} onclick={() => playJourney()}>
								Play journey
							</Button>
							<Button
								variant="paper"
								size="sm"
								icon={ListPlus}
								loading={savePlaylist.isPending}
								onclick={() => void handleSavePlaylist()}
							>
								Save playlist
							</Button>
							<Button
								variant="paper"
								size="sm"
								icon={MapPin}
								onclick={() => onplotonmap(fromTrackId, toTrackId, steps)}
							>
								Plot on Map
							</Button>
						</div>
					</div>
				{/snippet}

				<ol class="dn-journey-ledger" aria-label="Sonic journey steps">
					{#each journey.steps as step, index (step.track_id)}
						{@const isWeakest = journey.weakest_hop_index === index && hasWeakestHop}
						{@const isCurrentHop = currentPlayingTrackId === step.track_id}
						{#if index > 0 && step.smoothness_pct != null}
							<li
								use:bindHopRow={index}
								class="dn-journey-hop"
								aria-label="Transition smoothness {step.smoothness_pct}%"
							>
								<span class="dn-journey-hop__rail" aria-hidden="true"></span>
								<span class="dn-journey-hop__badge" class:is-weak={isWeakest}>
									{step.smoothness_pct}%
									<span aria-hidden="true">&nbsp;·&nbsp;</span>
									{smoothnessWord(step.smoothness_pct)}
								</span>
								{#if isWeakest}
									{#if nextStepCount !== null}
										<span class="dn-journey-hop__diag">Widest jump</span>
										<Button
											variant="caps-link"
											size="xs"
											onclick={() =>
												onparamschange({ from: fromTrackId, to: toTrackId, steps: nextStepCount })}
										>
											Try {nextStepCount} steps
										</Button>
									{:else}
										<span class="dn-journey-hop__diag">Library gap here</span>
									{/if}
								{/if}
							</li>
						{/if}
						<li class="dn-journey-step">
							<button
								type="button"
								class="dn-journey-step__btn"
								class:is-playing={isCurrentHop}
								disabled={!step.playable}
								onclick={() => playJourney(step.track_id)}
							>
								<span class="dn-journey-step__num">
									{#if isCurrentHop && playerStore.isPlaying}
										<NowPlayingIndicator size="sm" color="bg-secondary" />
									{:else}
										<span class="dn-journey-step__index">{String(index + 1).padStart(2, '0')}</span>
										<Play class="dn-journey-step__play size-3" aria-hidden="true" />
									{/if}
								</span>
								<div class="size-11 shrink-0 overflow-hidden border border-paper-border">
									<AlbumImage
										albumId={step.album_id}
										artMissing={step.art_missing}
										alt={step.album_title ?? step.title}
										size="xs"
										rounded="none"
										className="h-full w-full"
									/>
								</div>
								<span class="min-w-0 flex-1 text-left">
									<span
										class="block truncate text-sm {isCurrentHop
											? 'font-bold text-secondary'
											: 'font-semibold'}"
									>
										{step.title}
									</span>
									<span class="dn-journey-step__meta block truncate text-xs">
										{step.artist_name}
										{#if step.album_title}
											<span aria-hidden="true">&nbsp;·&nbsp;</span>
											{step.album_title}
										{/if}
									</span>
								</span>
								{#if index === 0}
									<span class="dn-journey-step__end">Start</span>
								{:else if index === journey.steps.length - 1}
									<span class="dn-journey-step__end">End</span>
								{/if}
								{#if step.duration_seconds}
									<span class="dn-journey-step__time">
										{formatDurationSec(step.duration_seconds)}
									</span>
								{/if}
							</button>
						</li>
					{/each}
				</ol>
			</PaperPanel>
		</div>
	{:else if !fromTrackId && !toTrackId && suggestedTrips.length > 0}
		<SoundJourneySuggestedTrips trips={suggestedTrips} onpick={launchSuggestedTrip} />
	{:else}
		<Card variant="note" padding="md">
			<div class="flex flex-wrap items-center justify-between gap-3">
				<p class="text-sm text-muted">
					Choose a start track and a destination track to chart a step-by-step acoustic bridge
					across your library.
				</p>
				{#if nowPlayingLocal && !fromTrackId}
					<Button variant="outline" size="sm" onclick={() => selectFrom(nowPlayingLocal)}>
						Start from Now Playing
					</Button>
				{/if}
			</div>
		</Card>
	{/if}
</div>

<style>
	.dn-journey-pickers {
		display: flex;
		flex-direction: column;
		gap: 0.875rem;
	}
	@media (min-width: 1024px) {
		.dn-journey-pickers {
			flex-direction: row;
			align-items: flex-start;
		}
	}

	.dn-journey-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.875rem;
		padding: 0.75rem 1.25rem;
		border-bottom: 1px solid var(--dn-paper-border);
	}
	.dn-journey-spark {
		position: relative;
		height: 2rem;
		flex: none;
		border: 1px solid var(--dn-paper-border);
		background-color: var(--dn-paper-white);
	}
	.dn-journey-spark__svg {
		display: block;
		width: 100%;
		height: 100%;
	}
	.dn-journey-spark__base {
		stroke: var(--dn-paper-border);
		stroke-width: 1;
	}
	.dn-journey-spark__bar {
		fill: var(--color-secondary);
	}
	.dn-journey-spark__bar.is-weak {
		fill: var(--dn-paper-warning);
	}
	.dn-journey-spark__bar.is-active {
		fill: var(--dn-paper-content);
		stroke: var(--dn-paper-content);
		stroke-width: 1;
	}
	.dn-journey-spark__bar.is-weak.is-active {
		fill: var(--dn-paper-warning);
		stroke: var(--dn-paper-content);
		stroke-width: 1;
	}
	.dn-journey-spark__arc {
		fill: none;
		stroke: var(--dn-paper-content);
		stroke-width: 1;
		stroke-linejoin: round;
	}
	.dn-journey-spark__hits {
		position: absolute;
		inset: 0;
		display: flex;
		padding: 0 3px;
	}
	.dn-journey-spark__hit {
		flex: 1;
		height: 100%;
		background: transparent;
		border: 0;
		padding: 0;
		cursor: pointer;
	}
	.dn-journey-spark__hit:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-journey-ledger {
		margin: 0;
		padding: 0.5rem 0;
		list-style: none;
	}
	.dn-journey-hop {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem 0.75rem;
		padding: 0.125rem 1.25rem 0.125rem 1.95rem;
	}
	.dn-journey-hop__rail {
		width: 1px;
		height: 1.5rem;
		background-color: var(--dn-paper-border);
	}
	.dn-journey-hop__badge {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--color-secondary);
	}
	.dn-journey-hop__badge.is-weak {
		color: var(--dn-paper-warning);
	}
	.dn-journey-hop__diag {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}
	.dn-journey-step__btn {
		display: flex;
		width: 100%;
		align-items: center;
		gap: 0.75rem;
		padding: 0.5rem 1.25rem;
		color: inherit;
		cursor: pointer;
	}
	.dn-journey-step__btn.is-playing {
		background-color: color-mix(in oklab, var(--color-secondary) 10%, transparent);
	}
	.dn-journey-step__btn:hover:not(:disabled) {
		background-color: color-mix(in oklab, var(--dn-paper-content) 6%, transparent);
	}
	.dn-journey-step__btn:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-journey-step__num,
	.dn-journey-step__end,
	.dn-journey-step__time {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
	}
	.dn-journey-step__num {
		display: inline-flex;
		width: 1.5rem;
		flex: none;
		align-items: center;
		justify-content: center;
		font-weight: 700;
		color: var(--dn-muted);
	}
	.dn-journey-step__btn :global(.dn-journey-step__play) {
		display: none;
		color: var(--color-secondary);
	}
	.dn-journey-step__btn:hover:not(:disabled) .dn-journey-step__index,
	.dn-journey-step__btn:focus-visible:not(:disabled) .dn-journey-step__index {
		display: none;
	}
	.dn-journey-step__btn:hover:not(:disabled) :global(.dn-journey-step__play),
	.dn-journey-step__btn:focus-visible:not(:disabled) :global(.dn-journey-step__play) {
		display: block;
	}
	.dn-journey-step__meta {
		color: var(--dn-muted);
	}
	.dn-journey-step__end {
		flex: none;
		text-transform: uppercase;
		letter-spacing: 0.1em;
		font-weight: 700;
		color: var(--color-secondary);
	}
	.dn-journey-step__time {
		flex: none;
		min-width: 2.75rem;
		text-align: right;
		color: var(--dn-muted);
	}
</style>
