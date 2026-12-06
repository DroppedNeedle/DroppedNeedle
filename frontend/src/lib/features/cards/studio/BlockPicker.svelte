<!--
	Block picker: the twelve Studio blocks in four clean groups, each with
	its own icon so the tray scans at a glance. Three-item groups use three
	columns and two/four-item groups use two, so every row is balanced with
	no orphan buttons.
-->
<script lang="ts">
	import Button from '$lib/ui/Button.svelte';
	import { BLOCK_LABELS, type BlockPlace, type VisualBlockKind } from '../visual/document';
	import { BLOCK_ICONS } from './blockIcons';
	import type { StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		/** Optional target slot; defaults to right below the selected block. */
		at?: BlockPlace;
		/** Called once a block is added (closes the tray or phone sub-view). */
		onadded?: () => void;
	}

	let { draft, at = undefined, onadded }: Props = $props();

	const GROUPS: { label: string; cols: 2 | 3; kinds: VisualBlockKind[] }[] = [
		{ label: 'Words', cols: 3, kinds: ['kicker', 'headline', 'note'] },
		{ label: 'Figures', cols: 3, kinds: ['figure', 'meter', 'tags'] },
		{ label: 'Music', cols: 2, kinds: ['cover', 'shelf', 'now_playing', 'gig'] },
		{ label: 'Pieces', cols: 2, kinds: ['buttons', 'rule'] }
	];

	function add(kind: VisualBlockKind) {
		if (draft.add(kind, at)) onadded?.();
	}
</script>

<div class="dn-studio-picker">
	{#each GROUPS as group (group.label)}
		<div class="dn-studio-picker__group">
			<p class="dn-studio-group">{group.label}</p>
			<div class="dn-studio-picker__blocks" class:is-three={group.cols === 3}>
				{#each group.kinds as kind (kind)}
					<Button
						variant="outline"
						size="xs"
						icon={BLOCK_ICONS[kind]}
						class="justify-start"
						onclick={() => add(kind)}
					>
						{BLOCK_LABELS[kind]}
					</Button>
				{/each}
			</div>
		</div>
	{/each}
</div>

<style>
	.dn-studio-picker {
		display: grid;
		gap: 0.75rem;
	}
	.dn-studio-picker__group {
		display: grid;
		gap: 0.375rem;
	}
	.dn-studio-picker__blocks {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.375rem;
	}
	.dn-studio-picker__blocks.is-three {
		grid-template-columns: repeat(3, minmax(0, 1fr));
	}
</style>
