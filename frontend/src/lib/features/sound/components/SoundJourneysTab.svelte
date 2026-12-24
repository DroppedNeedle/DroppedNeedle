<!--
	Tab 2 of /sound: Sonic Journeys.
	Pick start track A, destination track B, and step count (5 / 7 / 12 / 16).
	Prints the stepping-stone route inside a PaperPanel with ReceiptStrip summary,
	1px vertical connector rail, tabular smoothness badges, weakest-link diagnostic,
	Save playlist, and Plot on Map deep-link.
-->
<script lang="ts">
	import { ArrowLeftRight, ListPlus, MapPin, Play, Search, X } from 'lucide-svelte';
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { ApiError } from '$lib/api/errors';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import ReceiptStrip, { type ReceiptCell } from '$lib/ui/ReceiptStrip.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { withBasePath } from '$lib/utils/basePath';
	import { formatDurationSec } from '$lib/utils/formatting';
	import {
		createBuildSoundJourneyMutation,
		createSaveSoundPlaylistMutation,
		getSoundTrackSearchQuery,
		soundTrackToQueueItem,
		type JourneyResponse,
		type SoundViewScope
	} from '../queries/soundQueries.svelte';

	interface PickedTrack {
		id: string;
		title: string;
		artist_name: string;
		album_id: string;
	}

	interface Props {
		view: SoundViewScope;
		fromTrackId: string;
		toTrackId: string;
		steps: number;
		enabled: boolean;
		onparamschange: (next: { from: string; to: string; steps: number }) => void;
		onplotonmap: (from: string, to: string, steps: number) => void;
	}

	let { view, fromTrackId, toTrackId, steps, enabled, onparamschange, onplotonmap }: Props =
		$props();

	const STEP_OPTIONS = [
		{ value: '5', label: '5' },
		{ value: '7', label: '7' },
		{ value: '12', label: '12' },
		{ value: '16', label: '16' }
	];
	const SEARCH_DEBOUNCE_MS = 220;

	let pickedFrom = $state<PickedTrack | null>(null);
	let pickedTo = $state<PickedTrack | null>(null);

	let queryFrom = $state('');
	let debouncedFrom = $state('');
	let queryTo = $state('');
	let debouncedTo = $state('');

	$effect(() => {
		const raw = queryFrom;
		const timer = setTimeout(() => (debouncedFrom = raw), SEARCH_DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});
	$effect(() => {
		const raw = queryTo;
		const timer = setTimeout(() => (debouncedTo = raw), SEARCH_DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	const searchFromQuery = getSoundTrackSearchQuery(
		() => debouncedFrom,
		() => view
	);
	const searchToQuery = getSoundTrackSearchQuery(
		() => debouncedTo,
		() => view
	);

	const journeyMutation = createBuildSoundJourneyMutation();
	const savePlaylist = createSaveSoundPlaylistMutation();

	let journey = $state<JourneyResponse | null>(null);
	let journeyError = $state<string | null>(null);
	let lastRequestKey = '';

	function queueTrackMeta(trackId: string): PickedTrack | null {
		if (!trackId) return null;
		const item = playerStore.queue.find(
			(entry) => entry.sourceType === 'local' && entry.trackSourceId === trackId
		);
		if (!item) return null;
		return {
			id: trackId,
			title: item.trackName,
			artist_name: item.artistName,
			album_id: item.albumId
		};
	}

	const resolvedFrom = $derived.by<PickedTrack | null>(() => {
		if (!fromTrackId) return null;
		if (pickedFrom?.id === fromTrackId) return pickedFrom;
		const first = journey?.steps[0];
		if (first && first.track_id === fromTrackId) {
			return {
				id: first.track_id,
				title: first.title,
				artist_name: first.artist_name,
				album_id: first.album_id
			};
		}
		return (
			queueTrackMeta(fromTrackId) ?? {
				id: fromTrackId,
				title: 'Selected start track',
				artist_name: 'From your library',
				album_id: ''
			}
		);
	});

	const resolvedTo = $derived.by<PickedTrack | null>(() => {
		if (!toTrackId) return null;
		if (pickedTo?.id === toTrackId) return pickedTo;
		const last = journey?.steps.at(-1);
		if (last && last.track_id === toTrackId) {
			return {
				id: last.track_id,
				title: last.title,
				artist_name: last.artist_name,
				album_id: last.album_id
			};
		}
		return (
			queueTrackMeta(toTrackId) ?? {
				id: toTrackId,
				title: 'Selected destination track',
				artist_name: 'From your library',
				album_id: ''
			}
		);
	});

	const nowPlayingLocal = $derived.by<PickedTrack | null>(() => {
		const item = playerStore.currentQueueItem;
		if (!item || item.sourceType !== 'local' || !item.trackSourceId) return null;
		return {
			id: item.trackSourceId,
			title: item.trackName,
			artist_name: item.artistName,
			album_id: item.albumId
		};
	});

	$effect(() => {
		if (!enabled || !fromTrackId || !toTrackId) {
			journey = null;
			journeyError = null;
			lastRequestKey = '';
			return;
		}
		if (fromTrackId === toTrackId) {
			journey = null;
			journeyError = 'Pick two different tracks to build a journey.';
			lastRequestKey = '';
			return;
		}
		const reqKey = `${fromTrackId}|${toTrackId}|${steps}|${view}`;
		if (reqKey === lastRequestKey) return;
		lastRequestKey = reqKey;
		journeyError = null;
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
					} else if (error instanceof ApiError && error.message) {
						journeyError = error.message;
					} else {
						journeyError = "Couldn't build this sonic journey right now.";
					}
				});
		});
	});

	function selectFrom(track: PickedTrack) {
		pickedFrom = track;
		queryFrom = '';
		debouncedFrom = '';
		onparamschange({ from: track.id, to: toTrackId, steps });
	}

	function selectTo(track: PickedTrack) {
		pickedTo = track;
		queryTo = '';
		debouncedTo = '';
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
		const nextFrom = resolvedTo;
		const nextTo = resolvedFrom;
		pickedFrom = nextFrom;
		pickedTo = nextTo;
		onparamschange({ from: toTrackId, to: fromTrackId, steps });
	}

	function smoothnessWord(pct: number): string {
		if (pct >= 85) return 'Very close';
		if (pct >= 68) return 'Close';
		if (pct >= 45) return 'Smooth shift';
		return 'Wide jump';
	}

	function playJourney(startIndex = 0) {
		if (!journey) return;
		const playable = journey.steps.filter((step) => step.playable);
		if (playable.length === 0) return;
		const items = playable.map(soundTrackToQueueItem);
		const safeIndex = Math.max(0, Math.min(startIndex, items.length - 1));
		playerStore.playQueue(items, safeIndex, false);
	}

	async function handleSavePlaylist() {
		if (!journey || journey.steps.length === 0 || savePlaylist.isPending) return;
		const first = journey.steps[0];
		const last = journey.steps.at(-1);
		const name =
			first && last && first.track_id !== last.track_id
				? `${first.title} to ${last.title}`
				: 'Sonic Journey';
		try {
			const created = await savePlaylist.mutateAsync({ name, tracks: journey.steps });
			toastStore.show({ message: `Saved "${created.name}"`, type: 'success' });
			void goto(withBasePath(`/playlists/${created.id}`));
		} catch {
			toastStore.show({ message: "Couldn't save this journey as a playlist", type: 'error' });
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

	const weakestDiagnostic = $derived.by(() => {
		if (!journey || journey.max_hop_distance == null || journey.max_hop_distance <= 0.15) {
			return null;
		}
		return steps < 16 ? 'Widest jump - try more steps' : 'Library gap here';
	});
</script>

<div class="space-y-6">
	<Card variant="bordered" padding="md" as="section" aria-label="Journey endpoints">
		<div class="dn-journey-pickers">
			<!-- Start track A -->
			<div class="min-w-0 flex-1 space-y-2">
				<div class="flex items-center justify-between gap-2">
					<span class="font-mono text-xs font-semibold uppercase tracking-[0.12em] text-muted">
						Start track (A)
					</span>
					{#if nowPlayingLocal && nowPlayingLocal.id !== fromTrackId}
						<Button variant="caps-link" size="xs" onclick={() => selectFrom(nowPlayingLocal)}>
							Use now playing
						</Button>
					{/if}
				</div>

				{#if resolvedFrom}
					<div class="dn-journey-picked">
						<div class="size-10 shrink-0 overflow-hidden border border-line">
							<AlbumImage
								albumId={resolvedFrom.album_id}
								alt={resolvedFrom.title}
								size="xs"
								rounded="none"
								className="h-full w-full"
							/>
						</div>
						<div class="min-w-0 flex-1">
							<p class="truncate text-sm font-semibold">{resolvedFrom.title}</p>
							<p class="truncate text-xs text-muted">{resolvedFrom.artist_name}</p>
						</div>
						<IconButton
							icon={X}
							size="sm"
							variant="ghost"
							label="Clear start track"
							onclick={clearFrom}
						/>
					</div>
				{:else}
					<div class="relative">
						<Input
							type="search"
							size="sm"
							icon={Search}
							label="Search start track"
							placeholder="Search a track in your library..."
							bind:value={queryFrom}
						/>
						{#if debouncedFrom.trim().length >= 2 && searchFromQuery.data}
							<ul class="dn-journey-results" role="listbox" aria-label="Start track matches">
								{#each searchFromQuery.data.items as track (track.id)}
									<li>
										<button
											type="button"
											class="dn-journey-result"
											onclick={() =>
												selectFrom({
													id: track.id,
													title: track.title,
													artist_name: track.artist_name,
													album_id: track.album_id
												})}
										>
											<span class="truncate font-semibold">{track.title}</span>
											<span class="truncate text-xs text-muted">{track.artist_name}</span>
										</button>
									</li>
								{:else}
									<li class="px-3 py-2 text-xs text-muted">No matching tracks found.</li>
								{/each}
							</ul>
						{/if}
					</div>
				{/if}
			</div>

			<!-- Swap button -->
			<div class="flex items-end justify-center pb-1">
				<IconButton
					icon={ArrowLeftRight}
					variant="outline"
					size="sm"
					label="Swap start and destination tracks"
					disabled={!fromTrackId && !toTrackId}
					onclick={swapEndpoints}
				/>
			</div>

			<!-- Destination track B -->
			<div class="min-w-0 flex-1 space-y-2">
				<div class="flex items-center justify-between gap-2">
					<span class="font-mono text-xs font-semibold uppercase tracking-[0.12em] text-muted">
						Destination track (B)
					</span>
					{#if nowPlayingLocal && nowPlayingLocal.id !== toTrackId && fromTrackId}
						<Button variant="caps-link" size="xs" onclick={() => selectTo(nowPlayingLocal)}>
							Use now playing
						</Button>
					{/if}
				</div>

				{#if resolvedTo}
					<div class="dn-journey-picked">
						<div class="size-10 shrink-0 overflow-hidden border border-line">
							<AlbumImage
								albumId={resolvedTo.album_id}
								alt={resolvedTo.title}
								size="xs"
								rounded="none"
								className="h-full w-full"
							/>
						</div>
						<div class="min-w-0 flex-1">
							<p class="truncate text-sm font-semibold">{resolvedTo.title}</p>
							<p class="truncate text-xs text-muted">{resolvedTo.artist_name}</p>
						</div>
						<IconButton
							icon={X}
							size="sm"
							variant="ghost"
							label="Clear destination track"
							onclick={clearTo}
						/>
					</div>
				{:else}
					<div class="relative">
						<Input
							type="search"
							size="sm"
							icon={Search}
							label="Search destination track"
							placeholder="Search where to land..."
							bind:value={queryTo}
						/>
						{#if debouncedTo.trim().length >= 2 && searchToQuery.data}
							<ul class="dn-journey-results" role="listbox" aria-label="Destination track matches">
								{#each searchToQuery.data.items as track (track.id)}
									<li>
										<button
											type="button"
											class="dn-journey-result"
											onclick={() =>
												selectTo({
													id: track.id,
													title: track.title,
													artist_name: track.artist_name,
													album_id: track.album_id
												})}
										>
											<span class="truncate font-semibold">{track.title}</span>
											<span class="truncate text-xs text-muted">{track.artist_name}</span>
										</button>
									</li>
								{:else}
									<li class="px-3 py-2 text-xs text-muted">No matching tracks found.</li>
								{/each}
							</ul>
						{/if}
					</div>
				{/if}
			</div>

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

	{#if journeyError}
		<Card variant="note" padding="md">
			<p class="text-sm">{journeyError}</p>
		</Card>
	{:else if journeyMutation.isPending}
		<Card variant="bordered" padding="lg">
			<p class="font-mono text-xs uppercase tracking-[0.1em] text-muted" role="status">
				Charting stepping stones across your library...
			</p>
		</Card>
	{:else if journey && journey.steps.length > 0}
		{#if journey.steps.length < journey.requested_steps}
			<Card variant="note" padding="sm">
				<p class="text-xs">
					Found {journey.steps.length} of {journey.requested_steps} requested steps in this scope. Switch
					to On the server or choose tracks with more analysed neighbours for a longer bridge.
				</p>
			</Card>
		{/if}

		<PaperPanel>
			{#snippet head()}
				<div class="dn-journey-head">
					<ReceiptStrip flat cells={receiptCells} label="Journey summary" />
					<div class="flex flex-wrap items-center gap-2">
						<Button variant="primary" size="sm" icon={Play} onclick={() => playJourney(0)}>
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
					{@const isWeakest = journey.weakest_hop_index === index && Boolean(weakestDiagnostic)}
					{#if index > 0 && step.smoothness_pct != null}
						<li class="dn-journey-hop" aria-label="Transition smoothness {step.smoothness_pct}%">
							<span class="dn-journey-hop__rail" aria-hidden="true"></span>
							<span class="dn-journey-hop__badge" class:is-weak={isWeakest}>
								{step.smoothness_pct}% · {smoothnessWord(step.smoothness_pct)}
							</span>
							{#if isWeakest && weakestDiagnostic}
								<span class="dn-journey-hop__diag">{weakestDiagnostic}</span>
							{/if}
						</li>
					{/if}
					<li class="dn-journey-step">
						<button
							type="button"
							class="dn-journey-step__btn"
							disabled={!step.playable}
							onclick={() => playJourney(index)}
						>
							<span class="dn-journey-step__num">
								{String(index + 1).padStart(2, '0')}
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
								<span class="block truncate text-sm font-semibold">{step.title}</span>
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
	{:else}
		<Card variant="note" padding="md">
			<p class="text-sm text-muted">
				Choose a start track and a destination track to chart a step-by-step acoustic bridge across
				your library.
			</p>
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
	.dn-journey-picked {
		display: flex;
		align-items: center;
		gap: 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background-color: var(--color-base-100);
		padding: 0.375rem 0.5rem;
	}
	.dn-journey-results {
		position: absolute;
		left: 0;
		right: 0;
		top: calc(100% + 0.25rem);
		z-index: 20;
		margin: 0;
		padding: 0.25rem;
		list-style: none;
		max-height: 15rem;
		overflow-y: auto;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box);
		background-color: var(--color-base-100);
	}
	.dn-journey-result {
		display: flex;
		width: 100%;
		flex-direction: column;
		align-items: flex-start;
		padding: 0.375rem 0.5rem;
		border-radius: 0.25rem;
		text-align: left;
		cursor: pointer;
	}
	.dn-journey-result:hover {
		background-color: var(--color-base-200);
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
	.dn-journey-ledger {
		margin: 0;
		padding: 0.5rem 0;
		list-style: none;
	}
	.dn-journey-hop {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		padding: 0.125rem 1.25rem 0.125rem 1.95rem;
	}
	.dn-journey-hop__rail {
		width: 1px;
		height: 1.5rem;
		background-color: var(--dn-paper-border);
	}
	.dn-journey-hop__badge {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--color-secondary);
	}
	.dn-journey-hop__badge.is-weak {
		color: var(--color-warning);
	}
	.dn-journey-hop__diag {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		color: var(--dn-paper-muted);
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
		width: 1.5rem;
		flex: none;
		font-weight: 700;
		color: var(--dn-paper-muted);
	}
	.dn-journey-step__meta {
		color: var(--dn-paper-muted);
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
		color: var(--dn-paper-muted);
	}
</style>
