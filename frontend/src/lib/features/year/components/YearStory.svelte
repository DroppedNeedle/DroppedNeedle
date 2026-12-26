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
	import { prefersReducedMotion } from 'svelte/motion';
	import { ChevronLeft, ChevronRight, Pause, Play, Share2, X } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import PlaylistMosaic from '$lib/media/PlaylistMosaic.svelte';
	import BarcodeOrnament from '$lib/ui/BarcodeOrnament.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import HalftonePhoto from '$lib/ui/HalftonePhoto.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import { fly } from '$lib/ui/motion';
	import ReceiptStrip, { type ReceiptCell } from '$lib/ui/ReceiptStrip.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import VinylRecord from '$lib/ui/VinylRecord.svelte';
	import VinylSleeve from '$lib/ui/VinylSleeve.svelte';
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
	import {
		STORY_NAME,
		albumArt,
		artistArt,
		songArt,
		storyCards,
		type StoryArt
	} from '../state/storyCards';
	import { DEFAULT_TONES, mainTone, storyTones, type WeightedPixels } from '../state/storyPalette';
	import { count } from './yearFormat';

	interface Props {
		review: YearReview;
		open: boolean;
	}

	let { review, open = $bindable(false) }: Props = $props();

	/** How long a card shows before the next, in milliseconds. */
	const CARD_MS = 6000;
	/** A press held this long pauses instead of moving on. */
	const HOLD_MS = 220;
	const SWIPE_PX = 48;
	/** Cap per-frame delta so returning from a suspended tab never skips cards. */
	const MAX_FRAME_MS = 100;

	let tones = $state<number[]>(DEFAULT_TONES);
	let monthTones = $state<(number | null)[]>([]);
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
	let index = $state(0);
	let progress = $state(0);
	let held = $state(false);
	let stopped = $state(false);
	let hidden = $state(typeof document !== 'undefined' && document.hidden);
	let announcement = $state('');
	let halftoneLoadedKey = $state<string | null>(null);
	const activeIndex = $derived(cards.length > 0 ? Math.min(index, cards.length - 1) : 0);
	const card = $derived(cards[activeIndex]);
	const last = $derived(cards.length === 0 || activeIndex === cards.length - 1);

	const reduced = $derived(prefersReducedMotion.current);
	const paused = $derived(held || stopped || reduced || hidden || card?.key === 'playlist');

	const ticketCells = $derived<ReceiptCell[]>(
		card?.ticket?.stats.map((stat) => ({ figure: stat.value, label: stat.label })) ?? []
	);
	const plainList = $derived(Boolean(card?.list && !card.list.some((row) => row.art)));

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

	function go(to: number, announce = true) {
		if (to < 0 || to >= cards.length) return;
		index = to;
		progress = 0;
		if (announce) {
			const nextCard = cards[to];
			if (nextCard) {
				announcement = `Card ${to + 1} of ${cards.length}: ${nextCard.kicker}, ${nextCard.headline}`;
			}
		}
	}
	const next = () => go(activeIndex + 1);
	const back = () => go(activeIndex - 1);

	// Clamp stored index if a background refetch shrinks the card deck.
	$effect(() => {
		if (cards.length > 0 && index >= cards.length) {
			index = cards.length - 1;
			progress = 0;
		}
	});

	function toggleStopped() {
		stopped = !stopped;
		announcement = stopped ? 'Story paused' : 'Story playing';
	}

	// Open at the first card.
	$effect(() => {
		if (open) {
			untrack(() => {
				index = 0;
				progress = 0;
				stopped = false;
				announcement = '';
			});
		}
	});

	// Pause auto-advance while the tab is hidden.
	$effect(() => {
		if (typeof document === 'undefined') return;
		const onVisibility = () => {
			hidden = document.hidden;
		};
		document.addEventListener('visibilitychange', onVisibility);
		return () => document.removeEventListener('visibilitychange', onVisibility);
	});

	// The clock that fills the bar and moves on.
	$effect(() => {
		if (!open || paused) return;
		let frame = 0;
		let then = performance.now();
		const tick = (now: number) => {
			const dt = Math.min(Math.max(0, now - then), MAX_FRAME_MS);
			then = now;
			const filled = untrack(() => progress) + dt / CARD_MS;
			if (filled >= 1) {
				if (untrack(() => last)) {
					progress = 1;
					return;
				}
				untrack(() => go(activeIndex + 1, false));
			} else {
				progress = filled;
			}
			frame = requestAnimationFrame(tick);
		};
		frame = requestAnimationFrame(tick);
		return () => cancelAnimationFrame(frame);
	});

	let press: { x: number; y: number; at: number; timer: number } | null = null;

	function down(event: PointerEvent) {
		// A button or action control on the card does its own thing; the card doesn't move on.
		if (event.button !== 0 || isInteractive(event.target)) return;
		// Keep the finger's moves and its lift here, even past the card's edge.
		(event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
		press = {
			x: event.clientX,
			y: event.clientY,
			at: performance.now(),
			timer: window.setTimeout(() => (held = true), HOLD_MS)
		};
	}

	function up(event: PointerEvent) {
		if (!press) return;
		window.clearTimeout(press.timer);
		const dx = event.clientX - press.x;
		const dy = event.clientY - press.y;
		const quick = performance.now() - press.at < HOLD_MS;
		press = null;
		held = false;
		if (dy > SWIPE_PX * 2 && Math.abs(dy) > Math.abs(dx)) {
			open = false;
		} else if (Math.abs(dx) > SWIPE_PX) {
			if (dx < 0) next();
			else back();
		} else if (quick) {
			const box = (event.currentTarget as HTMLElement).getBoundingClientRect();
			if (event.clientX - box.left < box.width / 3) back();
			else next();
		}
	}

	function cancel() {
		if (press) window.clearTimeout(press.timer);
		press = null;
		held = false;
	}

	function isInteractive(target: EventTarget | null): boolean {
		return (
			target instanceof Element &&
			target.closest(
				'button, a, input, select, textarea, [role="button"], [data-story-control]'
			) !== null
		);
	}

	function key(event: KeyboardEvent) {
		if (!open) return;
		if (event.key === 'ArrowRight') next();
		else if (event.key === 'ArrowLeft') back();
		else if (event.key === ' ') {
			if (reduced || isInteractive(event.target)) return;
			toggleStopped();
		} else if (event.key === 'Enter') {
			return;
		} else return;
		event.preventDefault();
	}

	/** A cover's colours, read small: its pixels as RGBA bytes. */
	function pixels(image: ImageBitmap): Uint8ClampedArray | null {
		const canvas = document.createElement('canvas');
		canvas.width = canvas.height = 32;
		const ctx = canvas.getContext('2d', { willReadFrequently: true });
		if (!ctx) return null;
		ctx.drawImage(image, 0, 0, 32, 32);
		return ctx.getImageData(0, 0, 32, 32).data;
	}

	// Reset palettes whenever the review changes so another year's colours never linger.
	$effect(() => {
		void review;
		tones = DEFAULT_TONES;
		monthTones = [];
	});

	// The year's colours, from its top albums' covers weighed by rank and its
	// top songs' at half that, and each month's photo ring colour (deduped by
	// path). A picture that cannot be read is left out; with none, the palette's
	// own order stays.
	$effect(() => {
		if (!open) return;
		const year = review;
		let current = true;
		void (async () => {
			try {
				const art = await import('../state/shareImage');
				if (!current) return;
				covers ??= art.onceEach(art.loadImageFromApi);
				const load = covers.load;
				const picks: [string | null, number][] = [
					...year.top_albums
						.slice(0, 5)
						.map((a, i): [string | null, number] => [albumArt(a).path, 5 - i]),
					...year.top_songs
						.slice(0, 5)
						.map((s, i): [string | null, number] => [songArt(s).path, (5 - i) / 2])
				];
				const read = await Promise.all(
					picks.map(async ([path, weight]): Promise<WeightedPixels | null> => {
						const image = path ? await load(path) : null;
						const data = image ? pixels(image) : null;
						return data ? { data, weight } : null;
					})
				);
				if (current) tones = storyTones(read.filter((cover) => cover !== null));
				const seen: Record<string, Promise<number | null>> = Object.create(null);
				const toneFor = (path: string) => {
					let pending = seen[path];
					if (!pending) {
						pending = load(path).then((image) => {
							const data = image ? pixels(image) : null;
							return data ? mainTone(data) : null;
						});
						seen[path] = pending;
					}
					return pending;
				};
				const photos = await Promise.all(
					year.month_artists.map((artist) => {
						const path = artist ? artistArt(artist).path : null;
						return path ? toneFor(path) : Promise.resolve(null);
					})
				);
				if (current) monthTones = photos;
			} catch {
				// The palette's own order stays.
			}
		})();
		return () => {
			current = false;
		};
	});

	// The shown card's image, made as soon as the card shows, so Share runs
	// straight inside the press (Safari drops a share across a wait).
	let made = $state<{ index: number; file: File } | null>(null);
	let covers: { load: LoadImage; close: () => void } | null = null;

	// Release decoded bitmaps and any pending hold timer on unmount.
	$effect(() => {
		return () => {
			if (press) window.clearTimeout(press.timer);
			press = null;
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
		const at = activeIndex;
		const shown = card;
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
		stopped = true;
		navigator.share({ files: [file] }).catch((error: unknown) => {
			if (error instanceof DOMException && error.name === 'AbortError') return;
			toastStore.fromError(error, 'The image could not be shared.');
		});
	}
</script>

<svelte:window onkeydown={key} />

{#snippet picture(art: StoryArt)}
	<span class="yr-story__pic" aria-hidden="true">
		{#if art.round}
			<ArtistImage
				mbid={art.mbid ?? ''}
				localId={art.localId ?? null}
				artMissing={!art.path}
				alt={art.seed}
				size="full"
				requestSize={500}
				rounded="full"
				lazy={false}
				className="h-full w-full"
			/>
		{:else}
			<AlbumImage
				mbid={art.mbid ?? ''}
				albumId={art.albumId ?? undefined}
				customUrl={!art.albumId && !art.mbid ? art.path : null}
				available={art.coverAvailable || (!art.albumId && Boolean(art.path))}
				artMissing={!art.path}
				alt={art.seed}
				size="full"
				requestSize={500}
				rounded="none"
				lazy={false}
				className="h-full w-full"
			/>
		{/if}
	</span>
{/snippet}

<Modal bind:open title="{STORY_NAME} {review.year}" size="story">
	<div class="yr-story" data-theme="dark">
		<p class="sr-only" aria-live="polite" aria-atomic="true">{announcement}</p>

		<IconButton
			label="Previous card"
			icon={ChevronLeft}
			variant="neutral"
			size="lg"
			class="yr-story__side"
			disabled={activeIndex === 0}
			onclick={back}
		/>

		{#if card}
			{@const isTopArtist = card.key === 'top-artist' && !!card.art}
			{@const halftoneKey = isTopArtist
				? `${review.year}|${card.art?.mbid}|${card.art?.localId}|${card.headline}`
				: ''}
			<section
				class={['yr-story__card', card.dark && 'yr-story__card--dark']}
				style:--tone="var(--color-cover-{card.tone})"
				aria-roledescription="slide"
				aria-label="{activeIndex + 1} of {cards.length}"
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
								style:width="{i < activeIndex ? 100 : i === activeIndex ? progress * 100 : 0}%"
							></span>
						</span>
					{/each}
				</div>
				<div class="yr-story__top">
					<span class="font-mono text-xs font-semibold tracking-[0.2em] uppercase">
						{STORY_NAME} · {review.year}
					</span>
					<div class="flex items-center gap-1">
						{#if !reduced}
							<IconButton
								label={stopped ? 'Play' : 'Pause'}
								icon={stopped ? Play : Pause}
								size="md"
								class="yr-story__ctrl"
								onclick={toggleStopped}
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
				<div class="yr-story__stage" onpointerdown={down} onpointerup={up} onpointercancel={cancel}>
					{#key activeIndex}
						<div
							class={[
								'yr-story__body',
								isTopArtist && 'yr-story__body--artist',
								card.months && 'yr-story__body--tight'
							]}
							in:fly={{ y: 24, duration: 360 }}
						>
							<Tape look={card.dark ? 'acid' : 'ink'}>{card.kicker}</Tape>
							{#if card.key === 'intro'}
								<VinylRecord sheen="acid" label class="yr-story__record" />
							{:else if card.playlist}
								<div class="yr-story__cover" aria-hidden="true">
									<PlaylistMosaic
										playlistId={card.playlist.id}
										coverUrls={card.playlist.coverUrls}
										customCoverUrl={card.playlist.customCoverUrl}
										size="w-full h-full"
										rounded="rounded-lg"
									/>
								</div>
							{:else if card.art && !isTopArtist}
								<VinylSleeve playing class="yr-story__sleeve">
									{@render picture(card.art)}
								</VinylSleeve>
							{/if}
							{#if card.ticket}
								{@const ticket = card.ticket}
								<Card variant="paper" padding="none" class="yr-story__ticket">
									<div class="yr-story__ticket-head">
										{#if ticket.covers.length > 0}
											<div class="yr-story__mosaic">
												{#each ticket.covers as art, i (i)}
													<span>{@render picture(art)}</span>
												{/each}
											</div>
										{/if}
										<div class="yr-story__ticket-meta">
											<h2 class="yr-story__ticket-title">{STORY_NAME} {review.year}</h2>
											<p class="yr-story__label">DroppedNeedle</p>
											{#if ticket.soFar}
												<p class="yr-story__label">So far</p>
											{/if}
											{#if ticket.listens}
												<p class="yr-story__label">With ListenBrainz</p>
											{/if}
										</div>
										{#if ticket.photo}
											<div class="yr-story__ticket-photo">{@render picture(ticket.photo)}</div>
										{/if}
									</div>
									{#if ticket.lists.length > 0}
										<div class="yr-story__ticket-lists">
											{#each ticket.lists as list (list.label)}
												<div
													class="yr-story__ticket-list"
													style:--sc="var(--color-cover-{list.tone})"
												>
													<p class="yr-story__chip">{list.label}</p>
													<ol>
														{#each list.items as item, n (n)}
															<li>
																<span class="yr-story__ticket-rank">{n + 1}</span>{item}
															</li>
														{/each}
													</ol>
												</div>
											{/each}
										</div>
									{/if}
									<div class="yr-story__ticket-stats">
										<ReceiptStrip flat cells={ticketCells} label="Your year in numbers" />
									</div>
									<div class="yr-story__ticket-foot" aria-hidden="true">
										<BarcodeOrnament keepOnPhone class="yr-story__barcode" />
										<span class="yr-story__label">No. {review.year}</span>
									</div>
								</Card>
							{:else}
								<h2
									class={[
										'yr-story__headline',
										(card.art || card.list || card.months || card.playlist) &&
											'yr-story__headline--small'
									]}
								>
									{card.headline}
								</h2>
								{#if card.line}
									<p class="yr-story__line">{card.line}</p>
								{/if}
								{#if card.key === 'playlist'}
									<div class="yr-story__action" data-story-control>
										<Button
											variant="primary"
											size="display-sm"
											icon={Play}
											aria-label="Play {card.headline}"
											disabled={!needleDropSongs.data}
											onclick={playNeedleDrop}
										>
											Play
										</Button>
										{#if needleDropSongs.isError}
											<p class="yr-story__error" role="status">
												Could not load this playlist right now.
											</p>
										{/if}
									</div>
								{/if}
								{#if card.months}
									{@const monthRows = Math.min(6, Math.ceil(card.months.length / 2))}
									<ol class="yr-story__months" style:--month-rows={monthRows}>
										{#each card.months as month (month.label)}
											<li
												class={['yr-story__month', month.top && 'yr-story__month--top']}
												style:--mc="var(--color-cover-{month.tone})"
											>
												<span class="yr-story__month-avatar">
													{@render picture(month.art)}
												</span>
												<span class="yr-story__month-info">
													<span class="yr-story__month-meta">
														<span class="yr-story__month-head">
															<span>{month.label}</span>
															{#if month.top}
																<span class="yr-story__top-tag" aria-hidden="true">#1</span>
																<span class="sr-only">Your No. 1 artist this year</span>
															{/if}
														</span>
														{#if month.minutes !== null}
															<span class="yr-story__month-min">{count(month.minutes)} min</span>
														{/if}
													</span>
													<span class="yr-story__month-artist">{month.name}</span>
												</span>
											</li>
										{/each}
									</ol>
								{/if}
								{#if card.list}
									<ol class={['yr-story__list', plainList && 'yr-story__list--plain']}>
										{#each card.list as row (row.rank)}
											<li>
												<span class={['font-display text-3xl', plainList && 'yr-story__rank-acid']}>
													{row.rank}
												</span>
												{#if row.art}
													<span
														class={['yr-story__thumb', row.art.round && 'yr-story__thumb--round']}
													>
														{@render picture(row.art)}
													</span>
												{/if}
												<span class="min-w-0">
													<span class="block truncate font-bold">{row.name}</span>
													<span
														class="block truncate font-mono text-xs tracking-wider uppercase tabular-nums"
													>
														{row.sub}
													</span>
												</span>
											</li>
										{/each}
									</ol>
								{/if}
							{/if}
						</div>
					{/key}
				</div>

				<div class="yr-story__foot">
					<IconButton
						label="Previous card"
						icon={ChevronLeft}
						variant="neutral"
						size="md"
						class="yr-story__nav"
						disabled={activeIndex === 0}
						onclick={back}
					/>
					<Button
						variant="neutral"
						size="md"
						icon={Share2}
						class="yr-story__share"
						disabled={made?.index !== activeIndex}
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
						disabled={last}
						onclick={next}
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
			disabled={last}
			onclick={next}
		/>
	</div>
</Modal>

<style>
	/* The story looks the same in every theme: pinned dark root, plain dark stock
	   or the year's cover palette tones, dark ink and cream paper. */
	.yr-story {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 1.5rem;
		height: 100dvh;
		pointer-events: none;
		background: color-mix(in oklab, var(--dn-vinyl) 85%, transparent);
	}
	.yr-story > :global(*) {
		pointer-events: auto;
	}
	.yr-story :global(.yr-story__side) {
		display: none;
	}
	.yr-story__card {
		--ink: var(--color-cover-ink);
		--pale: var(--color-cover-ink-pale);
		position: relative;
		isolation: isolate;
		color: var(--ink);
		background: var(--tone);
		display: flex;
		flex-direction: column;
		width: 100%;
		height: 100dvh;
		overflow: hidden;
		user-select: none;
		padding: calc(env(safe-area-inset-top) + 0.75rem) 1.25rem
			calc(env(safe-area-inset-bottom) + 1rem);
	}
	/* Focus ring flips to dark ink on bright cover-tone cards for >= 3:1 contrast. */
	.yr-story__card:not(.yr-story__card--dark) {
		--dn-focus: var(--color-cover-ink);
	}
	.yr-story__card--dark {
		color: var(--color-base-content);
		background: var(--color-base-100);
	}
	@media (min-width: 768px) and (min-height: 540px) {
		.yr-story :global(.yr-story__side) {
			display: inline-flex;
		}
		.yr-story :global(.yr-story__nav) {
			display: none;
		}
		.yr-story__card {
			width: auto;
			height: min(92dvh, 56rem);
			aspect-ratio: 9 / 16;
			border-radius: 1.25rem;
			padding: 1rem 1.5rem 1.25rem;
		}
	}

	/* Halftone portrait for No. 1 artist: starts below the top bar, fades top and bottom into dark stock. */
	.yr-story__card :global(.yr-story__halftone) {
		position: absolute;
		inset: calc(env(safe-area-inset-top) + 4.5rem) 0 38% 0;
		z-index: 0;
	}

	/* Corner-only halftone dots: sit below the top control bar, never behind buttons or text. */
	.yr-story__dots {
		position: absolute;
		top: calc(env(safe-area-inset-top) + 4.5rem);
		right: 0;
		width: 8rem;
		height: 8rem;
		z-index: 0;
		pointer-events: none;
		background-image: radial-gradient(
			circle,
			color-mix(in oklab, var(--ink) 22%, transparent) 0 1.3px,
			transparent 1.7px
		);
		background-size: 9px 9px;
		-webkit-mask-image: radial-gradient(circle at 100% 0%, var(--dn-vinyl) 0%, transparent 72%);
		mask-image: radial-gradient(circle at 100% 0%, var(--dn-vinyl) 0%, transparent 72%);
	}
	.yr-story__card--dark .yr-story__dots {
		background-image: radial-gradient(
			circle,
			color-mix(in oklab, var(--dn-action) 38%, transparent) 0 1.2px,
			transparent 1.6px
		);
	}
	@media (max-height: 760px) {
		.yr-story__dots {
			display: none;
		}
	}

	.yr-story__bars,
	.yr-story__top,
	.yr-story__stage,
	.yr-story__foot {
		position: relative;
		z-index: 1;
	}

	.yr-story__bars {
		display: flex;
		gap: 0.25rem;
	}
	.yr-story__bar {
		flex: 1;
		height: 0.2rem;
		border-radius: 999px;
		background: color-mix(in oklab, currentColor 25%, transparent);
		overflow: hidden;
	}
	.yr-story__fill {
		display: block;
		height: 100%;
		background: currentColor;
	}
	.yr-story__top :global(.btn) {
		color: inherit;
	}
	.yr-story__top {
		display: flex;
		align-items: center;
		justify-content: space-between;
		margin-top: 0.5rem;
	}
	.yr-story :global(.yr-story__ctrl),
	.yr-story :global(.yr-story__nav) {
		min-width: 2.75rem;
		min-height: 2.75rem;
	}
	.yr-story :global(.yr-story__share) {
		min-height: 2.75rem;
	}
	.yr-story__stage {
		flex: 1;
		min-height: 0;
		display: flex;
		overflow: hidden;
		touch-action: none;
		cursor: pointer;
	}
	@media (max-height: 700px) {
		.yr-story__stage {
			overflow-y: auto;
			touch-action: pan-y;
		}
	}
	.yr-story__body {
		display: flex;
		flex-direction: column;
		justify-content: safe center;
		align-items: center;
		gap: 1rem;
		width: 100%;
		min-width: 0;
		margin-block: auto;
		padding-block: 0.5rem;
		text-align: center;
	}
	.yr-story__body--artist {
		margin-top: auto;
		margin-bottom: 0;
		padding-bottom: 1rem;
	}
	.yr-story__body--tight {
		gap: 0.65rem;
	}
	/* Every picture is a square its placeholder fills. */
	.yr-story__pic {
		position: relative;
		display: block;
		width: 100%;
		aspect-ratio: 1;
		overflow: hidden;
	}
	.yr-story__body :global(.yr-story__record) {
		width: min(72%, 18rem);
	}
	.yr-story__body :global(.yr-story__sleeve) {
		width: min(80%, 20rem);
	}
	/* The year's playlist cover: kit PlaylistMosaic, whole and unshaded. */
	.yr-story__cover {
		width: min(64%, 17rem);
		aspect-ratio: 1;
	}
	.yr-story__action {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 0.5rem;
	}
	.yr-story__error {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}
	.yr-story__headline {
		color: inherit;
		font-family: var(--font-display);
		font-size: clamp(2.75rem, 13vw, 5rem);
		line-height: 0.95;
		text-transform: uppercase;
		overflow-wrap: anywhere;
		text-wrap: balance;
		display: -webkit-box;
		-webkit-box-orient: vertical;
		-webkit-line-clamp: 3;
		line-clamp: 3;
		overflow: hidden;
	}
	.yr-story__headline--small {
		font-size: clamp(2rem, 9vw, 3rem);
	}
	.yr-story__line {
		font-size: 1.0625rem;
		font-weight: 700;
		text-wrap: balance;
	}
	.yr-story__label {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.14em;
		text-transform: uppercase;
	}

	/* Month by month: 2x6 stacked cells in DOM order Jan..Dec via column flow,
	   plain dark stock with 1px photo-colour rings around circular artist avatars. */
	.yr-story__months {
		display: grid;
		grid-auto-flow: column;
		grid-template-rows: repeat(var(--month-rows, 6), auto);
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.35rem;
		width: 100%;
		text-align: left;
	}
	.yr-story__month {
		display: flex;
		align-items: center;
		gap: 0.45rem;
		min-width: 0;
		padding: 0.35rem 0.45rem;
		border-radius: 0.375rem;
		background: color-mix(in oklab, var(--pale) 5%, transparent);
		border: 1px solid color-mix(in oklab, var(--pale) 12%, transparent);
	}
	.yr-story__month-avatar {
		flex: none;
		width: 1.75rem;
		height: 1.75rem;
		border-radius: 999px;
		overflow: hidden;
		border: 1px solid var(--mc);
	}
	.yr-story__month-avatar :global(*) {
		border-radius: 999px;
	}
	.yr-story__month-info {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 0.08rem;
	}
	.yr-story__month-meta {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.yr-story__month-head {
		display: inline-flex;
		align-items: center;
		gap: 0.25rem;
		min-width: 0;
	}
	.yr-story__top-tag {
		flex: none;
		display: inline-block;
		padding: 0 0.25rem;
		border-radius: 0.1875rem;
		background: var(--dn-action);
		color: var(--dn-action-content);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		line-height: 1.2;
		letter-spacing: 0.02em;
		text-transform: uppercase;
		white-space: nowrap;
	}
	.yr-story__month-min {
		flex: none;
		white-space: nowrap;
	}
	.yr-story__month-artist {
		display: block;
		width: 100%;
		min-width: 0;
		font-size: 0.8125rem;
		font-weight: 600;
		line-height: 1.25;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.yr-story__month--top .yr-story__month-artist {
		color: var(--dn-action);
	}

	.yr-story__list {
		display: flex;
		flex-direction: column;
		gap: 0.55rem;
		width: 100%;
		text-align: left;
	}
	.yr-story__list li {
		display: grid;
		grid-template-columns: 2rem auto minmax(0, 1fr);
		align-items: center;
		gap: 0.75rem;
	}
	.yr-story__list--plain li {
		grid-template-columns: 2rem minmax(0, 1fr);
		padding: 0.45rem 0.65rem;
		border-radius: 0.375rem;
		background: color-mix(in oklab, var(--pale) 5%, transparent);
		border: 1px solid color-mix(in oklab, var(--pale) 10%, transparent);
	}
	.yr-story__rank-acid {
		color: var(--dn-action);
	}
	.yr-story__thumb {
		display: block;
		width: 3rem;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: 3px;
		box-shadow: 0 0.3rem 0.8rem color-mix(in oklab, var(--dn-vinyl) 40%, transparent);
	}
	.yr-story__list li:first-child .yr-story__thumb {
		width: 4rem;
	}
	.yr-story__thumb--round {
		border-radius: 999px;
	}

	/* The summary: a kit paper card with an acid head, the year's lists in its
	   colours, a flat ReceiptStrip for counts, and a kit BarcodeOrnament foot. */
	.yr-story__body :global(.yr-story__ticket) {
		width: 100%;
		overflow: hidden;
		text-align: left;
		rotate: -0.6deg;
		box-shadow: 0 1rem 2.5rem color-mix(in oklab, var(--dn-vinyl) 55%, transparent);
	}
	.yr-story__ticket-head {
		display: flex;
		align-items: center;
		gap: 0.65rem;
		padding: 0.65rem 0.75rem;
		background: var(--dn-action);
		color: var(--dn-action-content);
	}
	.yr-story__mosaic {
		flex: none;
		display: grid;
		grid-template-columns: 1fr 1fr;
		width: 4.5rem;
		overflow: hidden;
		border: 1px solid var(--dn-paper);
		border-radius: 3px;
		rotate: -3deg;
		box-shadow: 0 0.3rem 0.8rem color-mix(in oklab, var(--dn-vinyl) 30%, transparent);
	}
	.yr-story__mosaic span {
		display: block;
		aspect-ratio: 1;
	}
	.yr-story__ticket-meta {
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 0.1rem;
	}
	.yr-story__ticket-meta .yr-story__label {
		line-height: 1.15;
	}
	.yr-story__ticket-title {
		color: inherit;
		font-family: var(--font-display);
		font-size: 1.85rem;
		line-height: 0.92;
		text-transform: uppercase;
	}
	.yr-story__ticket-photo {
		flex: none;
		width: 3rem;
		aspect-ratio: 1;
		margin-left: auto;
		padding: 2px;
		border-radius: 999px;
		overflow: hidden;
		background: var(--dn-paper);
	}
	.yr-story__ticket-photo :global(*) {
		border-radius: 999px;
	}
	.yr-story__ticket-lists {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.45rem;
		padding: 0.6rem 0.75rem 0;
	}
	.yr-story__ticket-list {
		min-width: 0;
		padding: 0.45rem 0.5rem;
		border-radius: 0.375rem;
		background: color-mix(in oklab, var(--sc) 28%, var(--dn-paper));
	}
	.yr-story__chip {
		display: inline-block;
		margin-bottom: 0.3rem;
		padding: 0.125rem 0.45rem;
		border-radius: 0.25rem;
		background: var(--sc);
		color: var(--color-cover-ink);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		rotate: -1.5deg;
	}
	.yr-story__ticket-list li {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 0.8125rem;
		font-weight: 700;
		line-height: 1.4;
	}
	.yr-story__ticket-list li:first-child {
		font-size: 0.9375rem;
		font-weight: 800;
	}
	.yr-story__ticket-rank {
		margin-right: 0.35rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
	}
	.yr-story__ticket-stats {
		margin-top: 0.5rem;
		border-top: 1px dashed var(--dn-paper-border);
	}
	.yr-story__ticket-foot {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.6rem;
		padding: 0.45rem 0.75rem 0.6rem;
		border-top: 1px dashed var(--dn-paper-border);
	}
	.yr-story__ticket-foot :global(.yr-story__barcode) {
		height: 1.5rem;
		max-width: 65%;
		color: var(--dn-paper-content);
	}
	.yr-story__foot {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 0.75rem;
		margin-top: 0.5rem;
	}

	@media (prefers-reduced-motion: reduce) {
		.yr-story__body :global(.yr-story__ticket),
		.yr-story__mosaic,
		.yr-story__chip {
			rotate: none;
		}
	}
</style>
