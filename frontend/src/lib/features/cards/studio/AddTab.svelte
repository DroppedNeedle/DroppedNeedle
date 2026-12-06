<!--
	Add: the twelve blocks in four groups. A click puts one under the
	selected block; dragging one onto the plate places it where the acid bar
	shows. Under them, each band's columns and Add band.
-->
<script lang="ts">
	import { Plus, Trash2 } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import {
		BLOCK_LABELS,
		RATIOS,
		VISUAL_LIMITS,
		type VisualBandRatio,
		type VisualBlockKind
	} from '../visual/document';
	import { BLOCK_DRAG, RATIO_LABELS, type StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		/** After a block is added: a phone goes back to the card. */
		onadded?: () => void;
	}

	let { draft, onadded }: Props = $props();

	const GROUPS: { label: string; kinds: VisualBlockKind[] }[] = [
		{ label: 'Words', kinds: ['kicker', 'headline', 'note'] },
		{ label: 'Figures', kinds: ['figure', 'meter', 'tags'] },
		{ label: 'Music', kinds: ['cover', 'shelf', 'now_playing', 'gig'] },
		{ label: 'Pieces', kinds: ['buttons', 'rule'] }
	];
	const ratios = RATIOS.map((ratio) => ({ value: ratio, label: RATIO_LABELS[ratio] }));

	function add(kind: VisualBlockKind) {
		if (draft.add(kind)) onadded?.();
	}

	function dragStart(event: DragEvent, kind: VisualBlockKind) {
		event.dataTransfer?.setData(BLOCK_DRAG, kind);
		if (event.dataTransfer) event.dataTransfer.effectAllowed = 'copy';
	}
</script>

<div class="dn-studio-add">
	{#each GROUPS as group (group.label)}
		<div>
			<p class="dn-studio-group">{group.label}</p>
			<div class="dn-studio-add__blocks">
				{#each group.kinds as kind (kind)}
					<Button
						variant="outline"
						size="xs"
						icon={Plus}
						draggable="true"
						ondragstart={(event: DragEvent) => dragStart(event, kind)}
						onclick={() => add(kind)}
					>
						{BLOCK_LABELS[kind]}
					</Button>
				{/each}
			</div>
		</div>
	{/each}
	<p class="dn-studio-hint">Click adds below the selected block. Drag places it.</p>

	<div class="dn-studio-add__bands">
		<p class="dn-studio-group">Bands</p>
		{#each draft.definition.bands as band, index (band.id)}
			{@const empty = band.columns.every((column) => column.blocks.length === 0)}
			<div class="dn-studio-add__band">
				<SelectField
					label="Band {index + 1}"
					size="sm"
					options={ratios}
					bind:value={() => band.ratio, (ratio: VisualBandRatio) => draft.ratio(index, ratio)}
				/>
				{#if draft.definition.bands.length > 1}
					<IconButton
						variant="ghost"
						size="sm"
						icon={Trash2}
						label="Remove band {index + 1}"
						disabled={!empty}
						onclick={() => draft.removeBand(index)}
					/>
				{/if}
			</div>
		{/each}
		<div>
			<Button
				variant="ghost"
				size="xs"
				icon={Plus}
				disabled={draft.definition.bands.length >= VISUAL_LIMITS.bands}
				onclick={() => draft.addBand()}
			>
				Add band
			</Button>
		</div>
	</div>
</div>

<style>
	.dn-studio-add {
		display: grid;
		gap: 1rem;
	}
	.dn-studio-add__blocks {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}
	.dn-studio-add__bands {
		display: grid;
		gap: 0.625rem;
		padding-top: 0.875rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-studio-add__band {
		display: flex;
		align-items: flex-end;
		gap: 0.5rem;
	}
	.dn-studio-add__band :global(> :first-child) {
		flex: 1 1 auto;
	}
</style>
