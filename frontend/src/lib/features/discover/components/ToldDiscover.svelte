<!--
	Everything the person told Discover that is in effect, on the large
	index card, grouped by kind under ruled heads with a count: artists
	you love (with the field to name more), not this artist,
	more from this, less from this, that was a phase, not now, know it
	already, no. A statement about a whole taste group is one row under the
	group's name, listing its artists, and its Undo takes back all of it.
	Each row says how long it lasts and since when, with Undo. A long group
	shows its newest ten until asked for all. Under them, "Not this source"
	has a switch for each source a person may turn off. Later albums have
	their own page, linked at the foot.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import {
		createNotThisSourceMutation,
		createUndoDiscoverFeedbackMutation,
		createUndoTuningMutation
	} from '$lib/features/discover/queries/DiscoverV3Mutations.svelte';
	import {
		getDiscoverFeedbackV3Query,
		getTuningsQuery
	} from '$lib/features/discover/queries/DiscoverV3Queries.svelte';
	import type {
		DiscoverFeedbackEntry,
		FeedbackKind
	} from '$lib/features/discover/queries/feedback';
	import { dayMonth, dayMonthYear } from '$lib/features/discover/state/weekWords';
	import {
		ARTIST_TUNINGS,
		SOURCE_SWITCHES,
		TUNING_WORDS,
		tuningLines,
		undoLabel
	} from '$lib/features/discover/state/tuningWords';
	import { getStatedArtistsQuery } from '$lib/features/discover/queries/statedArtists.svelte';
	import StatedArtists from '$lib/features/discover/components/StatedArtists.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { getLaterPileQuery } from '$lib/features/discover/queries/later.svelte';

	const toldQuery = getDiscoverFeedbackV3Query(() => true);
	const tuningsQuery = getTuningsQuery(() => true);
	const statedQuery = getStatedArtistsQuery();
	const laterQuery = getLaterPileQuery();
	const laterCount = $derived(laterQuery.data?.total ?? laterQuery.data?.items.length ?? 0);
	const undo = createUndoDiscoverFeedbackMutation();
	const undoTuning = createUndoTuningMutation();
	const sourceSwitch = createNotThisSourceMutation();

	/** When each source was turned off, unix seconds, by source. */
	const offSince = $derived(
		new Map(
			(tuningsQuery.data?.items ?? [])
				.filter((tuning) => tuning.kind === 'not_this_source')
				.map((tuning) => [tuning.target, tuning.created_at])
		)
	);

	/** A group longer than this shows its newest until asked for all. */
	const SHOWN = 10;
	let showAll = $state<Record<string, boolean>>({});

	// Every read answered, and none holds anything.
	const nothing = $derived(
		toldQuery.data?.items.length === 0 &&
			tuningsQuery.data?.items.length === 0 &&
			statedQuery.data?.items.length === 0
	);

	const GROUPS: { kind: FeedbackKind; head: string }[] = [
		{ kind: 'not_artist', head: 'Not this artist' },
		{ kind: 'not_now', head: 'Not now' },
		{ kind: 'know_it', head: 'Know it already' },
		{ kind: 'no', head: 'No' }
	];

	const sec = (seconds: number) => seconds * 1000;

	/** How long an answer lasts: a lapsing "No" is a hide carried from before. */
	function lasts(told: DiscoverFeedbackEntry): string {
		if (!told.expires_at) return 'Until you undo it';
		return told.kind === 'not_now'
			? `Back after ${dayMonth(sec(told.expires_at))}`
			: `Ends ${dayMonthYear(sec(told.expires_at))}`;
	}

	const shown = <T,>(key: string, rows: T[]) => (showAll[key] ? rows : rows.slice(0, SHOWN));
</script>

{#snippet groupHead(head: string, count: number)}
	<h3 class="dn-told__head"><span>{head}</span><span>{count}</span></h3>
{/snippet}

{#snippet more(key: string, count: number)}
	{#if count > SHOWN && !showAll[key]}
		<Button variant="caps" size="xs" onclick={() => (showAll = { ...showAll, [key]: true })}>
			Show all
		</Button>
	{/if}
{/snippet}

{#snippet row(
	picture: { mbid: string; name: string; round: boolean },
	name: string,
	sub: string,
	until: string,
	since: number,
	label: string,
	onundo: () => Promise<unknown>
)}
	<li class="dn-told__row">
		{#if picture.round}
			<ArtistImage
				mbid={picture.mbid}
				alt={picture.name}
				size="sm"
				rounded="full"
				className="shrink-0"
			/>
		{:else}
			<AlbumImage mbid={picture.mbid} alt={picture.name} size="sm" className="shrink-0" />
		{/if}
		<div class="dn-told__what">
			<p class="dn-told__name">{name}</p>
			{#if sub}<p class="dn-told__sub">{sub}</p>{/if}
		</div>
		<p class="dn-told__when">
			<span>{until}</span>
			<span>Since {dayMonth(sec(since))}</span>
		</p>
		<AsyncButton variant="paper" size="sm" aria-label={label} onclick={onundo}>Undo</AsyncButton>
	</li>
{/snippet}

<Card variant="index" size="lg" class="dn-told">
	<section>
		{@render groupHead('Artists you love', statedQuery.data?.items.length ?? 0)}
		<div class="dn-told__stated">
			<StatedArtists />
		</div>
	</section>
	{#if nothing}
		<p class="dn-told__nothing">
			Nothing told to Discover yet. Your weekly pick answers and artist tunings show up here.
		</p>
	{/if}
	<QueryBoundary query={toldQuery} what="what you told Discover">
		{#snippet children(data)}
			{#each GROUPS.slice(0, 1) as group (group.kind)}
				{@render feedbackGroup(group, data.items)}
			{/each}
		{/snippet}
	</QueryBoundary>
	<QueryBoundary query={tuningsQuery} what="how you tuned Discover">
		{#snippet children(data)}
			{@const lines = tuningLines(data.items)}
			{#each ARTIST_TUNINGS as kind (kind)}
				{@const rows = lines.filter((line) => line.kind === kind)}
				{#if rows.length}
					<section>
						{@render groupHead(TUNING_WORDS[kind].head, rows.length)}
						<ul>
							{#each shown(kind, rows) as line (line.key)}
								{@render row(
									{ mbid: line.target, name: line.name, round: true },
									line.name,
									line.artists.join(', '),
									'Until you undo it',
									line.created_at,
									undoLabel(kind, line.name),
									() =>
										undoTuning
											.mutateAsync({ kind, target: line.target, group: line.group })
											.catch(() => undefined)
								)}
							{/each}
						</ul>
						{@render more(kind, rows.length)}
					</section>
				{/if}
			{/each}
		{/snippet}
	</QueryBoundary>
	{#if toldQuery.data}
		{#each GROUPS.slice(1) as group (group.kind)}
			{@render feedbackGroup(group, toldQuery.data.items)}
		{/each}
	{/if}

	{#if tuningsQuery.data}
		<section>
			<h3 class="dn-told__head"><span>Not this source</span></h3>
			<p class="dn-told__lede">Turn one off and picks only it found stop, from your next set.</p>
			<ul>
				{#each SOURCE_SWITCHES as one (one.source)}
					{@const since = offSince.get(one.source)}
					<li class="dn-told__source">
						<div class="dn-told__what">
							<p class="dn-told__name">{one.name}</p>
							<p class="dn-told__about">{one.about}</p>
						</div>
						<p class="dn-told__when">
							<span>{since ? `Off since ${dayMonth(sec(since))}` : 'On'}</span>
						</p>
						<ToggleRow
							bare
							label={one.name}
							disabled={sourceSwitch.isPending}
							bind:checked={
								() => since === undefined,
								(on) =>
									void sourceSwitch.mutateAsync({ source: one.source, on }).catch(() => undefined)
							}
						/>
					</li>
				{/each}
			</ul>
			<p class="dn-told__lede">Picks from people who play your artists always stay on.</p>
		</section>
	{/if}

	<p class="dn-told__foot">
		Albums you put on Later are on their own page.
		<Button variant="paper" size="xs" href={withBasePath('/discover/later')}>
			Later ({laterCount})
		</Button>
	</p>
</Card>

{#snippet feedbackGroup(
	group: { kind: FeedbackKind; head: string },
	items: DiscoverFeedbackEntry[]
)}
	{@const rows = items.filter((told) => told.kind === group.kind)}
	{#if rows.length}
		<section>
			{@render groupHead(group.head, rows.length)}
			<ul>
				{#each shown(group.kind, rows) as told (`${told.target}:${told.target_mbid}`)}
					{@const artist = told.target === 'artist'}
					{@const name = (artist ? told.artist_name : told.release_name) || told.target_mbid}
					{@render row(
						{ mbid: told.target_mbid, name, round: artist },
						name,
						artist ? '' : told.artist_name,
						lasts(told),
						told.created_at,
						`Undo for ${name}`,
						() =>
							undo
								.mutateAsync({ target: told.target, mbid: told.target_mbid })
								.catch(() => undefined)
					)}
				{/each}
			</ul>
			{@render more(group.kind, rows.length)}
		</section>
	{/if}
{/snippet}

<style>
	.dn-told__stated {
		padding: 0.75rem 0 0.25rem;
	}
	.dn-told__nothing {
		padding: 1.5rem 0;
		text-align: center;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
	.dn-told__head {
		display: flex;
		justify-content: space-between;
		margin: 1.25rem 0 0;
		padding-bottom: 0.375rem;
		border-bottom: 1.5px solid currentColor;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.16em;
		text-transform: uppercase;
	}
	section:first-of-type .dn-told__head {
		margin-top: 0;
	}
	.dn-told__row {
		display: grid;
		grid-template-columns: auto minmax(0, 1fr) auto auto;
		align-items: center;
		gap: 0.75rem;
		padding: 0.5rem 0;
		border-bottom: 1px solid var(--dn-paper-border);
	}
	.dn-told__what {
		min-width: 0;
	}
	.dn-told__name {
		margin: 0;
		overflow: hidden;
		font-size: 0.875rem;
		font-weight: 700;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-told__sub {
		margin: 0;
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--dn-muted);
	}
	.dn-told__source {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto auto;
		align-items: center;
		gap: 0.75rem;
		padding: 0.625rem 0;
		border-bottom: 1px solid var(--dn-paper-border);
	}
	.dn-told__about {
		margin: 0.125rem 0 0;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	.dn-told__lede {
		margin: 0.5rem 0 0;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	.dn-told__when {
		display: flex;
		flex-direction: column;
		align-items: flex-end;
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.65625rem;
		font-weight: 600;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		white-space: nowrap;
	}
	.dn-told__when span + span {
		color: var(--dn-muted);
	}
	.dn-told__foot {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.25rem 0.75rem;
		margin: 1.25rem 0 0;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	@media (max-width: 639px) {
		.dn-told__row {
			grid-template-columns: auto minmax(0, 1fr) auto;
		}
		.dn-told__when {
			grid-column: 2;
			grid-row: 2;
			align-items: flex-start;
		}
		.dn-told__source {
			grid-template-columns: minmax(0, 1fr) auto;
		}
		.dn-told__source .dn-told__when {
			grid-column: 1;
		}
	}
</style>
