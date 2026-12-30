<!--
	Lazy background speaker feed mounted by AuthenticatedAppShell ONLY when
	`integrationStatus.speakers === true && idleOverlaysReady`. Subscribes to
	`sonos_changed` / `sonos_end` SSE events and shows a flat Controlled Chaos
	re-attach bar when the user has an active Sonos session playing while the
	player bar isn't currently controlling it.
-->
<script lang="ts">
	import { onMount } from 'svelte';
	import { Speaker, X } from 'lucide-svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { speakersStore } from '../state/speakers.svelte';

	onMount(() => speakersStore.startFeed());

	let dismissedSessionId = $state<string | null>(null);

	const session = $derived(speakersStore.session);
	const isDismissed = $derived(Boolean(session && dismissedSessionId === session.session_id));
	const showBar = $derived(
		Boolean(session && !isDismissed && !speakersStore.controlling && !playerStore.isPlayerVisible)
	);
	const track = $derived(
		session ? (session.tracks[session.current_index] ?? session.tracks[0] ?? null) : null
	);
	const statusLine = $derived(
		session
			? session.playing
				? `Playing on ${session.room_name}`
				: `Paused on ${session.room_name}`
			: ''
	);
</script>

{#if showBar && session}
	<div
		class="fixed left-3 z-30 flex max-w-[calc(100vw-1.5rem)] items-center gap-2.5 rounded-field border border-edge bg-base-200 px-3 py-1.5"
		style:bottom="calc(var(--ms-bottom-nav-offset) + var(--dn-savebar-bottom, 0px) + 0.75rem)"
		data-speakers-remote
	>
		<Speaker class="size-4 shrink-0 text-primary" aria-hidden="true" />
		<div class="min-w-0" role="status">
			<p class="truncate text-xs font-semibold text-title">
				{statusLine}
			</p>
			{#if track}
				<p class="truncate font-mono text-[0.6875rem] text-muted">
					{track.title} · {track.artist_name}
				</p>
			{/if}
		</div>
		<Button
			variant="primary"
			size="xs"
			class="min-h-11 shrink-0"
			onclick={() => speakersStore.attachActiveSession()}
		>
			Control
		</Button>
		<IconButton
			size="xs"
			icon={X}
			label="Dismiss"
			class="min-h-11 min-w-11 shrink-0"
			onclick={() => {
				dismissedSessionId = session.session_id;
			}}
		/>
	</div>
{/if}
