<!--
	"Other copies" of a verified track: this copy in an inset panel, then
	every other playable copy of the same recording, each linking to its
	album page. Stars are read only and come from the shared ratings cache,
	so a rating changed anywhere shows here. With other copies, the footer
	rates or clears every copy at once, or, while the person shares ratings
	across copies, says so and links to the switch on Profile. Mounted while
	open; `onclose` unmounts it.
-->
<script lang="ts">
	import type { Component } from 'svelte';
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import { Activity, Layers, Scale } from 'lucide-svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import {
		drBadgeTone,
		formatDrBadge,
		trackHealthChip
	} from '$lib/features/library/components/audioHealthBadges';
	import type { ComparatorTrack } from '$lib/features/mastering/MasteringComparatorModal.svelte';
	import type { SpectrogramSource } from '$lib/features/mastering/SpectrogramDrawer.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import {
		cachedTrackRatings,
		createSetRatingMutation,
		warmTrackRatings
	} from '$lib/features/library/queries/ratings.svelte';
	import { toastStore } from '$lib/stores/toast';
	import type { TrackView } from '$lib/features/library/queries/types';
	import { albumCopyHref, localAlbumHref } from '$lib/utils/entityRoutes';
	import { formatAudioSpecs } from '$lib/utils/formatting';
	import { getTrackCopiesQuery } from '../queries/trackCopies.svelte';

	interface Props {
		/** The verified track the menu was opened on. */
		trackId: string;
		onclose: () => void;
	}

	let { trackId, onclose }: Props = $props();

	let open = $state(true);
	const query = getTrackCopiesQuery(() => trackId);
	const ids = $derived((query.data?.copies ?? []).map((copy) => copy.track.id));
	// The current id of the track the menu was opened on.
	const thisId = $derived(query.data?.copies.find((copy) => copy.this_copy)?.track.id ?? trackId);
	const ratings = $derived(cachedTrackRatings(ids));
	$effect(() => warmTrackRatings(ids));

	const rate = createSetRatingMutation();
	// The footer's pick, kept for the track it was made on; until then it
	// shows this copy's own rating.
	let pick = $state<{ trackId: string; value: number } | null>(null);
	const picked = $derived(pick?.trackId === trackId ? pick.value : (ratings.get(thisId) ?? 0));
	const settled = $derived(ids.every((id) => ratings.get(id) === picked));

	function plural(n: number, one: string, many: string): string {
		return `${n} ${n === 1 ? one : many}`;
	}

	function rateAll(): void {
		const rating = picked;
		rate.mutate(
			{ kind: 'track', itemId: thisId, rating, includeRecordingCopies: true },
			{
				onSuccess: (answer) => {
					// A track no longer verified rated only itself.
					const copies = plural(answer.recording_copy_ids.length || 1, 'copy', 'copies');
					toastStore.show({
						message:
							rating > 0
								? `Rated ${copies} ${plural(rating, 'star', 'stars')}.`
								: `Cleared rating on ${copies}.`,
						type: 'success'
					});
				}
			}
		);
	}

	function place(track: TrackView): string {
		return track.disc_number > 1
			? `Disc ${track.disc_number}, track ${track.track_number}`
			: `Track ${track.track_number}`;
	}

	function albumLink(track: TrackView): string {
		return track.release_group_mbid
			? albumCopyHref(track.release_group_mbid, track.album_id)
			: localAlbumHref(track.album_id);
	}

	function toComparatorTrack(track: TrackView, label: string): ComparatorTrack {
		return {
			label,
			title: track.title,
			subtitle: `${track.artist_name} · ${track.album_title}`,
			source: { kind: 'track', trackId: track.id },
			format: track.format,
			bitDepth: track.bit_depth,
			sampleRate: track.sample_rate,
			bitRate: track.bit_rate,
			drScore: track.dr_score,
			lraLu: track.lra_lu,
			truePeakDbtp: track.true_peak_dbtp,
			plrDb: track.plr_db
		};
	}

	type SpectrogramDrawerComponent = Component<{
		open: boolean;
		source: SpectrogramSource | null;
		title: string;
		subtitle?: string | null;
		codec?: string | null;
		bitDepth?: number | null;
		sampleRate?: number | null;
		onclose: () => void;
	}>;
	let spekOpen = $state(false);
	let SpekDrawer = $state.raw<SpectrogramDrawerComponent | null>(null);
	let spekTrack = $state.raw<TrackView | null>(null);

	async function inspectSpectrogram(track: TrackView): Promise<void> {
		spekTrack = track;
		if (SpekDrawer) {
			spekOpen = true;
			return;
		}
		try {
			const mod = await import('$lib/features/mastering/SpectrogramDrawer.svelte');
			SpekDrawer = mod.default;
			spekOpen = true;
		} catch (error) {
			toastStore.fromError(error, 'Could not load the spectrogram inspector.');
		}
	}

	type ComparatorModalComponent = Component<{
		open: boolean;
		sideA: ComparatorTrack;
		sideB: ComparatorTrack;
		onclose: () => void;
	}>;
	let compareOpen = $state(false);
	let CompareModal = $state.raw<ComparatorModalComponent | null>(null);
	let compareA = $state.raw<ComparatorTrack | null>(null);
	let compareB = $state.raw<ComparatorTrack | null>(null);

	async function openCompare(a: TrackView, b: TrackView): Promise<void> {
		compareA = toComparatorTrack(a, `${a.album_title} (This copy)`);
		compareB = toComparatorTrack(b, `${b.album_title} (Other copy)`);
		if (CompareModal) {
			compareOpen = true;
			return;
		}
		try {
			const mod = await import('$lib/features/mastering/MasteringComparatorModal.svelte');
			CompareModal = mod.default;
			compareOpen = true;
		} catch (error) {
			toastStore.fromError(error, 'Could not load the A/B mastering comparator.');
		}
	}
</script>

{#snippet cover(track: TrackView)}
	<span class="relative size-11 shrink-0 sm:size-12">
		<AlbumImage
			albumId={track.album_id}
			mbid={track.release_group_mbid ?? ''}
			available={track.cover_available}
			artMissing={track.art_missing}
			alt=""
			size="full"
			requestSize={250}
			rounded="md"
			className="size-11 sm:size-12"
		/>
	</span>
{/snippet}

{#snippet meta(parts: (string | number | null | undefined)[])}
	<p class="text-xs text-muted">
		{#each parts.filter((part) => part !== null && part !== undefined && part !== '') as part, index (index)}
			{#if index > 0}<span aria-hidden="true">&nbsp;·&nbsp;</span>{/if}{part}
		{/each}
	</p>
{/snippet}

<Modal bind:open title="Other copies" size="md" closeButton icon={Layers} {onclose}>
	<QueryBoundary {query} what="the other copies">
		{#snippet loading()}
			<div class="space-y-3" aria-hidden="true">
				<div class="skeleton h-16 w-full rounded-box"></div>
				<div class="skeleton h-14 w-full rounded-box"></div>
				<div class="skeleton h-14 w-full rounded-box"></div>
			</div>
		{/snippet}
		{#snippet children(found)}
			{@const mine = found.copies.find((copy) => copy.this_copy)?.track}
			{@const others = found.copies.filter((copy) => !copy.this_copy)}
			<div class="space-y-4">
				{#if mine}
					<section
						aria-label="This copy"
						class="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-3 rounded-box border border-line bg-base-300 p-3 sm:grid-cols-[auto_minmax(0,1fr)_auto] sm:items-center"
					>
						{@render cover(mine)}
						<div class="min-w-0">
							<p class="text-sm font-semibold text-base-content">{mine.title}</p>
							{@render meta([mine.artist_name, mine.album_title, place(mine)])}
							<p class="mt-0.5 font-mono text-xs text-muted tabular-nums">
								{formatAudioSpecs(mine, { includeFormat: true })}
							</p>
							{#if formatDrBadge(mine.dr_score) || trackHealthChip(mine)}
								{@const mineDr = formatDrBadge(mine.dr_score)}
								{@const mineHealth = trackHealthChip(mine)}
								<div class="mt-1 flex flex-wrap items-center gap-1">
									{#if mineDr}
										<StatusChip size="xs" tone={drBadgeTone(mine.dr_score)}>{mineDr}</StatusChip>
									{/if}
									{#if mineHealth}
										<StatusChip size="xs" tone={mineHealth.tone}>{mineHealth.label}</StatusChip>
									{/if}
									<Button
										variant="ghost"
										size="xs"
										icon={Activity}
										onclick={() => void inspectSpectrogram(mine)}
									>
										Spectrum
									</Button>
								</div>
							{/if}
						</div>
						<RatingStars
							readonly
							value={ratings.get(mine.id) ?? 0}
							label={mine.title}
							class="col-start-2 sm:col-start-auto"
						/>
					</section>
				{/if}
				{#if others.length === 0}
					<div class="grid justify-items-center gap-2 px-2 py-6 text-center">
						<Layers class="size-8 text-muted" aria-hidden="true" />
						<p class="text-sm font-semibold text-muted">
							No other copies of this recording in your library
						</p>
					</div>
				{:else}
					<div>
						<p class="font-mono text-xs font-semibold tracking-[0.16em] text-muted uppercase">
							{others.length === 1 ? '1 other copy' : `${others.length} other copies`}
						</p>
						<ul class="mt-2 divide-y divide-line border-y border-line">
							{#each others as { track } (track.id)}
								<li
									class="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-3 px-1 py-2.5 sm:grid-cols-[auto_minmax(0,1fr)_auto] sm:items-center"
								>
									{@render cover(track)}
									<div class="min-w-0">
										<p class="text-sm font-semibold text-base-content">
											<a
												href={albumLink(track)}
												class="hover:underline"
												onclick={() => (open = false)}
											>
												{track.album_title}
											</a>
										</p>
										{@render meta([track.artist_name, track.year, place(track)])}
										<p class="mt-0.5 font-mono text-xs text-muted tabular-nums">
											{formatAudioSpecs(track, { includeFormat: true })}
										</p>
										<div class="mt-1 flex flex-wrap items-center gap-1">
											{#if formatDrBadge(track.dr_score)}
												<StatusChip size="xs" tone={drBadgeTone(track.dr_score)}>
													{formatDrBadge(track.dr_score)}
												</StatusChip>
											{/if}
											{#if trackHealthChip(track)}
												{@const copyHealth = trackHealthChip(track)!}
												<StatusChip size="xs" tone={copyHealth.tone}>
													{copyHealth.label}
												</StatusChip>
											{/if}
											{#if mine}
												<Button
													variant="outline"
													size="xs"
													icon={Scale}
													onclick={() => void openCompare(mine, track)}
												>
													Compare A/B
												</Button>
											{/if}
											<Button
												variant="ghost"
												size="xs"
												icon={Activity}
												onclick={() => void inspectSpectrogram(track)}
											>
												Spectrum
											</Button>
										</div>
									</div>
									<RatingStars
										readonly
										quiet
										value={ratings.get(track.id) ?? 0}
										label={track.album_title}
										class="col-start-2 sm:col-start-auto"
									/>
								</li>
							{/each}
						</ul>
					</div>
					{#if found.sharing}
						<p class="py-1.5 text-sm text-muted">
							Ratings share across copies automatically - <a
								href={profileHref('shared-ratings')}
								class="text-primary underline underline-offset-2"
								onclick={() => (open = false)}
							>
								Profile
							</a>
						</p>
					{:else}
						<div class="flex flex-wrap items-center justify-between gap-3">
							<div class="flex flex-wrap items-center gap-3">
								<p class="text-sm font-semibold text-base-content">Rate all {ids.length}</p>
								<RatingStars
									size="md"
									value={picked}
									label="All {ids.length} copies"
									onchange={(value) => (pick = { trackId, value })}
								/>
							</div>
							<AsyncButton
								variant="primary"
								size="sm"
								class="max-sm:min-h-11 max-sm:w-full"
								pending={rate.isPending}
								disabled={settled}
								onclick={rateAll}
							>
								{picked > 0
									? `Apply to ${ids.length} copies`
									: `Clear rating on ${ids.length} copies`}
							</AsyncButton>
						</div>
					{/if}
				{/if}
			</div>
		{/snippet}
	</QueryBoundary>
</Modal>

{#if SpekDrawer && spekOpen && spekTrack}
	<SpekDrawer
		bind:open={spekOpen}
		source={{ kind: 'track', trackId: spekTrack.id }}
		title={spekTrack.title}
		subtitle={`${spekTrack.artist_name} · ${spekTrack.album_title}`}
		codec={spekTrack.format}
		bitDepth={spekTrack.bit_depth}
		sampleRate={spekTrack.sample_rate}
		onclose={() => (spekOpen = false)}
	/>
{/if}

{#if CompareModal && compareOpen && compareA && compareB}
	<CompareModal
		bind:open={compareOpen}
		sideA={compareA}
		sideB={compareB}
		onclose={() => (compareOpen = false)}
	/>
{/if}
