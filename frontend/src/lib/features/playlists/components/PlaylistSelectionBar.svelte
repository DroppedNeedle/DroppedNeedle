<!--
	Floating bulk-action bar for selected rows in PlaylistTrackList.
	Clears bottom navigation and the active player bar on phones.
-->
<script lang="ts">
	import { Download, Trash2, X } from 'lucide-svelte';
	import { fly } from '$lib/ui/motion';
	import Button from '$lib/ui/Button.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';

	interface Props {
		selectedCount: number;
		requestableCount: number;
		canRequest: boolean;
		requesting: boolean;
		removing: boolean;
		onrequest: () => void;
		onclear: () => void;
		onremove: () => void;
	}

	let {
		selectedCount,
		requestableCount,
		canRequest,
		requesting,
		removing,
		onrequest,
		onclear,
		onremove
	}: Props = $props();
</script>

<div
	class="pl-selection"
	style:bottom="calc(var(--ms-bottom-nav-offset, 0px) + {playerStore.isPlayerVisible &&
	playerStore.nowPlaying
		? 'var(--ms-player-clearance, var(--ms-player-height, 0px)) + '
		: ''}0.75rem)"
	transition:fly={{ y: 40, duration: 200 }}
>
	<span class="pl-selection__count">{selectedCount} selected</span>
	{#if canRequest && requestableCount > 0}
		<Button
			variant="outline"
			size="sm"
			icon={Download}
			loading={requesting}
			disabled={removing}
			onclick={onrequest}
		>
			Request {requestableCount}
			{requestableCount === 1 ? 'song' : 'songs'}
		</Button>
	{/if}
	<Button variant="ghost" size="sm" icon={X} onclick={onclear}>Deselect</Button>
	<Button variant="danger" size="sm" icon={Trash2} loading={removing} onclick={onremove}>
		Delete
	</Button>
</div>

<style>
	.pl-selection {
		position: fixed;
		left: 50%;
		z-index: 50;
		display: flex;
		align-items: center;
		gap: 0.75rem;
		padding: 0.625rem 0.75rem 0.625rem 1.125rem;
		translate: -50% 0;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
		box-shadow: 0 18px 40px -16px rgb(0 0 0 / 0.65);
		white-space: nowrap;
	}
	.pl-selection__count {
		margin-right: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
		letter-spacing: 0.12em;
		text-transform: uppercase;
	}
	@media (max-width: 639px) {
		.pl-selection {
			left: 0.75rem;
			right: 0.75rem;
			translate: none;
			width: auto;
			flex-wrap: wrap;
			justify-content: center;
			gap: 0.5rem;
			padding: 0.5rem 0.75rem;
			white-space: normal;
		}
		.pl-selection :global(.btn) {
			min-height: 2.75rem;
		}
	}
</style>
