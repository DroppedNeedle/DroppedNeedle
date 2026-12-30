<script lang="ts">
	import { YOUTUBE_PLAYER_ELEMENT_ID } from '$lib/constants';
	import { clearOfPlayer } from '$lib/features/player/state/playerDrawer.svelte';

	interface Props {
		elementId?: string;
	}

	let { elementId = YOUTUBE_PLAYER_ELEMENT_ID }: Props = $props();
</script>

<!--
	YouTube's Developer Policies demand a player viewport of at least 200x200 and forbid hiding
	or obscuring it: no `hidden` wrapper, no user-collapsible panel, nothing below the inline
	floor. z-[70] keeps it over the bar, drawers and mobile Now Playing sheet (under Toaster).
-->
<div
	data-testid="youtube-player"
	class="droppedneedle-yt-popout fixed right-3 z-[70] overflow-hidden rounded-lg shadow-lg ring-1 ring-base-content/10 sm:right-4"
	style:bottom="var(--dn-drawer-floor, {clearOfPlayer()})"
	style:min-width="200px"
	style:min-height="200px"
>
	<!-- YouTubePlaybackSource mounts YT.Player into a disposable child div so this mount stays intact. -->
	<div id={elementId} data-testid="youtube-player-mount" class="h-full w-full"></div>
</div>

<style>
	/* Pops out above the bar so the bar keeps its height, or at the foot of the Listening Room,
	   which has no bar. YouTube's Developer Policies demand a 200x200 viewport and forbid hiding
	   the player, so never collapse or breakpoint-hide this.
	   The floor is repeated inline on the element, so it survives this stylesheet changing. */
	.droppedneedle-yt-popout {
		width: clamp(200px, calc(100vw - 1.5rem), 356px);
		height: 200px;
		animation: droppedneedle-yt-popout-in 200ms ease-out;
	}

	/* A drawer may not cover the video, and the video may not cover the queue's end. From 35rem
	   the two sit side by side, each narrower if it must be; below that the drawer ends above the
	   video. SideDrawer reads the lengths set here. */
	@media (width >= 35rem) {
		:global(:root:has(.droppedneedle-yt-popout)) {
			--dn-video-beside: calc(200px + 0.75rem);
		}
		:global(:root:has(.dn-side-drawer)) .droppedneedle-yt-popout {
			right: min(29.5rem, 100vw - 200px - 0.75rem);
			width: min(356px, 100vw - 30.25rem);
		}
	}
	@media (width < 35rem) {
		:global(:root:has(.droppedneedle-yt-popout)) {
			--dn-video-above: calc(200px + 0.5rem);
		}
	}
	/* Too short for a drawer, the video and the bar, as a phone's browser is with its own bars
	   showing: while the drawer is open the video takes the bar's place. */
	@media (width < 35rem) and (height < 48rem) {
		:global(:root:has(.droppedneedle-yt-popout):has(.dn-side-drawer)) {
			--dn-drawer-floor: 0.75rem;
		}
	}

	/* Mobile Now Playing sheet open while YouTube plays: dock the mandatory
	   >= 200x200 video directly above the sheet's bottom tab bar, unobstructed. */
	@media (width < 48rem) {
		:global(:root:has(.droppedneedle-yt-popout):has(.dn-mobile-sheet)) {
			--dn-drawer-floor: calc(4.25rem + var(--ms-safe-bottom) + 0.5rem);
			--dn-video-above: calc(200px + 1rem);
		}
		:global(:root:has(.dn-mobile-sheet)) .droppedneedle-yt-popout {
			left: 50%;
			right: auto;
			translate: -50% 0;
			width: min(356px, calc(100vw - 1.5rem));
		}
	}

	/* YT.Player replaces the disposable child inside #yt-player-embed with an iframe carrying its
	   own width/height attributes. Force it to fill the compliant box regardless of what those
	   attributes say. */
	.droppedneedle-yt-popout :global(iframe) {
		display: block;
		width: 100%;
		height: 100%;
	}

	@keyframes droppedneedle-yt-popout-in {
		from {
			opacity: 0;
			transform: translateY(0.5rem) scale(0.96);
		}
		to {
			opacity: 1;
			transform: none;
		}
	}
</style>
