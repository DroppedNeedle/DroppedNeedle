<!--
	A Jam: who is in it, the songs that wait for the host, and the list, which
	follows the host's player. The host picks, moves, lets in and takes out
	any song. Everyone else takes back only what they asked for themselves,
	and not once it plays, and can play it along on their own device. `onclose`
	draws a close button, for a drawer that has none of its own.
-->
<script lang="ts">
	import { Check, Trash2, X } from 'lucide-svelte';
	import QueueRows from '$lib/features/player/components/QueueRows.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { muxEventStream } from '$lib/queries/events/MuxEventStream';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { slide } from '$lib/ui/motion';
	import { serverNow } from '$lib/utils/serverClock';
	import {
		askPast,
		createJamMutation,
		meIn,
		placeJamSongs,
		removeJamSongs
	} from '../queries/jam.svelte';
	import { listOf, type Jam, type JamSong } from '../state/copy';
	import { jamHost } from '../state/jamHost.svelte';
	import { hostOf, itemOf, whoAsked, type SongAsker } from '../state/jamItems';
	import { jamListen } from '../state/jamListen.svelte';
	import { fromApp, noAnswer, placeOf, QUIET_MS, statusOf } from '../state/line';
	import JamHead from './JamHead.svelte';
	import JamSteer from './JamSteer.svelte';
	// This panel again, as the player's own drawer shows it while they listen.
	import JamTab from './JamTab.svelte';

	interface Props {
		jam: Jam;
		onclose?: () => void;
	}

	let { jam, onclose }: Props = $props();

	const me = $derived(meIn(jam));
	const hosting = $derived(!!me?.host);
	// This page plays it, so its own player says where the Jam is.
	const here = $derived(hosting && jamHost.here);

	const shift = createJamMutation(
		({ song, after }: { song: number; after: number }) => placeJamSongs([song], after),
		"Couldn't move it"
	);
	// A row stays where it was dropped until the server has answered every move. Any change after
	// that is newer.
	let dropped = $state.raw<{ from: number[]; order: number[] } | null>(null);
	const stays = $derived(shift.isPending || dropped?.from === jam.queue);
	const songs = $derived(listOf(dropped && stays ? { ...jam, queue: dropped.order } : jam));
	const playing = $derived((here ? jamHost.song : null) ?? jam.playing.song_id);
	const current = $derived(songs.findIndex((song) => song.id === playing));
	const upcoming = $derived(songs.slice(current + 1));

	const asked = (song: JamSong) => !!me && song.added_by === me.id;
	const mine = $derived(jam.songs.filter(asked));
	const waiting = $derived(
		jam.waiting.flatMap((id) => (hosting ? jam.songs : mine).find((song) => song.id === id) ?? [])
	);
	const hint = $derived(!hosting && mine.length === 0);

	let now = $state(serverNow());
	let lost = $state(false);
	$effect(() => {
		const tick = setInterval(() => {
			const { lostAt } = muxEventStream;
			now = serverNow();
			lost = lostAt !== null && Date.now() - lostAt >= QUIET_MS;
			// A host's word comes as a song starts, so by now there should be another. While nothing
			// comes at all, the answer tells when the server is back.
			if (lost || (!here && place.over >= QUIET_MS)) askPast(jam.playing);
		}, 1000);
		return () => clearInterval(tick);
	});
	const line = $derived(jam.songs.find((song) => song.id === jam.playing.song_id));
	const place = $derived(placeOf(jam.playing, line?.track.duration_seconds, now));
	let missed = $state(false);
	const showSteer = $derived(songs.length > 0 && (hosting ? !here : jam.members_steer));
	const steerLocked = $derived(
		lost ||
			!place.playing ||
			fromApp(jam.playing) ||
			place.over >= QUIET_MS ||
			(place.over > 0 && jam.queue.at(-1) === place.song)
	);
	const status = $derived.by(() => {
		if (lost) return 'Waiting for the server';
		if (missed && !steerLocked) return noAnswer(jam, hosting);
		return here ? jamHost.status : statusOf(jam, place, hosting);
	});
	const appNote = $derived(
		hosting &&
			!here &&
			fromApp(jam.playing) &&
			place.playing &&
			!lost &&
			!(place.over > 0 && jam.queue.at(-1) === place.song)
	);
	const sounds = $derived(
		here ? playerStore.isPlaying : place.playing && place.over === 0 && !lost
	);

	const remove = createJamMutation(removeJamSongs, "Couldn't take it out");
	const letIn = createJamMutation((ids: number[]) => placeJamSongs(ids), "Couldn't let it in");
	const waitingBusy = $derived(letIn.isPending || remove.isPending);

	function move(from: number, to: number) {
		const order = songs.map((song) => song.id);
		const [song] = order.splice(from, 1);
		order.splice(to, 0, song);
		dropped = { from: jam.queue, order };
		shift.mutate(
			{ song, after: order[to - 1] ?? jam.playing.song_id },
			{ onError: () => (dropped = null) }
		);
	}

	let clearing = $state(false);
	// Songs the host did not add himself, including ones whose asker left.
	const others = $derived(upcoming.filter((song) => !asked(song)).length);

	async function clear(): Promise<void> {
		const from = jam.queue.indexOf(playing) + 1;
		await remove.mutateAsync(jam.queue.slice(from));
	}
</script>

{#snippet asker(by: SongAsker | null)}
	{#if by}
		<span class="shrink-0" aria-hidden="true">&nbsp;·&nbsp;</span>
		<b class="inline-flex max-w-3/4 min-w-0 shrink-0 font-semibold text-base-content">
			<span class="truncate">{by.text}</span>{#if by.suffix}<span class="shrink-0 whitespace-pre">
					{by.suffix}
				</span>{/if}
		</b>
	{/if}
{/snippet}

{#snippet upNext()}
	<div class="flex h-11 items-center justify-between pr-1 pl-2">
		<p class="caps">Up next<span>{upcoming.length}</span></p>
		{#if hosting}
			<Button
				variant="danger-ghost"
				size="sm"
				icon={Trash2}
				class="-mr-1 max-md:h-11"
				disabled={remove.isPending}
				onclick={() => (others ? (clearing = true) : void clear().catch(() => undefined))}
			>
				Clear
			</Button>
		{/if}
	</div>
	{#if hint}
		<p class="px-2 pb-2 text-sm text-muted">Add songs from any song or album menu.</p>
	{/if}
{/snippet}

<JamHead {jam} {status} {onclose} {appNote} bring={hosting && !here && !lost && songs.length > 0} />

{#if showSteer}
	{#key jam.id}
		<JamSteer
			{jam}
			{place}
			duration={line?.track.duration_seconds}
			locked={steerLocked}
			hasPrevious={current > 0}
			hasNext={current >= 0 && current + 1 < songs.length}
			onnoanswer={(on) => (missed = on)}
		/>
	{/key}
{/if}

{#if !hosting && songs.length}
	<div class={['listen border-t border-line px-4 py-2.5', showSteer && 'max-md:py-1']}>
		<ToggleRow
			label="Listen along"
			description={jamListen.line ?? `Play the Jam here, in time with ${hostOf(jam)}.`}
			bind:checked={() => jamListen.on, (on) => (on ? jamListen.start(JamTab) : jamListen.stop())}
		/>
	</div>
{/if}

{#if waiting.length}
	<section
		class="border-t border-line bg-base-300"
		aria-label="{waiting.length} {waiting.length === 1 ? 'song' : 'songs'} waiting"
		transition:slide|local={{ duration: 180 }}
	>
		<div class="flex min-h-9 items-center gap-2 py-1 pr-2 pl-4">
			<h3 class="caps">
				Waiting for {hosting ? 'your OK' : hostOf(jam)}<span>{waiting.length}</span>
			</h3>
			{#if hosting && waiting.length > 1}
				<Button
					size="sm"
					class="ml-auto max-md:relative max-md:after:absolute max-md:after:-inset-1.5"
					disabled={waitingBusy}
					onclick={() => letIn.mutate(jam.waiting)}
				>
					Let all in
				</Button>
			{/if}
		</div>
		<ul
			class={[
				'mb-1.5 max-h-33 overflow-y-auto',
				showSteer ? 'steer-wait max-md:max-h-28' : 'max-md:max-h-36'
			]}
		>
			{#each waiting as song (song.id)}
				<li
					class="flex h-11 items-center gap-1 pr-2 pl-4 max-md:h-12"
					transition:slide|local={{ duration: 180 }}
				>
					<div class="min-w-0 flex-1">
						<p class="truncate text-sm leading-5 font-semibold">{song.track.title}</p>
						<p class="flex text-xs text-muted">
							<span class="truncate">{song.track.artist_name}</span>
							{@render asker(hosting ? whoAsked(jam, song) : null)}
						</p>
					</div>
					{#if hosting}
						<IconButton
							size="sm"
							variant="neutral"
							icon={Check}
							label="Let {song.track.title} in"
							class="max-md:relative max-md:mx-1 max-md:size-9 max-md:after:absolute max-md:after:-inset-1"
							disabled={waitingBusy}
							onclick={() => letIn.mutate([song.id])}
						/>
					{/if}
					<IconButton
						size="sm"
						icon={X}
						label={hosting ? `Turn ${song.track.title} down` : `Take ${song.track.title} back`}
						class="max-md:size-11"
						disabled={waitingBusy}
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
			playing={sounds}
			label={jam.name}
			keyOf={(at) => songs[at].id}
			onplay={hosting ? (at) => jamHost.play(songs[at].id) : undefined}
			onmove={hosting || jam.members_steer ? move : undefined}
			onremove={(at) => remove.mutate([songs[at].id])}
			removable={(at) => at > current && (hosting || asked(songs[at]))}
			removeLabel={(at) => `Remove ${songs[at].track.title}`}
			next={upNext}
			nextHeight={hint ? 72 : 44}
			above={1}
		>
			{#snippet note(at)}
				{@render asker(whoAsked(jam, songs[at]))}
			{/snippet}
		</QueueRows>
	{:else}
		<p class="m-auto max-w-64 p-6 text-center text-sm text-muted">
			{hosting ? 'No songs yet.' : "No songs yet. Use Add to Jam in any song's menu."}
		</p>
	{/if}
</div>

<ConfirmDialog
	bind:open={clearing}
	tone="danger"
	title="Clear {upcoming.length} {upcoming.length === 1 ? 'song' : 'songs'}?"
	message="{others} {others === 1 ? 'was' : 'were'} added by others."
	confirmLabel="Clear"
	onconfirm={clear}
/>

<style>
	/* The switch's line keeps its room on a phone, so no case of it moves the list. */
	@media (max-width: 767px) {
		.listen :global(p) {
			min-height: 2.5rem;
		}
	}
	@media (max-width: 767px) and (max-height: 720px) {
		.steer-wait {
			max-height: 4rem;
		}
	}
	.caps {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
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
