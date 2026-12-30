<!--
	Slide body renderer for YearStory: intro record, Needle Drop playlist,
	honest album sleeves, summary ticket, month-by-month grid, and ranked lists.
-->
<script lang="ts">
	import { Play } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import PlaylistMosaic from '$lib/media/PlaylistMosaic.svelte';
	import BarcodeOrnament from '$lib/ui/BarcodeOrnament.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { fly } from '$lib/ui/motion';
	import ReceiptStrip, { type ReceiptCell } from '$lib/ui/ReceiptStrip.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import VinylRecord from '$lib/ui/VinylRecord.svelte';
	import VinylSleeve from '$lib/ui/VinylSleeve.svelte';
	import { STORY_NAME, type StoryArt, type StoryCard } from '../state/storyCards';
	import { count } from './yearFormat';

	interface Props {
		card: StoryCard;
		year: number;
		isTopArtist: boolean;
		needleDropReady: boolean;
		needleDropError: boolean;
		onPlayNeedleDrop: () => void;
	}

	let { card, year, isTopArtist, needleDropReady, needleDropError, onPlayNeedleDrop }: Props =
		$props();

	const ticketCells = $derived<ReceiptCell[]>(
		card.ticket?.stats.map((stat) => ({ figure: stat.value, label: stat.label })) ?? []
	);
	const plainList = $derived(Boolean(card.list && !card.list.some((row) => row.art)));
</script>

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
					<h2 class="yr-story__ticket-title">{STORY_NAME} {year}</h2>
					<p class="yr-story__label">DroppedNeedle</p>
					{#if ticket.soFar}
						<p class="yr-story__label whitespace-nowrap">So far</p>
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
						<div class="yr-story__ticket-list" style:--sc="var(--color-cover-{list.tone})">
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
			<div
				class="yr-story__ticket-stats"
				class:yr-story__ticket-stats--four={ticketCells.length === 4}
			>
				<ReceiptStrip flat cells={ticketCells} label="Your year in numbers" />
			</div>
			<div class="yr-story__ticket-foot" aria-hidden="true">
				<BarcodeOrnament keepOnPhone class="yr-story__barcode" />
				<span class="yr-story__label">No. {year}</span>
			</div>
		</Card>
	{:else}
		<h2
			class={[
				'yr-story__headline',
				(card.art || card.list || card.months || card.playlist) && 'yr-story__headline--small'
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
					disabled={!needleDropReady}
					onclick={onPlayNeedleDrop}
				>
					Play
				</Button>
				{#if needleDropError}
					<p class="yr-story__error" role="status">Could not load this playlist right now.</p>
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
							<span class={['yr-story__thumb', row.art.round && 'yr-story__thumb--round']}>
								{@render picture(row.art)}
							</span>
						{/if}
						<span class="min-w-0">
							<span class="block truncate font-bold">{row.name}</span>
							<span class="block truncate font-mono text-xs tracking-wider uppercase tabular-nums">
								{row.sub}
							</span>
						</span>
					</li>
				{/each}
			</ol>
		{/if}
	{/if}
</div>

<style>
	/* Four stats balance into a 2x2 grid instead of 3 + 1 orphan. */
	.yr-story__ticket-stats--four :global(.dn-rstrip.is-flat .dn-rstrip__cells) {
		grid-template-columns: repeat(2, minmax(0, 1fr));
	}
	.yr-story__ticket-stats--four
		:global(.dn-rstrip.is-flat .dn-rstrip__cell:nth-child(3n + 1)::before) {
		content: '';
	}
	.yr-story__ticket-stats--four
		:global(.dn-rstrip.is-flat .dn-rstrip__cell:nth-child(odd)::before) {
		content: none;
	}
</style>
