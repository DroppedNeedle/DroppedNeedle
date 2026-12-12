<!--
	A Jam: who is in it, the person's own songs that wait for the host, and
	the list, which follows the host's player. Only a song they asked for
	themselves can be taken back, and not once it plays.
-->
<script lang="ts">
	import { X } from 'lucide-svelte';
	import QueueRows from '$lib/features/player/components/QueueRows.svelte';
	import { muxEventStream } from '$lib/queries/events/MuxEventStream';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { slide } from '$lib/ui/motion';
	import { serverNow } from '$lib/utils/serverClock';
	import { askPast, createJamMutation, removeJamSongs } from '../queries/jam.svelte';
	import type { Jam, JamSong } from '../state/copy';
	import { hostOf, itemOf, meIn, whoAsked } from '../state/jamItems';
	import { placeOf, QUIET_MS, statusOf } from '../state/line';
	import JamHead from './JamHead.svelte';
	import JamPeople from './JamPeople.svelte';

	interface Props {
		jam: Jam;
		onclose: () => void;
	}

	let { jam, onclose }: Props = $props();

	let people = $state(false);

	const byId = $derived(new Map(jam.songs.map((song) => [song.id, song])));
	// A song that lost its file has a place and no details, so it has no row.
	const songs = $derived(jam.queue.flatMap((id) => byId.get(id) ?? []));
	const current = $derived(songs.findIndex((song) => song.id === jam.playing.song_id));
	const next = $derived(songs.length - current - 1);

	const me = $derived(meIn(jam));
	const asked = (song: JamSong) => !!me && song.added_by === me.id;
	const mine = $derived(jam.songs.filter(asked));
	const waiting = $derived(mine.filter((song) => jam.waiting.includes(song.id)));

	let now = $state(serverNow());
	let lost = $state(false);
	$effect(() => {
		const tick = setInterval(() => {
			const { lostAt } = muxEventStream;
			now = serverNow();
			lost = lostAt !== null && Date.now() - lostAt >= QUIET_MS;
			// A host's word comes as a song starts, so by now there should be another. While nothing
			// comes at all, the answer tells when the server is back.
			if (lost || place.over >= QUIET_MS) askPast(jam.playing);
		}, 1000);
		return () => clearInterval(tick);
	});
	const place = $derived(
		placeOf(jam.playing, byId.get(jam.playing.song_id)?.track.duration_seconds, now)
	);

	const remove = createJamMutation(removeJamSongs, "Couldn't take it out");
</script>

{#snippet upNext()}
	<p class="caps h-11 px-2">Up next<span>{next}</span></p>
	{#if mine.length === 0}
		<p class="px-2 pb-2 text-sm text-muted">Add songs from any song or album menu.</p>
	{/if}
{/snippet}

<JamHead {jam} status={statusOf(jam, place, lost)} onpeople={() => (people = true)} {onclose} />

{#if waiting.length}
	<section
		class="border-t border-line bg-base-300"
		aria-label="{waiting.length} {waiting.length === 1 ? 'song' : 'songs'} waiting"
		transition:slide|local={{ duration: 180 }}
	>
		<h3 class="caps min-h-9 px-4">Waiting for {hostOf(jam)}<span>{waiting.length}</span></h3>
		<ul class="mb-1.5 max-h-33 overflow-y-auto max-md:max-h-36">
			{#each waiting as song (song.id)}
				<li
					class="flex h-11 items-center gap-1 pr-2 pl-4 max-md:h-12"
					transition:slide|local={{ duration: 180 }}
				>
					<div class="min-w-0 flex-1">
						<p class="truncate text-sm leading-5 font-semibold">{song.track.title}</p>
						<p class="truncate text-xs text-muted">{song.track.artist_name}</p>
					</div>
					<IconButton
						size="sm"
						icon={X}
						label="Take {song.track.title} back"
						class="max-md:size-11"
						onclick={() => remove.mutate([song.id])}
					/>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<div class="flex min-h-0 flex-1 flex-col border-t border-line">
	{#if songs.length}
		<QueueRows
			items={songs.map(itemOf)}
			{current}
			playing={place.playing && place.over === 0 && !lost}
			label={jam.name}
			keyOf={(at) => songs[at].id}
			note={(at) => whoAsked(jam, songs[at])}
			removable={(at) => at > current && asked(songs[at])}
			onremove={(at) => remove.mutate([songs[at].id])}
			removeLabel={(at) => `Remove ${songs[at].track.title}`}
			next={upNext}
			nextHeight={mine.length === 0 ? 72 : 44}
			above={1}
		/>
	{:else}
		<p class="m-auto max-w-64 p-6 text-center text-sm text-muted">
			No songs yet. Use Add to Jam in any song's menu.
		</p>
	{/if}
</div>

<JamPeople bind:open={people} people={jam.people} />

<style>
	.caps {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.2em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.caps span {
		letter-spacing: 0;
		font-variant-numeric: tabular-nums;
		color: var(--color-base-content);
	}
</style>
