<!--
	Keeps the Jam this person is in, from the server's last answer: shows it
	as the player's queue. The host's device tells the Jam which of its songs
	plays, reports at once when it plays or pauses, and skips or seeks when a
	member the host lets asks it to while it plays; a member's device
	listening along plays where the host's does, and checks every few seconds
	that it still does. Mounted once, by the shell.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { getMyJamQuery } from '$lib/features/jam/queries/jam.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { nowPlayingReporter } from '$lib/features/player/state/nowPlayingReporter.svelte';
	import {
		jamItemId,
		jamQueueCalls,
		jamSession,
		timelineSeconds
	} from '$lib/features/player/state/jamSession.svelte';

	const FOLLOW_EVERY_MS = 3_000;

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

	$effect(() => {
		const playing = playerStore.isPlaying;
		if (!jamSession.hosting) return;
		untrack(() => {
			void playing;
			nowPlayingReporter.reportNow();
		});
	});

	$effect(() => {
		const control = jamSession.control;
		// Only the device playing acts on it, so an idle tab never starts.
		if (!control || !jamSession.hosting || !untrack(() => playerStore.isPlaying)) return;
		untrack(() => {
			if (control.action === 'next') playerStore.nextTrack();
			else if (control.action === 'previous') playerStore.previousTrack();
			else if (control.position_ms != null) playerStore.seekTo(control.position_ms / 1000);
		});
	});

	$effect(() => {
		const view = jamSession.view;
		if (!view || view.you_host || !jamSession.listening || !jamSession.timeline) return;
		const follow = () => {
			const timeline = jamSession.timeline;
			if (!timeline) return;
			const seconds = timelineSeconds(timeline, jamSession.offsetMs, Date.now());
			playerStore.followJam(timeline.item_id, seconds, timeline.playing);
		};
		untrack(follow);
		const timer = setInterval(follow, FOLLOW_EVERY_MS);
		return () => clearInterval(timer);
	});
</script>
