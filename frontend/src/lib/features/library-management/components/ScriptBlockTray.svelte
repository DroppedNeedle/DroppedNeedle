<!--
	The blocks a script editor offers, in their groups. Pressing one hands it
	to `onput`, which puts its code in the box. `target` names where it goes
	("at the cursor", "to Path template"). With `quick`, only those blocks
	show, in one strip that scrolls sideways on a phone, and the rest fold
	under "All blocks". `sample` gives a block's value on the example album.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import { ChevronRight } from 'lucide-svelte';

	import Button from '$lib/ui/Button.svelte';

	import type { ScriptBlock, ScriptBlockGroup } from './scriptBlocks';

	interface Props {
		groups: ScriptBlockGroup[];
		target: string;
		/** Labels of the blocks shown before the fold. */
		quick?: string[];
		sample?: (block: ScriptBlock) => string | null;
		onput: (block: ScriptBlock) => void;
		/** Beside the heading, such as Undo. */
		actions?: Snippet;
	}

	let { groups, target, quick, sample, onput, actions }: Props = $props();

	const quickBlocks = $derived(
		quick?.flatMap((label) =>
			groups.flatMap((group) => group.blocks.filter((block) => block.label === label))
		) ?? []
	);
</script>

{#snippet blockButton(block: ScriptBlock, compact: boolean)}
	{@const shown = sample?.(block) ?? null}
	<Button
		variant={block.look === 'value' ? 'outline' : 'neutral'}
		size={compact ? 'sm' : 'md'}
		wrap={!compact}
		class={compact ? 'shrink-0' : ''}
		title={block.code}
		onclick={() => onput(block)}
	>
		<span class={['font-semibold', block.look === 'between' && 'font-mono']}>
			{block.label}
		</span>
		{#if shown !== null}
			<span class="font-normal text-muted">{shown}</span>
		{/if}
	</Button>
{/snippet}

{#snippet allGroups(compact: boolean)}
	{#each groups as group (group.name)}
		<div class="tray-group">
			<p class="tray-group-name">{group.name}</p>
			<div class="flex flex-wrap gap-2">
				{#each group.blocks as block (block.label)}
					{@render blockButton(block, compact)}
				{/each}
			</div>
		</div>
	{/each}
{/snippet}

<div class="min-w-0 space-y-3">
	<div class="flex flex-wrap items-center justify-between gap-2">
		<p class="text-sm font-semibold">
			Add a block <span class="font-normal text-muted">{target}</span>
		</p>
		{@render actions?.()}
	</div>
	{#if quick}
		<div class="tray-strip">
			{#each quickBlocks as block (block.label)}
				{@render blockButton(block, true)}
			{/each}
		</div>
		<details class="tray-more">
			<summary>
				<ChevronRight class="tray-chevron size-4" aria-hidden="true" />
				All blocks
			</summary>
			<div class="mt-2 space-y-3">
				{@render allGroups(true)}
			</div>
		</details>
	{:else}
		{@render allGroups(false)}
	{/if}
</div>

<style>
	.tray-group {
		display: grid;
		grid-template-columns: 7rem minmax(0, 1fr);
		gap: 0.75rem;
		align-items: start;
	}

	.tray-group-name {
		padding-top: 0.6rem;
		font-size: 0.75rem;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--color-muted);
	}

	.tray-strip {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}

	.tray-more summary {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		min-height: 2.75rem;
		font-size: 0.875rem;
		color: var(--color-muted);
		cursor: pointer;
		list-style: none;
	}

	.tray-more summary::-webkit-details-marker {
		display: none;
	}

	.tray-more[open] :global(.tray-chevron) {
		transform: rotate(90deg);
	}

	@media (max-width: 639px) {
		.tray-group {
			grid-template-columns: minmax(0, 1fr);
			gap: 0.35rem;
		}

		.tray-group-name {
			padding-top: 0;
		}

		.tray-strip {
			min-width: 0;
			max-width: 100%;
			flex-wrap: nowrap;
			overflow-x: auto;
			padding-bottom: 0.25rem;
		}
	}
</style>
