<!--
	One folded row on a Settings page (see settingsPage.svelte.ts): the
	block's icon and title in big caps, what it is set to now, a chip for its
	state, and a chevron. The title and icon come from the block's search
	entry, so a row and its search result read the same. The whole head opens
	and closes the row; the body is drawn the first time it opens and stays
	mounted while folded, so its edits stay. A row with unsaved edits says so
	while folded. With `control` (a switch) the row has no body: the switch
	sits on the row and `note` takes the value's place. Rows sit in a
	`dn-set-rows` group; a small gap between groups splits a long page.
-->
<script lang="ts">
	import { untrack, type Snippet } from 'svelte';
	import { ChevronDown } from 'lucide-svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import type { SettingsBlockId } from '../state/settingsPages';
	import { settingsBlock } from './settingsLanding';
	import { settingsPageOf } from './settingsPage.svelte';
	import { blockIcon, blockTitle } from './settingsSearch';

	interface Props {
		block: SettingsBlockId;
		/** What it is set to now, drawn as what it is: words, a path, pills, a bar. */
		value?: Snippet;
		/** A state chip: Watching, Needs you, Not loaded. Its words carry the state. */
		chip?: { label: string; tone: 'success' | 'warning' | 'error' | 'info' | 'neutral' } | null;
		/** The switch of a row that is one switch; it has no body. */
		control?: Snippet;
		/** The line beside a switch, in place of a value. */
		note?: string;
		/** The body, drawn when the row first opens. */
		children?: Snippet;
	}

	let { block, value, chip, control, note, children }: Props = $props();

	const page = settingsPageOf();
	// A row is one block for its life.
	const id = untrack(() => block);
	const leave = page.addRow(id);
	$effect(() => leave);

	const title = blockTitle(id);
	const Icon = blockIcon(id);
	const open = $derived(!control && page.isOpen(block));
	const unsaved = $derived(page.isChanged(id));
</script>

<div
	class="dn-row"
	data-open={open || undefined}
	{@attach settingsBlock(block, () => page.open(block))}
>
	<div class="dn-row__head" data-switch={control ? '' : undefined}>
		{#if Icon}<Icon class="dn-row__icon" aria-hidden="true" />{/if}
		<h3 class="dn-row__title">
			{#if control}
				{title}
			{:else}
				<button
					id="{block}-toggle"
					type="button"
					aria-expanded={open}
					aria-controls="{block}-body"
					aria-describedby="{block}-value"
					onclick={() => page.toggle(block)}
				>
					{title}
				</button>
			{/if}
		</h3>
		<div class="dn-row__value" id="{block}-value">
			{#if note}<p class="dn-val">{note}</p>{:else}{@render value?.()}{/if}
		</div>
		{#if unsaved && !open}<StatusChip tone="info">Unsaved</StatusChip>{/if}
		{#if chip}<StatusChip tone={chip.tone}>{chip.label}</StatusChip>{/if}
		{#if control}
			<div class="dn-row__control">{@render control()}</div>
		{:else}
			<ChevronDown class="dn-row__chevron" aria-hidden="true" />
		{/if}
	</div>
	{#if !control && page.isDrawn(block)}
		<div
			id="{block}-body"
			class="dn-row__body"
			role="region"
			aria-labelledby="{block}-toggle"
			hidden={!open}
		>
			{@render children?.()}
		</div>
	{/if}
</div>

<style>
	.dn-row + :global(.dn-row) {
		border-top: 1px solid var(--dn-line);
	}

	.dn-row__head {
		position: relative;
		display: flex;
		align-items: center;
		gap: 0.875rem;
		min-height: 4rem;
		padding: 0.5625rem 1rem;
		border-radius: inherit;
		transition: background-color 150ms;
	}
	.dn-row:first-child .dn-row__head {
		border-radius: calc(var(--radius-box) - 1px) calc(var(--radius-box) - 1px) 0 0;
	}
	.dn-row:last-child:not([data-open]) .dn-row__head {
		border-radius: 0 0 calc(var(--radius-box) - 1px) calc(var(--radius-box) - 1px);
	}
	.dn-row:only-child:not([data-open]) .dn-row__head {
		border-radius: calc(var(--radius-box) - 1px);
	}
	.dn-row__head:not([data-switch]):hover {
		background-color: var(--color-base-300);
	}
	.dn-row__head:has(button:focus-visible) {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}

	.dn-row__head :global(.dn-row__icon) {
		flex: none;
		width: 1.375rem;
		height: 1.375rem;
		color: var(--dn-title);
	}

	.dn-row__title {
		flex: 0 0 clamp(10rem, 30cqw, 18rem);
		min-width: 0;
		font-family: var(--font-display);
		font-size: 1.4375rem;
		font-weight: 400;
		line-height: 1.1;
		letter-spacing: 0.015em;
		text-transform: uppercase;
		color: var(--color-base-content);
		font-synthesis: none;
		overflow-wrap: anywhere;
		transition: color 150ms;
	}
	.dn-row__title button {
		text-align: start;
		text-transform: inherit;
		cursor: pointer;
	}
	/* The whole head is the button's target. */
	.dn-row__title button::after {
		content: '';
		position: absolute;
		inset: 0;
		border-radius: inherit;
	}
	.dn-row__title button:focus-visible {
		outline: none;
	}
	.dn-row__head:not([data-switch]):hover .dn-row__title,
	.dn-row[data-open] .dn-row__title {
		color: var(--dn-title);
	}

	.dn-row__value {
		flex: 1 1 0;
		min-width: 0;
	}

	.dn-row__head :global(.dn-row__chevron) {
		flex: none;
		width: 1.125rem;
		height: 1.125rem;
		color: var(--dn-muted);
		transition: transform 160ms;
	}
	.dn-row[data-open] :global(.dn-row__chevron) {
		transform: rotate(180deg);
	}
	/* Chips and the switch sit over the stretched button so they stay pressable. */
	.dn-row__head > :global(*:not(.dn-row__title, .dn-row__value)) {
		position: relative;
	}
	.dn-row__control {
		display: flex;
		align-items: center;
	}

	.dn-row__body {
		display: flex;
		flex-direction: column;
		gap: 1.25rem;
		padding: 0.5rem 1rem 1.25rem;
	}
	.dn-row__body[hidden] {
		display: none;
	}

	/* A narrow pane puts the value under the title. */
	@container (max-width: 34rem) {
		.dn-row__head {
			flex-wrap: wrap;
			gap: 0.25rem 0.75rem;
			padding-block: 0.75rem;
		}
		.dn-row__title {
			flex: 1 1 0;
			font-size: 1.375rem;
		}
		.dn-row__value {
			order: 5;
			flex: 1 1 100%;
			padding-left: 2.125rem;
		}
		.dn-row__body {
			padding-inline: 0.75rem;
		}
	}

	@media (forced-colors: active) {
		.dn-row__head:has(button:focus-visible) {
			outline-color: Highlight;
		}
	}
</style>
