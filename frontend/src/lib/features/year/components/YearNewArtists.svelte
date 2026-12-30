<!--
	The artists first played this year: how many, up to eight of them by
	plays, and the first one met. Rows with a library artist id link the whole
	row to the artist page; rows without an id stay calmly non-interactive.
-->
<script lang="ts">
	import type { YearReview } from '$lib/features/year/queries/year.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import { artistHref } from '$lib/utils/entityRoutes';
	import { count, day, plays } from './yearFormat';

	interface Props {
		year: number;
		found: NonNullable<YearReview['new_artists']>;
	}

	let { year, found }: Props = $props();
</script>

<section aria-label="New to you" class="yr-new">
	<SectionHead title="New to you" />
	<div class="yr-new__count">
		<span class="yr-new__figure">{count(found.count)}</span>
		<span class="yr-new__lines">
			<span>{found.count === 1 ? 'Artist' : 'Artists'} first played in {year}</span>
			{#if found.first}
				<span>First: {found.first.artist.name}, {day(found.first.date)}</span>
			{/if}
		</span>
	</div>
	{#if found.artists.length > 0}
		<ul class="yr-new__list">
			{#each found.artists.slice(0, 8) as artist (artist.id ?? artist.name)}
				<li class="yr-new__row">
					{#if artist.id}
						<a href={artistHref(artist.id)} class="yr-new__link">
							<span class="yr-new__face">
								<ArtistImage
									mbid={artist.mbid ?? ''}
									localId={artist.id}
									artMissing={artist.art_missing || (!artist.id && !artist.mbid)}
									alt=""
									size="full"
									requestSize={250}
									className="h-full w-full"
								/>
							</span>
							<span class="yr-new__words">
								<span class="yr-new__name">{artist.name}</span>
								<span class="yr-new__plays">{plays(artist.plays)}</span>
							</span>
						</a>
					{:else}
						<div class="yr-new__static">
							<span class="yr-new__face">
								<ArtistImage
									mbid={artist.mbid ?? ''}
									localId={artist.id}
									artMissing={artist.art_missing || (!artist.id && !artist.mbid)}
									alt=""
									size="full"
									requestSize={250}
									className="h-full w-full"
								/>
							</span>
							<span class="yr-new__words">
								<span class="yr-new__name">{artist.name}</span>
								<span class="yr-new__plays">{plays(artist.plays)}</span>
							</span>
						</div>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
</section>

<style>
	.yr-new {
		display: flex;
		flex-direction: column;
		gap: 1.25rem;
		min-width: 0;
	}
	.yr-new__count {
		display: flex;
		align-items: center;
		gap: 1.25rem;
	}
	.yr-new__figure {
		font-family: var(--font-display);
		font-size: 6rem;
		line-height: 0.9;
		color: var(--dn-title);
		font-synthesis: none;
		font-variant-numeric: tabular-nums;
	}
	.yr-new__lines {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
	}

	.yr-new__list {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.375rem 0.5rem;
		list-style: none;
	}
	.yr-new__row {
		min-width: 0;
	}
	.yr-new__link,
	.yr-new__static {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-width: 0;
		min-height: 3.5rem;
		padding: 0.375rem 0.5rem;
		border-radius: var(--radius-field);
	}
	.yr-new__link {
		transition: background-color 150ms;
	}
	.yr-new__link:hover {
		background-color: var(--color-neutral);
	}
	.yr-new__link:hover .yr-new__name {
		color: var(--dn-title);
	}
	.yr-new__link:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	.yr-new__face {
		position: relative;
		flex: none;
		width: 3rem;
		height: 3rem;
		overflow: hidden;
		border-radius: 9999px;
	}
	.yr-new__words {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}
	.yr-new__name {
		overflow: hidden;
		font-weight: 600;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.yr-new__plays {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.12em;
		color: var(--dn-muted);
		font-variant-numeric: tabular-nums;
	}

	@media (max-width: 639px) {
		.yr-new__figure {
			font-size: 4.5rem;
		}
		.yr-new__lines {
			font-size: 0.75rem;
		}
	}

	@media (max-width: 359px) {
		.yr-new__list {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
