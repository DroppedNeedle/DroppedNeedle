<!--
	The card's blocks on a phone, as slips under their band's head ("BAND 1
	· 2 COLUMNS"): each with its column, Move up, Move down and Edit. A slip
	pressed opens Edit for its block.
-->
<script lang="ts">
	import { ArrowDown, ArrowUp, GripVertical, MoreHorizontal } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import {
		BLOCK_LABELS,
		BREAKPOINT_SHORT,
		RATIO_COLUMNS,
		type VisualBlock,
		type VisualBreakpoint
	} from '../visual/document';
	import { shownAt } from '../visual/layout';
	import type { StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		/** The size the proof shows, for blocks that skip it. */
		at: VisualBreakpoint;
		onedit: (id: string) => void;
	}

	let { draft, at, onedit }: Props = $props();

	const summary = (block: VisualBlock) => {
		if (block.kind === 'custom') {
			const h = block.code?.height ?? 112;
			const reads = block.code?.reads?.length ?? 0;
			return `${h}px · ${reads === 0 ? 'No reads' : `${reads} ${reads === 1 ? 'read' : 'reads'}`}`;
		}
		return block.text?.trim() || (block.source ? `Source ${block.source.toUpperCase()}` : '');
	};
</script>

<div class="dn-studio-slips">
	{#each draft.definition.bands as band, b (band.id)}
		{@const count = RATIO_COLUMNS[band.ratio]}
		<section aria-labelledby="{band.id}-head">
			<h4 class="dn-studio-group" id="{band.id}-head">
				Band {b + 1} · {count}
				{count === 1 ? 'column' : 'columns'}
			</h4>
			<ul class="dn-studio-slips__list">
				{#each band.columns as column, c (c)}
					{#each column.blocks as block (block.id)}
						<li class="dn-studio-slip" class:is-selected={draft.selected === block.id}>
							<GripVertical class="size-4 shrink-0 text-muted" aria-hidden="true" />
							<button
								type="button"
								class="dn-studio-slip__name"
								onclick={() => {
									draft.select(block.id);
									onedit(block.id);
								}}
							>
								<span class="font-semibold">{BLOCK_LABELS[block.kind]}</span>
								{#if summary(block)}<span class="dn-studio-slip__sum">{summary(block)}</span>{/if}
							</button>
							{#if !shownAt(block, at)}
								<StatusChip size="xs">Not at {BREAKPOINT_SHORT[at]}</StatusChip>
							{/if}
							{#if count > 1}<StatusChip size="xs">Col {c + 1}</StatusChip>{/if}
							<IconButton
								variant="ghost"
								size="sm"
								icon={ArrowUp}
								label="Move {BLOCK_LABELS[block.kind]} up"
								onclick={() => draft.move(block.id, -1)}
							/>
							<IconButton
								variant="ghost"
								size="sm"
								icon={ArrowDown}
								label="Move {BLOCK_LABELS[block.kind]} down"
								onclick={() => draft.move(block.id, 1)}
							/>
							<IconButton
								variant="ghost"
								size="sm"
								icon={MoreHorizontal}
								label="Edit {BLOCK_LABELS[block.kind]}"
								onclick={() => {
									draft.select(block.id);
									onedit(block.id);
								}}
							/>
						</li>
					{/each}
				{/each}
				{#if band.columns.every((column) => column.blocks.length === 0)}
					<li class="dn-studio-hint">Empty. Add a block below.</li>
				{/if}
			</ul>
		</section>
	{/each}
</div>

<style>
	.dn-studio-slips {
		display: grid;
		gap: 1rem;
	}
	.dn-studio-slips__list {
		display: grid;
		gap: 0.375rem;
		margin: 0.375rem 0 0;
		padding: 0;
		list-style: none;
	}
	.dn-studio-slip {
		display: flex;
		align-items: center;
		gap: 0.375rem;
		min-height: 3.5rem;
		padding: 0 0.375rem 0 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-100);
	}
	.dn-studio-slip.is-selected {
		border-color: var(--dn-focus);
		box-shadow: 0 0 0 1px var(--dn-focus);
	}
	.dn-studio-slip__name {
		display: grid;
		flex: 1 1 auto;
		min-width: 0;
		min-height: 2.75rem;
		align-content: center;
		padding: 0;
		border: 0;
		background: none;
		color: inherit;
		font-size: 0.875rem;
		text-align: left;
		cursor: pointer;
	}
	.dn-studio-slip__sum {
		overflow: hidden;
		font-size: 0.75rem;
		color: var(--dn-muted);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
</style>
