<!--
	A flat bar for bulk actions on a ticked list: how many are ticked (or
	custom `statusText`), optional `meta` controls (such as "Select all"),
	Clear, and the caller's actions at the right. While `working` it shows
	the run's progress in place of the count. On a desktop it sits sticky
	under the list's toolbar, a direct child of the list's section;
	`alwaysShow` keeps its row with nothing ticked, so the first tick does
	not move the list. On a phone it shows only while something is ticked or
	working, docked at the foot clear of the bottom bar and the player, with
	the actions side by side at 44px, and its parent keeps room so the last
	row scrolls clear. A 1px edge on a solid surface, no shadow. Replaces the
	hand-made selection bars a list drew for itself. `class` is for layout
	only.
-->
<script lang="ts">
	import { X } from 'lucide-svelte';
	import type { Snippet } from 'svelte';
	import Button from './Button.svelte';

	interface Props {
		/** How many are ticked. */
		count: number;
		/** Optional override for the count label while not `working`. */
		statusText?: string;
		/** The bar's accessible name. */
		label?: string;
		/** A run is under way: the count gives way to its progress. */
		working?: boolean;
		/** Verb shown while `working` is true (e.g. "Importing", "Discarding"). */
		workingLabel?: string;
		/** How far the run is, counted against its total when it started. */
		progress?: { done: number; total: number } | null;
		/** Keep the row on a desktop while nothing is ticked. */
		alwaysShow?: boolean;
		onclear: () => void;
		/** Optional controls beside Clear when not `working` (e.g. "Select all"). */
		meta?: Snippet;
		/** The bulk actions, at the right. */
		actions: Snippet;
		class?: string;
	}

	let {
		count,
		statusText,
		label = 'Selection',
		working = false,
		workingLabel = 'Working',
		progress = null,
		alwaysShow = false,
		onclear,
		meta,
		actions,
		class: className = ''
	}: Props = $props();

	const active = $derived(count > 0 || working);
	const text = $derived(
		working
			? progress
				? `${workingLabel}... ${progress.done} of ${progress.total}`
				: `${workingLabel}...`
			: statusText
				? statusText
				: count > 0
					? `${count} selected`
					: 'None selected'
	);
</script>

{#if active || alwaysShow}
	<div
		class="dn-selectionbar mb-3 flex flex-wrap items-center gap-x-2.5 gap-y-1.5 rounded-box border border-line bg-base-200 py-2 pr-2 pl-3 {className}"
		data-active={active || undefined}
		role="region"
		aria-label={label}
		aria-busy={working || undefined}
	>
		<div class="dn-selectionbar-top flex min-w-0 items-center gap-2">
			<span
				class="min-w-0 truncate font-mono text-sm tabular-nums {active ? '' : 'text-muted'}"
				role="status"
			>
				{text}
			</span>
			{#if !working && (meta || count > 0)}
				<div class="dn-selectionbar-meta flex shrink-0 items-center gap-1.5">
					{@render meta?.()}
					{#if count > 0}
						<Button variant="ghost" size="sm" icon={X} onclick={onclear}>Clear</Button>
					{/if}
				</div>
			{/if}
		</div>
		<div class="dn-selectionbar-actions ml-auto flex items-center gap-2">
			{@render actions()}
		</div>
	</div>
{/if}

<style>
	.dn-selectionbar {
		position: sticky;
		/* under the top bar */
		top: calc(4rem + 0.5rem);
		/* above the list, below Popover (30), Player (56) and BottomNav (60) */
		z-index: 20;
	}
	.dn-selectionbar[data-active] {
		border-color: var(--dn-action-edge);
	}
	@media (max-width: 767.98px) {
		.dn-selectionbar:not([data-active]) {
			display: none;
		}
		.dn-selectionbar[data-active] {
			position: fixed;
			top: auto;
			left: 0.75rem;
			right: 0.75rem;
			bottom: calc(var(--ms-bottom-nav-offset, 0px) + 0.75rem);
			margin: 0;
			padding: 0.5rem;
		}
		:global(.droppedneedle-player-visible) .dn-selectionbar[data-active] {
			bottom: calc(var(--ms-bottom-nav-offset, 0px) + var(--ms-player-clearance, 0px) + 0.5rem);
		}
		.dn-selectionbar-top {
			width: 100%;
			justify-content: space-between;
			padding-left: 0.375rem;
		}
		.dn-selectionbar-top :global(.btn) {
			min-height: 2.75rem;
		}
		.dn-selectionbar-actions {
			width: 100%;
			margin-left: 0;
		}
		.dn-selectionbar-actions > :global(.btn) {
			flex: 1 1 0;
			min-height: 2.75rem;
		}
		/* room under the list, so its last row scrolls clear of the docked bar */
		:global(:has(> .dn-selectionbar[data-active])) {
			padding-bottom: 7.75rem;
		}
	}
	@media (forced-colors: active) {
		.dn-selectionbar,
		.dn-selectionbar[data-active] {
			border-color: CanvasText;
		}
	}
</style>
