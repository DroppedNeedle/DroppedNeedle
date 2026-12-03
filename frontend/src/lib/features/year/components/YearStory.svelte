<!--
	The year as a full-screen story: one card per fact, tapped through like a
	phone's stories. On a phone it fills the screen: tap the right side or
	swipe left for the next card, the left side or swipe right for the last,
	hold to pause, swipe down to close. On a wider screen it is a phone-shaped
	card in the middle with buttons beside it, and the arrow keys and Space
	work. Each card moves on by itself after a few seconds, except for someone
	who asked for less motion. Its colours come from the year's own covers.
	Share draws the card shown as an image on this device, in the card's
	own look.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { ChevronLeft, ChevronRight, Pause, Play, Share2, X } from 'lucide-svelte';
	import { getApiUrl } from '$lib/api/api-utils';
	import Button from '$lib/ui/Button.svelte';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import { fly } from '$lib/ui/motion';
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

	let tones = $state<number[]>(DEFAULT_TONES);
	let monthTones = $state<(number | null)[]>([]);
	// The person's Needle Drop playlist, kept by the lists on rotation.
	const playlists = getPlaylistListV3Query(() => open);
	const needleDrop = $derived(
		playlists.data?.flatMap((list) =>
			'rotation' in list && list.rotation?.idea === 'needle_drop' ? [list] : []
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
			needleDrop ? { name: needleDrop.name, songs: needleDrop.track_count } : null
		)
	);

	/** Play the year's playlist from its first song, and close the story to hear it. */
	function playNeedleDrop() {
		const detail = needleDropSongs.data;
		if (!detail) return;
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
	const card = $derived(cards[index]);
	const last = $derived(index === cards.length - 1);

	const reduced =
		typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
	const paused = $derived(held || stopped || reduced);

	function go(to: number) {
		if (to < 0 || to >= cards.length) return;
		index = to;
		progress = 0;
	}
	const next = () => go(index + 1);
	const back = () => go(index - 1);

	// Open at the first card.
	$effect(() => {
		if (open) {
			untrack(() => {
				index = 0;
				progress = 0;
				stopped = false;
			});
		}
	});

	// The clock that fills the bar and moves on.
	$effect(() => {
		if (!open || paused) return;
		let frame = 0;
		let then = performance.now();
		const tick = (now: number) => {
			const step = (now - then) / CARD_MS;
			then = now;
			const filled = untrack(() => progress) + step;
			if (filled >= 1) {
				if (untrack(() => last)) {
					progress = 1;
					return;
				}
				untrack(next);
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
		// A button on the card does its own thing; the card doesn't move on.
		if (event.button !== 0 || (event.target as Element).closest('button')) return;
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

	function key(event: KeyboardEvent) {
		if (!open) return;
		if (event.key === 'ArrowRight') next();
		else if (event.key === 'ArrowLeft') back();
		else if (event.key === ' ') stopped = !stopped;
		else return;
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

	// The year's colours, from its top albums' covers weighed by rank and its
	// top songs' at half that, and each month's from its artist's photo. A
	// picture that cannot be read is left out; with none, the palette's own
	// order stays.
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
				const photos = await Promise.all(
					year.month_artists.map(async (artist) => {
						const path = artist ? artistArt(artist).path : null;
						const image = path ? await load(path) : null;
						const data = image ? pixels(image) : null;
						return data ? mainTone(data) : null;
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

	$effect(() => {
		if (!open) {
			untrack(() => {
				covers?.close();
				covers = null;
				made = null;
			});
			return;
		}
		const at = index;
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
			toastStore.notify('The image could not be shared.', 'error');
		});
	}

	const artUrl = (path: string | null) => (path ? getApiUrl(path) : null);
</script>

<svelte:window onkeydown={key} />

{#snippet picture(art: StoryArt)}
	<span class="yr-story__pic">
		{#if artUrl(art.path)}
			<img src={artUrl(art.path)} alt="" class="h-full w-full object-cover" />
		{:else}
			<CoverPlaceholder id={art.seed} name={art.seed} kind={art.round ? 'artist' : 'album'} />
		{/if}
	</span>
{/snippet}

<Modal bind:open title="{STORY_NAME} {review.year}" size="story">
	<div class="yr-story">
		<IconButton
			label="Last card"
			icon={ChevronLeft}
			variant="neutral"
			size="lg"
			class="yr-story__side"
			disabled={index === 0}
			onclick={back}
		/>

		{#if card}
			{@const lit = card.backdrop ? artUrl(card.backdrop.path) : null}
			<section
				class={['yr-story__card', (card.dark || card.backdrop) && 'yr-story__card--dark']}
				style:--tone="var(--color-cover-{card.tone})"
				aria-roledescription="slide"
				aria-label="{index + 1} of {cards.length}"
			>
				{#if lit}
					<img src={lit} alt="" class="yr-story__backdrop" />
					<div class="yr-story__shade" aria-hidden="true"></div>
				{/if}
				<div class="yr-story__dots" aria-hidden="true"></div>
				<div class="yr-story__bars" aria-hidden="true">
					{#each cards as each, i (each.key)}
						<span class="yr-story__bar">
							<span
								class="yr-story__fill"
								style:width="{i < index ? 100 : i === index ? progress * 100 : 0}%"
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
								size="sm"
								onclick={() => (stopped = !stopped)}
							/>
						{/if}
						<IconButton label="Close" icon={X} size="sm" onclick={() => (open = false)} />
					</div>
				</div>

				<!-- Taps, holds and swipes; the buttons and keys do the same for everyone else. -->
				<!-- svelte-ignore a11y_no_static_element_interactions -->
				<div class="yr-story__stage" onpointerdown={down} onpointerup={up} onpointercancel={cancel}>
					{#key index}
						<div
							class={['yr-story__body', card.months && 'yr-story__body--tight']}
							in:fly={{ y: 24, duration: 360 }}
						>
							<Tape look={card.dark || card.backdrop ? 'acid' : 'ink'}>{card.kicker}</Tape>
							{#if card.key === 'intro'}
								<VinylRecord sheen="acid" label class="yr-story__record" />
							{:else if card.art?.round}
								<div class="yr-story__portrait">{@render picture(card.art)}</div>
							{:else if card.mosaic}
								<div class="yr-story__cover">
									<div class="yr-story__cover-art">
										{#each card.mosaic as art, i (i)}
											<span>{@render picture(art)}</span>
										{/each}
									</div>
									<div class="yr-story__cover-name">
										<Tape size="sm">{review.year}</Tape>
										<span>{STORY_NAME}</span>
									</div>
								</div>
							{:else if card.art}
								<VinylSleeve playing class="yr-story__sleeve">
									{@render picture(card.art)}
								</VinylSleeve>
							{/if}
							{#if card.ticket}
								{@const ticket = card.ticket}
								<div class="yr-story__ticket">
									<div class="yr-story__ticket-head">
										{#if ticket.covers.length > 0}
											<div class="yr-story__mosaic">
												{#each ticket.covers as art, i (i)}
													<span>{@render picture(art)}</span>
												{/each}
											</div>
										{/if}
										<div class="min-w-0">
											<h2 class="yr-story__ticket-title">{STORY_NAME} {review.year}</h2>
											<p class="yr-story__label">
												DroppedNeedle{ticket.listens ? ' · with ListenBrainz' : ''}{ticket.soFar
													? ' · so far'
													: ''}
											</p>
										</div>
										{#if ticket.photo}
											<div class="yr-story__ticket-photo">{@render picture(ticket.photo)}</div>
										{/if}
									</div>
									<div class="yr-story__ticket-lists">
										{#each ticket.lists as list (list.label)}
											<div
												class="yr-story__ticket-list"
												style:--sc="var(--color-cover-{list.tone})"
											>
												<p class="yr-story__chip">{list.label}</p>
												<ol>
													{#each list.items as item, n (n)}
														<li><span class="mr-1.5 font-display">{n + 1}</span>{item}</li>
													{/each}
												</ol>
											</div>
										{/each}
									</div>
									<div class="yr-story__ticket-stats">
										{#each ticket.stats as stat (stat.label)}
											<div style:--sc="var(--color-cover-{stat.tone})">
												<strong>{stat.value}</strong>
												<span>{stat.label}</span>
											</div>
										{/each}
									</div>
									<div class="yr-story__ticket-foot" aria-hidden="true">
										<span class="yr-story__barcode"></span>
										<span class="yr-story__label">No. {review.year}</span>
									</div>
								</div>
							{:else}
								<h2
									class={[
										'yr-story__headline',
										(card.art || card.list || card.months || card.mosaic) &&
											'yr-story__headline--small'
									]}
								>
									{card.headline}
								</h2>
								{#if card.line}
									<p class="yr-story__line">{card.line}</p>
								{/if}
								{#if card.key === 'playlist'}
									<Button
										variant="primary"
										size="display-sm"
										icon={Play}
										disabled={!needleDropSongs.data}
										onclick={playNeedleDrop}
									>
										Play {card.headline}
									</Button>
								{/if}
								{#if card.months}
									<ol class="yr-story__months">
										{#each card.months as month (month.label)}
											<li
												class={['yr-story__month', month.top && 'yr-story__month--top']}
												style:--mc="var(--color-cover-{month.tone})"
											>
												<span class="yr-story__month-bar" style:width="{month.share * 100}%"></span>
												<span class="yr-story__month-name">{month.label}</span>
												<span class="yr-story__thumb yr-story__thumb--month rounded-full">
													{@render picture(month.art)}
												</span>
												<span class="truncate font-bold">{month.name}</span>
												<span class="font-mono text-xs font-semibold">
													{count(month.minutes)} min
												</span>
											</li>
										{/each}
									</ol>
								{/if}
								{#if card.list}
									<ol class="yr-story__list">
										{#each card.list as row (row.rank)}
											<li>
												<span class="font-display text-3xl">{row.rank}</span>
												{#if row.art}
													<span class={['yr-story__thumb', row.art.round && 'rounded-full']}>
														{@render picture(row.art)}
													</span>
												{/if}
												<span class="min-w-0">
													<span class="block truncate font-bold">{row.name}</span>
													<span class="block truncate font-mono text-xs tracking-wider uppercase">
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
					<Button
						variant="neutral"
						size="sm"
						icon={Share2}
						disabled={made?.index !== index}
						onclick={share}
					>
						Share this card
					</Button>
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
	/* The story looks the same in every theme: the cover palette's colours,
	   its dark ink and pale paper, and the app's black stock and acid. */
	.yr-story {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 1.5rem;
		height: 100dvh;
		background: rgb(0 0 0 / 0.85);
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
	.yr-story__card--dark {
		color: var(--pale);
		background: var(--dn-vinyl);
	}
	@media (min-width: 768px) {
		.yr-story :global(.yr-story__side) {
			display: inline-flex;
		}
		.yr-story__card {
			width: auto;
			height: min(92dvh, 56rem);
			aspect-ratio: 9 / 16;
			border-radius: 1.25rem;
			padding: 1rem 1.5rem 1.25rem;
		}
	}
	/* The card's own art, blurred behind it and darkened toward the foot. */
	.yr-story__backdrop {
		position: absolute;
		inset: -12%;
		z-index: -2;
		width: 124%;
		height: 124%;
		max-width: none;
		object-fit: cover;
		filter: blur(2.5rem) saturate(1.7);
	}
	.yr-story__shade {
		position: absolute;
		inset: 0;
		z-index: -1;
		background: linear-gradient(rgb(0 0 0 / 0.25), rgb(0 0 0 / 0.55) 55%, rgb(0 0 0 / 0.85));
	}
	/* Halftone dots fading from the top corner: ink on colour, acid on black. */
	.yr-story__dots {
		position: absolute;
		inset: 0;
		z-index: -1;
		pointer-events: none;
		background-image: radial-gradient(
			circle,
			color-mix(in oklab, var(--ink) 16%, transparent) 0 1.4px,
			transparent 1.8px
		);
		background-size: 10px 10px;
		mask-image: linear-gradient(160deg, #000, transparent 55%);
	}
	.yr-story__card--dark .yr-story__dots {
		background-image: radial-gradient(
			circle,
			color-mix(in oklab, var(--dn-action) 22%, transparent) 0 1.3px,
			transparent 1.6px
		);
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
	.yr-story__stage {
		flex: 1;
		min-height: 0;
		display: flex;
		touch-action: none;
		cursor: pointer;
	}
	.yr-story__body {
		display: flex;
		flex-direction: column;
		justify-content: center;
		align-items: center;
		gap: 1.1rem;
		width: 100%;
		min-width: 0;
		text-align: center;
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
		width: min(72%, 20rem);
	}
	.yr-story__body :global(.yr-story__sleeve) {
		width: min(80%, 22rem);
	}
	.yr-story__portrait {
		width: min(62%, 18rem);
		aspect-ratio: 1;
		padding: 0.35rem;
		border-radius: 999px;
		overflow: hidden;
		background: var(--pale);
		box-shadow: 0 1rem 2.5rem rgb(0 0 0 / 0.5);
	}
	.yr-story__portrait :global(img),
	.yr-story__portrait :global(*) {
		border-radius: 999px;
	}
	/* The year's playlist cover: four covers under a dark fade, its name on top. */
	.yr-story__cover {
		position: relative;
		width: min(70%, 20rem);
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: 4px;
		box-shadow: 0 1rem 2.5rem rgb(0 0 0 / 0.55);
	}
	.yr-story__cover-art {
		display: grid;
		grid-template-columns: 1fr 1fr;
	}
	.yr-story__cover-name {
		position: absolute;
		inset: 0;
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: flex-end;
		gap: 0.35rem;
		padding: 0.8rem;
		background: linear-gradient(transparent 35%, rgb(0 0 0 / 0.85));
		color: var(--pale);
		font-family: var(--font-display);
		font-size: 2.4rem;
		line-height: 0.9;
		text-transform: uppercase;
	}
	.yr-story__headline {
		color: inherit;
		font-family: var(--font-display);
		font-size: clamp(3rem, 14vw, 5.5rem);
		line-height: 0.95;
		text-transform: uppercase;
		overflow-wrap: anywhere;
		text-wrap: balance;
	}
	.yr-story__headline--small {
		font-size: clamp(2.25rem, 10vw, 3.25rem);
	}
	.yr-story__line {
		font-size: 1.125rem;
		font-weight: 700;
		text-wrap: balance;
	}
	.yr-story__label {
		font-family: var(--font-mono);
		font-size: 0.7rem;
		font-weight: 700;
		letter-spacing: 0.16em;
		text-transform: uppercase;
	}
	.yr-story__body--tight {
		gap: 0.6rem;
	}
	/* Month by month: one row a month, its colour on the month's tab, the
	   artist's photo, and its minutes as a faint bar behind the row. */
	.yr-story__months {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		width: 100%;
		text-align: left;
	}
	.yr-story__month {
		position: relative;
		display: grid;
		grid-template-columns: 2.75rem 2rem minmax(0, 1fr) auto;
		align-items: center;
		gap: 0.6rem;
		padding: 0.15rem 0.6rem 0.15rem 0.2rem;
		overflow: hidden;
		border-radius: 0.4rem;
		background: rgb(0 0 0 / 0.45);
	}
	.yr-story__month > * {
		position: relative;
	}
	.yr-story__month-bar {
		position: absolute !important;
		inset: 0 auto 0 0;
		background: rgb(255 255 255 / 0.1);
	}
	.yr-story__month-name {
		padding: 0.1rem 0;
		border-radius: 0.3rem;
		background: var(--mc);
		color: var(--ink);
		font-family: var(--font-display);
		font-size: 1.05rem;
		letter-spacing: 0.04em;
		text-align: center;
	}
	.yr-story__month--top .truncate {
		color: var(--dn-action);
	}
	.yr-story__list {
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
		width: 100%;
		text-align: left;
	}
	.yr-story__list li {
		display: grid;
		grid-template-columns: 2rem auto minmax(0, 1fr);
		align-items: center;
		gap: 0.75rem;
	}
	.yr-story__thumb {
		display: block;
		width: 3.25rem;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: 3px;
		box-shadow: 0 0.3rem 0.8rem rgb(0 0 0 / 0.4);
	}
	.yr-story__thumb--month {
		width: 2rem;
		box-shadow: none;
	}
	.yr-story__list li:first-child .yr-story__thumb {
		width: 4.5rem;
	}
	.yr-story__thumb.rounded-full :global(*) {
		border-radius: 999px;
	}

	/* The summary: a paper ticket with an acid head, the year's lists in its
	   colours, the counts on coloured stubs and a tear-off foot. */
	.yr-story__ticket {
		width: 100%;
		display: flex;
		flex-direction: column;
		overflow: hidden;
		border-radius: 0.5rem;
		background: var(--pale);
		color: var(--ink);
		text-align: left;
		rotate: -0.8deg;
		box-shadow: 0 1rem 2.5rem rgb(0 0 0 / 0.55);
	}
	.yr-story__ticket-head {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		padding: 0.75rem;
		background: var(--dn-action);
	}
	.yr-story__mosaic {
		flex: none;
		display: grid;
		grid-template-columns: 1fr 1fr;
		width: 5.25rem;
		overflow: hidden;
		border: 3px solid var(--pale);
		border-radius: 3px;
		rotate: -3deg;
		box-shadow: 0 0.3rem 0.8rem rgb(0 0 0 / 0.3);
	}
	.yr-story__mosaic span {
		display: block;
		aspect-ratio: 1;
	}
	.yr-story__ticket-title {
		color: inherit;
		font-family: var(--font-display);
		font-size: 2.1rem;
		line-height: 0.9;
		text-transform: uppercase;
	}
	.yr-story__ticket-photo {
		flex: none;
		width: 3.25rem;
		aspect-ratio: 1;
		margin-left: auto;
		padding: 2px;
		border-radius: 999px;
		overflow: hidden;
		background: var(--pale);
	}
	.yr-story__ticket-photo :global(*) {
		border-radius: 999px;
	}
	.yr-story__ticket-lists {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.5rem;
		padding: 0.65rem 0.75rem 0;
	}
	.yr-story__ticket-list {
		min-width: 0;
		padding: 0.45rem 0.55rem;
		border-radius: 0.4rem;
		background: color-mix(in oklab, var(--sc) 30%, var(--pale));
	}
	.yr-story__chip {
		display: inline-block;
		margin-bottom: 0.35rem;
		padding: 0.15rem 0.5rem;
		border-radius: 0.25rem;
		background: var(--sc);
		font-family: var(--font-mono);
		font-size: 0.6rem;
		font-weight: 700;
		letter-spacing: 0.16em;
		text-transform: uppercase;
		rotate: -1.5deg;
	}
	.yr-story__ticket-list li {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 0.8rem;
		font-weight: 700;
		line-height: 1.45;
	}
	.yr-story__ticket-list li:first-child {
		font-size: 0.95rem;
		font-weight: 800;
	}
	.yr-story__ticket-stats {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: 0.35rem;
		padding: 0.5rem 0.75rem 0.6rem;
	}
	.yr-story__ticket-stats div {
		min-width: 0;
		padding: 0.35rem 0.45rem;
		border-radius: 0.35rem;
		background: var(--sc);
	}
	.yr-story__ticket-stats strong {
		display: block;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: var(--font-display);
		font-size: 1.4rem;
		font-weight: 400;
		line-height: 1;
	}
	.yr-story__ticket-stats span {
		font-family: var(--font-mono);
		font-size: 0.55rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		text-transform: uppercase;
	}
	.yr-story__ticket-foot {
		display: flex;
		align-items: center;
		gap: 0.6rem;
		padding: 0.45rem 0.75rem 0.6rem;
		border-top: 2px dashed color-mix(in oklab, var(--ink) 30%, transparent);
	}
	.yr-story__barcode {
		flex: 1;
		height: 1.6rem;
		background: repeating-linear-gradient(
			90deg,
			var(--ink) 0 2px,
			transparent 2px 4px,
			var(--ink) 4px 5px,
			transparent 5px 8px,
			var(--ink) 8px 11px,
			transparent 11px 13px
		);
	}
	.yr-story__foot {
		display: flex;
		justify-content: center;
		padding-top: 0.75rem;
	}
</style>
