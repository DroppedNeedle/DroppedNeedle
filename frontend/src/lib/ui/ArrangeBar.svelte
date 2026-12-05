<!--
	The bar pinned to the foot of the view while a Board is arranged: what is
	being arranged and how many changes, then Add widgets, Reset, Cancel and
	Done, the one acid action. The board's own status line announces each
	change, so this line is not a second live region. It sits on SaveBar's pinned shell (a solid
	surface one tone above the page, a 1px action edge, no blur or shadow,
	clear of the phone's bottom bar and the player, `--dn-savebar-bottom` for
	a pane with its own scroll), but unlike SaveBar it is always live: Done
	leaves the mode whether or not anything changed. Under `sm` it stacks:
	the status line with Reset as a caps link, then the buttons. Buttons are
	44px on a touch screen.
-->
<script lang="ts">
	import { Plus } from 'lucide-svelte';
	import { quintOut } from 'svelte/easing';
	import AsyncButton from './AsyncButton.svelte';
	import Button from './Button.svelte';
	import { fly } from './motion';

	interface Props {
		/** What is being arranged: "Arranging Home". */
		status: string;
		/** Changes since arranging began. */
		changes: number;
		/** Saves and leaves; a promise keeps the button busy until it settles. */
		ondone: () => unknown;
		oncancel: () => void;
		onadd?: () => void;
		onreset?: () => void;
		/** "Save house layout" on a shared layout. */
		doneLabel?: string;
		saving?: boolean;
	}

	let {
		status,
		changes,
		ondone,
		oncancel,
		onadd,
		onreset,
		doneLabel = 'Done',
		saving = false
	}: Props = $props();

	const count = $derived(
		changes === 0 ? 'No changes' : changes === 1 ? '1 change' : `${changes} changes`
	);
</script>

<div
	class="dn-arrangebar flex flex-col items-stretch gap-2.5 sm:flex-row sm:items-center sm:justify-between sm:gap-3"
	in:fly={{ y: 96, duration: 260, easing: quintOut }}
	out:fly={{ y: 96, duration: 180, easing: quintOut }}
>
	<div class="flex min-w-0 items-center justify-between gap-3 sm:flex-1">
		<p class="min-w-0 text-sm">
			<span class="font-semibold">{status}</span>&nbsp;<span aria-hidden="true">·</span>&nbsp;<span
				class="dn-arrangebar__count"
			>
				{count}
			</span>
		</p>
		{#if onreset}
			<Button variant="caps-link" size="sm" class="sm:hidden" onclick={onreset} disabled={saving}>
				Reset
			</Button>
		{/if}
	</div>
	<div class="flex shrink-0 flex-wrap items-center justify-end gap-2">
		{#if onadd}
			<Button
				variant="outline"
				size="sm"
				icon={Plus}
				aria-label="Add widgets"
				onclick={onadd}
				disabled={saving}
			>
				Add<span class="max-sm:hidden">&nbsp;widgets</span>
			</Button>
		{/if}
		{#if onreset}
			<Button variant="ghost" size="sm" class="max-sm:hidden" onclick={onreset} disabled={saving}>
				Reset
			</Button>
		{/if}
		<Button variant="ghost" size="sm" onclick={oncancel} disabled={saving}>Cancel</Button>
		<AsyncButton variant="primary" size="sm" onclick={ondone} pending={saving}>
			{doneLabel}
		</AsyncButton>
	</div>
</div>

<style>
	.dn-arrangebar {
		position: sticky;
		bottom: var(--dn-savebar-bottom, calc(var(--ms-bottom-nav-offset, 0px) + 0.75rem));
		/* sits above page content, below Popover (30), Player (56) and BottomNav (60) */
		z-index: 20;
		padding: 0.625rem 0.75rem;
		border: 1px solid var(--dn-action-edge);
		border-radius: 0.625rem;
		background-color: var(--color-base-200);
	}
	:global(.droppedneedle-player-visible) .dn-arrangebar {
		bottom: var(
			--dn-savebar-bottom,
			calc(
				var(--ms-bottom-nav-offset, 0px) + var(--ms-player-height, 0px) +
					var(--ms-player-tabs-height, 1.5rem) + 0.5rem
			)
		);
	}
	/* holds its width as the count changes, so the buttons never shift */
	.dn-arrangebar__count {
		display: inline-block;
		min-width: 11ch;
		color: var(--dn-muted);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
	}
	@media (pointer: coarse), (max-width: 639px) {
		.dn-arrangebar :global(.btn) {
			min-height: 2.75rem;
		}
	}
	@media (forced-colors: active) {
		.dn-arrangebar {
			border-color: CanvasText;
		}
	}
</style>
