<!--
	Card: the card's title, its stock (Paper and Torn are off while the proof
	is at Full), its band/column layout, its sources as sentences with Remove
	and Add source, the size it is placed at, and Open as code, which makes a
	Code card copy and leaves this card as it is.
-->
<script lang="ts">
	import { Code, Plus, Trash2 } from 'lucide-svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import type { CardStock } from '../queries/cards.svelte';
	import {
		RATIOS,
		VISUAL_LIMITS,
		allowsFull,
		sourceLetter,
		type VisualBandRatio
	} from '../visual/document';
	import type { StudioChoices } from './choices.svelte';
	import SourceSentence from './SourceSentence.svelte';
	import { RATIO_LABELS, type StudioDraft } from './studio.svelte';
	import { NEEDS_TITLE } from './copy';

	interface Props {
		draft: StudioDraft;
		choices: StudioChoices;
		house: boolean;
		/** The proof shows the card at full width, where paper stock is off. */
		full: boolean;
		/** "Adds at 1/2 · 1 row". */
		sizeLine: string;
		/** Open as code, when Code cards are on for this viewer. */
		openCode: { busy: boolean; blocked: boolean; run: () => Promise<void> } | null;
	}

	let { draft, choices, house, full, sizeLine, openCode }: Props = $props();

	const TITLE_MAX = 60;
	const PAPER_OFF = 'Full-width paper competes with Your Music.';
	const ratios = RATIOS.map((ratio) => ({ value: ratio, label: RATIO_LABELS[ratio] }));
	const stocks = $derived(
		(
			[
				{ value: 'plain', label: 'Plain' },
				{ value: 'bordered', label: 'Bordered' },
				{ value: 'paper', label: 'Paper' },
				{ value: 'torn', label: 'Torn' }
			] as { value: CardStock; label: string }[]
		).map((stock) => ({ ...stock, disabled: full && !allowsFull(stock.value) }))
	);
</script>

<div class="dn-studio-card">
	<TextField
		label="Title"
		maxlength={TITLE_MAX}
		error={draft.title.trim() ? null : NEEDS_TITLE}
		bind:value={draft.title}
	/>
	<SelectField
		label="Stock"
		size="sm"
		options={stocks}
		help={full ? `Paper and Torn are off at Full. ${PAPER_OFF}` : undefined}
		bind:value={draft.stock}
	/>

	<div class="dn-studio-card__section">
		<p class="dn-studio-group">Bands</p>
		{#each draft.definition.bands as band, index (band.id)}
			{@const empty = band.columns.every((column) => column.blocks.length === 0)}
			<div class="dn-studio-card__band">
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

	<div class="dn-studio-card__section">
		<p class="dn-studio-group">Sources</p>
		{#each draft.definition.sources as source (source.id)}
			<div class="dn-studio-card__source">
				<SourceSentence {draft} {source} {choices} {house} />
				<IconButton
					variant="ghost"
					size="sm"
					icon={Trash2}
					label="Remove source {sourceLetter(source.id)}"
					onclick={() => draft.dropSource(source.id)}
				/>
			</div>
		{:else}
			<p class="dn-studio-hint">No sources. Its words are all fixed.</p>
		{/each}
		<div>
			<Button
				variant="ghost"
				size="xs"
				icon={Plus}
				disabled={draft.definition.sources.length >= VISUAL_LIMITS.sources}
				onclick={() => draft.addSource('albums')}
			>
				Add source
			</Button>
		</div>
	</div>

	<p class="dn-studio-hint">{sizeLine}, as the proof shows.</p>

	{#if openCode}
		<div class="dn-studio-card__code">
			<AsyncButton
				variant="outline"
				size="sm"
				icon={Code}
				pending={openCode.busy}
				disabled={openCode.blocked}
				onclick={openCode.run}
			>
				Open as code
			</AsyncButton>
			<p class="dn-studio-hint">Makes a Code card copy. This card stays.</p>
		</div>
	{/if}
</div>

<style>
	.dn-studio-card {
		display: grid;
		gap: 1rem;
	}
	.dn-studio-card__section {
		display: grid;
		gap: 0.625rem;
		padding-top: 0.875rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-studio-card__band {
		display: flex;
		align-items: flex-end;
		gap: 0.5rem;
	}
	.dn-studio-card__band :global(> :first-child) {
		flex: 1 1 auto;
	}
	.dn-studio-card__source {
		display: flex;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.5rem;
	}
	.dn-studio-card__code {
		display: grid;
		justify-items: start;
		gap: 0.375rem;
		padding-top: 0.875rem;
		border-top: 1px solid var(--dn-line);
	}
</style>
