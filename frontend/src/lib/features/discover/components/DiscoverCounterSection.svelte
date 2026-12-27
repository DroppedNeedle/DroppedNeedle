<!--
	The weekly set counter on Discover: the current pick card and its blank,
	loading, empty, and all-answered states, the after-No slip, the week bin,
	the listening post, the receipt, and the Why card modal.
-->
<script lang="ts">
	import { Compass } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { fly } from '$lib/ui/motion';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import type { StateLook } from '$lib/ui/StatusChip.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import WeekShelf from '$lib/ui/WeekShelf.svelte';
	import {
		albumOf,
		reasonOf,
		type DiscoverCounter
	} from '$lib/features/discover/state/discoverCounter.svelte';
	import { lookOf, type DeckEntry } from '$lib/features/discover/state/weekDeck.svelte';
	import { dayDate, longDayDate } from '$lib/features/discover/state/weekWords';
	import AfterNoSlip from './AfterNoSlip.svelte';
	import Counter from './Counter.svelte';
	import ListeningPost from './ListeningPost.svelte';
	import PickActionBar from './PickActionBar.svelte';
	import PickCard from './PickCard.svelte';
	import PickCardSkeleton from './PickCardSkeleton.svelte';
	import SectionStateLine from './SectionStateLine.svelte';
	import StatedArtists from './StatedArtists.svelte';
	import WeekBin from './WeekBin.svelte';
	import WeekReceipt from './WeekReceipt.svelte';
	import WhyCard from './WhyCard.svelte';

	interface Props {
		counter: DiscoverCounter;
	}

	let { counter }: Props = $props();

	let whyOpen = $state(false);

	const pad = (n: number) => String(n).padStart(2, '0');
	const TAPES = {
		your_artists: 'New to you',
		fact: 'New to you',
		source: 'ListenBrainz pick',
		sound: 'Found by sound'
	} as const;

	const tastes = $derived(counter.set?.tastes ?? []);
	const linked = $derived(counter.set?.counts.linked ?? true);

	function tapesOf(entry: DeckEntry): [string, string?] {
		const first = linked ? TAPES[reasonOf(entry).kind] : 'Picked from your shelves';
		if (entry.kind === 'extra') return [first, 'Extra'];
		const further = entry.pick.taste_no === null || entry.pick.taste_no === undefined;
		return further ? [first, 'Further out'] : [first];
	}

	function kickerOf(entry: DeckEntry): string {
		if (entry.kind === 'extra') return `Extra ${entry.n}`;
		const taste =
			entry.pick.taste_no !== null && entry.pick.taste_no !== undefined
				? tastes[entry.pick.taste_no]
				: undefined;
		return taste
			? `No. ${pad(entry.pick.pick_no)} - ${taste.name}`
			: `No. ${pad(entry.pick.pick_no)}`;
	}

	function pagerOf(entry: DeckEntry) {
		if (entry.kind === 'extra') return { text: `Extra ${entry.n}`, spoken: `Extra ${entry.n}` };
		const total = counter.set?.picks.length ?? 0;
		return {
			text: `${entry.pick.pick_no} / ${total}`,
			spoken: `Pick ${entry.pick.pick_no} of ${total}`
		};
	}

	function recordLabel(entry: DeckEntry): string {
		const week = `WK ${counter.set?.week_number ?? ''}`;
		return entry.kind === 'pick'
			? `${week} / NO ${entry.pick.pick_no}`
			: `${week} / EXTRA ${entry.n}`;
	}

	const whyPlace = $derived(
		counter.current
			? counter.current.kind === 'extra'
				? `Extra ${counter.current.n}`
				: `No. ${pad(counter.current.pick.pick_no)} - week ${counter.set?.week_number ?? ''}`
			: ''
	);

	const binLabel = $derived.by(() => {
		if (counter.status === 'being_set_out') return 'Being set out';
		if (!counter.set) return '';
		if (counter.status === 'kept_last_week')
			return `Week ${counter.set.week_number} - kept until week ${counter.set.week_number + 1} is out`;
		return `Week ${counter.set.week_number} - holds still until ${dayDate(counter.set.next_set_at)}`;
	});

	// the week laid out once every pick and extra is answered
	const shelf = $derived(
		(counter.set?.picks ?? []).map((pick) => {
			const key = pick.album.musicbrainz_id ?? `pick-${pick.pick_no}`;
			return {
				key,
				title: pick.album.title,
				mbid: pick.album.musicbrainz_id ?? '',
				state: counter.looks.get(key)
			};
		})
	);
	const tally = $derived.by(() => {
		const count = (look: StateLook) => shelf.filter((item) => item.state === look).length;
		const extras = counter.deck.entries.filter((entry) => entry.kind === 'extra').length;
		return (
			[
				[count('kept'), 'kept'],
				[count('later'), 'later'],
				[count('known'), 'known'],
				[count('passed'), 'passed'],
				[extras, extras === 1 ? 'extra' : 'extras']
			] as const
		)
			.filter(([n]) => n > 0)
			.map(([n, word]) => `${n} ${word}`)
			.join(' - ');
	});
</script>

{#if counter.weekQuery.error && !counter.week}
	<ServiceErrorState
		error={counter.weekQuery.error}
		what="this week's set"
		onretry={() => counter.weekQuery.refetch()}
	/>
{:else}
	<Counter label="This week's set">
		{#snippet pick()}
			{@render pickPlace()}
			{#if counter.current && !counter.done}
				<PickActionBar
					look="bar"
					keeping={counter.keeping}
					off={counter.answersOff}
					onkeep={() => void counter.handleKeep()}
					onlater={() => void counter.handleLater()}
					onno={counter.handleNo}
				/>
			{/if}
		{/snippet}
		{#snippet slip()}
			<AfterNoSlip />
		{/snippet}
		{#snippet bin()}
			<div bind:this={counter.binEl} class="dn-discover__bin">
				<WeekBin
					set={counter.set}
					looks={counter.looks}
					current={counter.current?.kind === 'pick' ? counter.current.key : null}
					playing={counter.playingKey}
					answered={counter.deck.answered}
					label={binLabel}
					found={counter.status === 'being_set_out' ? (counter.week?.found_so_far ?? 0) : null}
					arriving={counter.arriving}
					onselect={(key) => counter.go(() => counter.deck.jumpTo(key))}
				/>
			</div>
		{/snippet}
		{#snippet post()}
			<ListeningPost
				weekPlaying={counter.weekPlaying}
				weekPosition={counter.weekPosition}
				weekOff={counter.weekOff}
				onweek={counter.playTheWeek}
			/>
		{/snippet}
		{#snippet receipt()}
			<WeekReceipt set={counter.set} printing={counter.arriving} />
		{/snippet}
	</Counter>
{/if}

{#snippet blankCard(tape: string, said: string, line: string, found: number)}
	<Card variant="torn" padding="none" class="dn-discover__blank">
		<div class="dn-discover__blank-ink" aria-live="polite">
			<Tape>{tape}</Tape>
			<h2 class="dn-discover__blank-title">Setting out your week</h2>
			<div class="dn-discover__eight" role="img" aria-label="{found} of 8 found">
				{#each Array.from({ length: 8 }, (_, i) => i) as i (i)}
					<i class:is-found={i < found} class:is-next={found === i}></i>
				{/each}
			</div>
			<p>
				{#if said}<strong>{said}</strong>{/if}
				{line}
			</p>
		</div>
	</Card>
{/snippet}

{#snippet startHere()}
	<Card variant="torn" padding="none" class="dn-discover__blank">
		<div class="dn-discover__blank-ink">
			<Tape>Start here</Tape>
			<h2 class="dn-discover__blank-title">Name a few artists you love</h2>
			<p class="dn-discover__start-line">
				Nothing here yet. Play, heart or follow a few artists, or name three you love.
			</p>
			<StatedArtists first />
		</div>
	</Card>
{/snippet}

{#snippet pickPlace()}
	<div class="dn-discover__pick">
		{#if !counter.week}
			<PickCardSkeleton label="Loading this week's set" />
		{:else if counter.holdPicker}
			{@render startHere()}
		{:else if counter.status === 'being_set_out'}
			{@const found = counter.week.found_so_far ?? 0}
			{@render blankCard(
				'Being set out',
				`${found} of 8 found.`,
				'Nothing to do. They will be here when it is done.',
				found
			)}
		{:else if counter.status === 'reading_history'}
			{@render blankCard('Being set out', '', 'Reading your history.', 0)}
		{:else if !counter.set || counter.set.picks.length === 0}
			<Card variant="torn" padding="none" class="dn-discover__blank">
				<div class="dn-discover__blank-ink">
					<Compass class="size-10" strokeWidth={1.5} aria-hidden="true" />
					<SectionStateLine status={{ state: 'empty' }} />
				</div>
			</Card>
		{:else if counter.done}
			<Card variant="torn" padding="none" class="dn-discover__blank">
				<div class="dn-discover__blank-ink">
					<Tape>Week {counter.set.week_number} - all answered</Tape>
					<h2 class="dn-discover__blank-title">That is everything this week</h2>
					<p>
						Week {counter.set.week_number + 1} is set out {longDayDate(counter.set.next_set_at)}.
					</p>
					<WeekShelf
						items={shelf}
						label="Week {counter.set.week_number}"
						look="paper"
						class="dn-discover__shelf"
					>
						{#snippet cover(item)}
							<AlbumImage
								mbid={item.mbid}
								alt=""
								size="sm"
								rounded="none"
								className="size-full object-cover"
							/>
						{/snippet}
					</WeekShelf>
					{#if tally}<p class="dn-discover__tally">{tally}</p>{/if}
				</div>
			</Card>
		{:else if counter.current}
			{@const entry = counter.current}
			{#key entry.key}
				<div class="dn-discover__card" in:fly={{ x: 120, duration: 360 }} out:fly={counter.exit}>
					<PickCard
						album={albumOf(entry)}
						reason={reasonOf(entry)}
						tapes={tapesOf(entry)}
						kicker={kickerOf(entry)}
						pager={pagerOf(entry)}
						look={counter.landing?.key === entry.key
							? counter.landing.look
							: lookOf(counter.deck.stateOf(entry))}
						fresh={counter.landing?.key === entry.key}
						note={linked
							? undefined
							: counter.lbConnected
								? 'Made from your shelves alone. Import your ListenBrainz history to add what you play elsewhere.'
								: 'Made from your shelves alone. Link ListenBrainz to add what you play elsewhere.'}
						recordLabel={recordLabel(entry)}
						sampling={counter.samplingActive}
						hasPrevious={counter.deck.index > 0}
						hasNext={counter.deck.index < counter.deck.entries.length - 1 || counter.deck.extraLeft}
						keeping={counter.keeping}
						answersOff={counter.answersOff}
						onprevious={() => counter.go(() => counter.deck.previous())}
						onnext={() => counter.go(() => counter.deck.next())}
						onsample={counter.toggleSample}
						onopened={() => counter.current && counter.report(counter.current, 'opened')}
						onwhy={() => (whyOpen = true)}
						onkeep={() => void counter.handleKeep()}
						onlater={() => void counter.handleLater()}
						onno={counter.handleNo}
					/>
				</div>
			{/key}
		{:else}
			<PickCardSkeleton label="Loading more picks" />
		{/if}
	</div>
{/snippet}

<WhyCard
	bind:open={whyOpen}
	mbid={counter.current ? (albumOf(counter.current).musicbrainz_id ?? null) : null}
	place={whyPlace}
/>

<style>
	/* the card coming on and the one leaving share the pick's place */
	.dn-discover__pick {
		display: grid;
		height: 100%;
	}
	/* on a phone the answer bar follows the card in the same slot */
	@media (max-width: 639px) {
		.dn-discover__pick {
			height: auto;
		}
	}
	.dn-discover__pick > :global(*) {
		grid-area: 1 / 1;
		min-width: 0;
	}
	.dn-discover__card {
		height: 100%;
	}

	.dn-discover__pick :global(.dn-discover__blank) {
		min-height: 34.5rem;
	}
	.dn-discover__blank-ink {
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: 0.875rem;
		height: 100%;
		padding: 3rem 2rem 2rem;
		text-align: center;
		color: var(--dn-paper-content);
	}
	.dn-discover__blank-ink p {
		max-width: 30rem;
		margin: 0;
		font-size: 1.0625rem;
		color: var(--dn-muted);
	}
	/* the card's paragraphs grow by default; this one leaves the picker under it */
	.dn-discover__blank-ink .dn-discover__start-line {
		flex-grow: 0;
	}
	.dn-discover__blank-title {
		margin: 0;
		font-family: var(--font-display);
		font-size: 3.375rem;
		font-weight: 400;
		line-height: 0.95;
		text-transform: uppercase;
		font-synthesis: none;
	}
	.dn-discover__eight {
		display: flex;
		gap: 0.375rem;
		margin: 0.375rem 0;
	}
	.dn-discover__eight i {
		width: 2.75rem;
		height: 2.75rem;
		border: 2px dashed color-mix(in oklab, var(--dn-paper-content) 40%, transparent);
		border-radius: 3px;
	}
	.dn-discover__eight i.is-found {
		border: 0;
		background: var(--dn-paper-content);
	}
	.dn-discover__eight i.is-next {
		border-style: solid;
		animation: dn-discover-pulse 1.4s ease-in-out infinite;
	}
	@keyframes dn-discover-pulse {
		50% {
			opacity: 0.35;
		}
	}
	.dn-discover__blank-ink :global(.dn-discover__shelf) {
		width: 100%;
		margin-top: 0.5rem;
	}
	.dn-discover__blank-ink .dn-discover__tally {
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
		letter-spacing: 0.12em;
		text-transform: uppercase;
	}
</style>
