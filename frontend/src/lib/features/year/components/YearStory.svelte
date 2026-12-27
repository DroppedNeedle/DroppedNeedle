<!--
	The year as a full-screen story: one card per fact, tapped through like a
	phone's stories. On a phone it fills the screen: tap the right side or
	swipe left for the next card, the left side or swipe right for the previous
	one, hold to pause, swipe down to close, or use the labelled Previous/Next
	buttons. On a wider screen it is a phone-shaped card in the middle with
	buttons beside it, and the arrow keys and Space work. Each card moves on by
	itself after a few seconds, except when reduced motion is active or the tab
	is hidden. Cards print on plain dark stock or the year's cover palette tones
	with corner-only halftone dots, HalftonePhoto for the No. 1 artist, and
	honest covers in VinylSleeve. Share draws the card shown as an image on this
	device, in the card's own look.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { ChevronLeft, ChevronRight, Pause, Play, Share2, X } from 'lucide-svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import HalftonePhoto from '$lib/ui/HalftonePhoto.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import {
		playlistTrackToQueueItem,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		getPlaylistDetailV3Query,
		getPlaylistListV3Query
	} from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import { toPageTrack } from '$lib/features/playlists/queries/playlistV3Adapter';
	import { toastStore } from '$lib/stores/toast';
	import { saveBlob } from '$lib/utils/blobDownload';
	import type { YearReview } from '../queries/year.svelte';
	import type { LoadImage } from '../state/shareImage';
	import { STORY_NAME, storyCards } from '../state/storyCards';
	import { DEFAULT_TONES } from '../state/storyPalette';
	import { createStoryPlayback } from '../state/storyPlayback.svelte';
	import { sampleMonthTones, sampleYearTones } from '../state/storyToneSampler';
	import YearStoryCardBody from './YearStoryCardBody.svelte';
	import './yearStory.css';

	interface Props {
		review: YearReview;
		open: boolean;
	}

	let { review, open = $bindable(false) }: Props = $props();

	let tones = $state<number[]>(DEFAULT_TONES);
	let monthTones = $state<(number | null)[]>([]);
	let halftoneLoadedKey = $state<string | null>(null);

	// The person's Needle Drop playlist for this exact year, kept by lists on rotation.
	const playlists = getPlaylistListV3Query(() => open);
	const needleDrop = $derived(
		playlists.data?.flatMap((list) =>
			'rotation' in list &&
			list.rotation?.idea === 'needle_drop' &&
			list.rotation?.year === review.year
				? [list]
				: []
		)[0] ?? null
	);
	const needleDropSongs = getPlaylistDetailV3Query(
		() => needleDrop?.id ?? '',
		() => open && needleDrop !== null
	);
	const cards = $derived(
		storyCards(
			review,
			tones,
			monthTones,
			needleDrop
				? {
						id: needleDrop.id,
						name: needleDrop.name,
						songs: needleDrop.track_count,
						coverUrls: needleDrop.cover_urls,
						customCoverUrl: needleDrop.custom_cover_url ?? null
					}
				: null
		)
	);

	const playback = createStoryPlayback({
		open: () => open,
		close: () => (open = false),
		cards: () => cards
	});

	/** Play the year's playlist from its first song, and close the story to hear it. */
	function playNeedleDrop() {
		const detail = needleDropSongs.data;
		if (!detail) {
			if (needleDropSongs.isError) {
				toastStore.fromError(needleDropSongs.error, 'Could not load this playlist right now');
			}
			return;
		}
		const items = detail.tracks
			.map((track) => playlistTrackToQueueItem(toPageTrack(track)))
			.filter((item) => item !== null);
		if (items.length === 0) {
			toastStore.show({ message: 'Nothing here can be played right now', type: 'info' });
			return;
		}
		playerStore.playQueue(withPlayedFrom(items, { kind: 'playlist', id: detail.id }), 0, false);
		open = false;
	}

	function initials(name: string): string {
		return (
			name
				.split(/\s+/)
				.filter((word) => /\p{L}|\p{N}/u.test(word))
				.slice(0, 2)
				.map((word) => Array.from(word)[0])
				.join('') || '?'
		);
	}

	// Reset palettes whenever the review changes so another year's colours never linger.
	$effect(() => {
		void review;
		tones = DEFAULT_TONES;
		monthTones = [];
	});

	// The shown card's image, made as soon as the card shows, so Share runs
	// straight inside the press (Safari drops a share across a wait).
	let made = $state<{ index: number; file: File } | null>(null);
	let covers: { load: LoadImage; close: () => void } | null = null;

	// Sample the year's cover tones and month photo ring colours while open.
	$effect(() => {
		if (!open) return;
		const year = review;
		let current = true;
		void (async () => {
			try {
				const art = await import('../state/shareImage');
				if (!current) return;
				covers ??= art.onceEach(art.loadImageFromApi);
				const nextTones = await sampleYearTones(year, covers.load);
				if (!current) return;
				tones = nextTones;
				const nextMonthTones = await sampleMonthTones(year, covers.load);
				if (current) monthTones = nextMonthTones;
			} catch {
				// The palette's own order stays.
			}
		})();
		return () => {
			current = false;
		};
	});

	// Release decoded bitmaps on unmount.
	$effect(() => {
		return () => {
			covers?.close();
			covers = null;
		};
	});

	$effect(() => {
		if (!open) {
			untrack(() => {
				covers?.close();
				covers = null;
				made = null;
			});
			return;
		}
		const at = playback.activeIndex;
		const shown = playback.card;
		const year = review;
		let current = true;
		untrack(() => (made = null));
		void (async () => {
			try {
				const art = await import('../state/shareImage');
				if (!current || !shown) return;
				covers ??= art.onceEach(art.loadImageFromApi);
				const canvas = await art.drawCard(shown, year.year, covers.load);
				const png = await art.toPng(canvas);
				if (!current) return;
				const name = `droppedneedle-${year.year}-${shown.key}.png`;
				made = { index: at, file: new File([png], name, { type: 'image/png' }) };
			} catch {
				// Share stays unavailable on this card.
			}
		})();
		return () => {
			current = false;
		};
	});

	function canShare(file: File): boolean {
		try {
			return typeof navigator.canShare === 'function' && navigator.canShare({ files: [file] });
		} catch {
			return false;
		}
	}

	function share() {
		if (!made) return;
		const file = made.file;
		if (!canShare(file)) {
			saveBlob(file, file.name);
			return;
		}
		playback.pause();
		navigator.share({ files: [file] }).catch((error: unknown) => {
			if (error instanceof DOMException && error.name === 'AbortError') return;
			toastStore.fromError(error, 'The image could not be shared.');
		});
	}
</script>

<svelte:window onkeydown={playback.onKeyDown} />

<Modal bind:open title="{STORY_NAME} {review.year}" size="story">
	<div class="yr-story" data-theme="dark">
		<p class="sr-only" aria-live="polite" aria-atomic="true">{playback.announcement}</p>

		<IconButton
			label="Previous card"
			icon={ChevronLeft}
			variant="neutral"
			size="lg"
			class="yr-story__side"
			disabled={playback.activeIndex === 0}
			onclick={playback.back}
		/>

		{#if playback.card}
			{@const card = playback.card}
			{@const isTopArtist = card.key === 'top-artist' && !!card.art}
			{@const halftoneKey = isTopArtist
				? `${review.year}|${card.art?.mbid}|${card.art?.localId}|${card.headline}`
				: ''}
			<section
				class={['yr-story__card', card.dark && 'yr-story__card--dark']}
				style:--tone="var(--color-cover-{card.tone})"
				aria-roledescription="slide"
				aria-label="{playback.activeIndex + 1} of {cards.length}"
			>
				{#if isTopArtist && card.art}
					<HalftonePhoto
						class="yr-story__halftone"
						loaded={halftoneLoadedKey === halftoneKey}
						fallback={initials(card.headline)}
						fade="vertical"
					>
						{#key halftoneKey}
							<ArtistImage
								mbid={card.art.mbid ?? ''}
								localId={card.art.localId ?? null}
								artMissing={!card.art.path}
								alt=""
								size="full"
								requestSize={500}
								rounded="none"
								showPlaceholder={false}
								lazy={false}
								className="h-full w-full bg-transparent!"
								onload={() => (halftoneLoadedKey = halftoneKey)}
							/>
						{/key}
					</HalftonePhoto>
				{:else}
					<div class="dn-decor yr-story__dots" aria-hidden="true"></div>
				{/if}

				<div class="yr-story__bars" aria-hidden="true">
					{#each cards as each, i (each.key)}
						<span class="yr-story__bar">
							<span
								class="yr-story__fill"
								style:width="{i < playback.activeIndex
									? 100
									: i === playback.activeIndex
										? playback.progress * 100
										: 0}%"
							></span>
						</span>
					{/each}
				</div>
				<div class="yr-story__top">
					<span class="font-mono text-xs font-semibold tracking-[0.2em] uppercase">
						{STORY_NAME} · {review.year}
					</span>
					<div class="flex items-center gap-1">
						{#if !playback.reduced}
							<IconButton
								label={playback.stopped ? 'Play' : 'Pause'}
								icon={playback.stopped ? Play : Pause}
								size="md"
								class="yr-story__ctrl"
								onclick={playback.toggleStopped}
							/>
						{/if}
						<IconButton
							label="Close"
							icon={X}
							size="md"
							class="yr-story__ctrl"
							onclick={() => (open = false)}
						/>
					</div>
				</div>

				<!-- Taps, holds and swipes; the buttons and keys do the same for everyone else. -->
				<!-- svelte-ignore a11y_no_static_element_interactions -->
				<div
					class="yr-story__stage"
					onpointerdown={playback.onPointerDown}
					onpointerup={playback.onPointerUp}
					onpointercancel={playback.onPointerCancel}
				>
					{#key playback.activeIndex}
						<YearStoryCardBody
							{card}
							year={review.year}
							{isTopArtist}
							needleDropReady={Boolean(needleDropSongs.data)}
							needleDropError={needleDropSongs.isError}
							onPlayNeedleDrop={playNeedleDrop}
						/>
					{/key}
				</div>

				<div class="yr-story__foot">
					<IconButton
						label="Previous card"
						icon={ChevronLeft}
						variant="neutral"
						size="md"
						class="yr-story__nav"
						disabled={playback.activeIndex === 0}
						onclick={playback.back}
					/>
					<Button
						variant="neutral"
						size="md"
						icon={Share2}
						class="yr-story__share"
						disabled={made?.index !== playback.activeIndex}
						onclick={share}
					>
						Share this card
					</Button>
					<IconButton
						label="Next card"
						icon={ChevronRight}
						variant="neutral"
						size="md"
						class="yr-story__nav"
						disabled={playback.last}
						onclick={playback.next}
					/>
				</div>
			</section>
		{/if}

		<IconButton
			label="Next card"
			icon={ChevronRight}
			variant="neutral"
			size="lg"
			class="yr-story__side"
			disabled={playback.last}
			onclick={playback.next}
		/>
	</div>
</Modal>
