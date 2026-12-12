<!--
	Keeps the Jam this person is in, from the server's last answer: shows it
	as the player's queue, and on the host's device tells the Jam which of
	its songs plays. Mounted once, by the shell.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { getMyJamQuery } from '$lib/features/jam/queries/jam.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		jamItemId,
		jamQueueCalls,
		jamSession
	} from '$lib/features/player/state/jamSession.svelte';

	const mine = getMyJamQuery();

	$effect(() => {
		const jam = mine.data?.jam ?? null;
		untrack(() => {
			jamSession.apply(jam);
			if (jam) playerStore.mirrorJam(jam);
		});
	});

	$effect(() => {
		const view = jamSession.view;
		const playing = jamItemId(playerStore.currentQueueItem);
		if (!view?.you_host || playing === null || playing === view.playing_item_id) return;
		if (!playerStore.isPlaying) return;
		untrack(() => void jamQueueCalls.playing(playing));
	});
</script>
