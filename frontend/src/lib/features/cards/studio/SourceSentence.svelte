<!--
	One source as a sentence: "A  Show [1] [albums from my library] ·
	genre [Jazz] · rated [5 stars] · order [shuffled] · changes [each day]".
	Each bracket is a chip that opens a short list of what the library holds,
	so no value is typed and none can be wrong. A house card is not offered
	a person's smart playlists.
-->
<script lang="ts">
	import Button from '$lib/ui/Button.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import SpotArtistField from '../make/SpotArtistField.svelte';
	import { sourceLetter, type VisualSource } from '../visual/document';
	import {
		CHANGES_CHOICES,
		CHIP_LEADS,
		COUNT_CHOICES,
		KINDS,
		KIND_LABELS,
		ONLY_CHOICES,
		ORDER_CHOICES,
		RATED_CHOICES,
		chipLabel,
		chipsOf,
		isCounted,
		kindOf,
		type ChipId,
		type ChipOption
	} from '../visual/sources';
	import type { StudioChoices } from './choices.svelte';
	import type { StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		source: VisualSource;
		choices: StudioChoices;
		/** A house card: a person's own lists can't be read. */
		house: boolean;
	}

	let { draft, source, choices, house }: Props = $props();

	const kind = $derived(kindOf(source.read));
	const chips = $derived(kind ? chipsOf(kind, source.params ?? {}) : []);
	const letter = $derived(sourceLetter(source.id));

	function optionsFor(chip: ChipId): readonly ChipOption[] {
		switch (chip) {
			case 'count':
				return COUNT_CHOICES.map((count) => ({ value: String(count), label: String(count) }));
			case 'genre':
				return [{ value: '', label: 'any' }, ...choices.genres];
			case 'decade':
				return [{ value: '', label: 'any' }, ...choices.decades];
			case 'format':
				return [
					{ value: '', label: 'any' },
					{ value: 'lossless', label: 'lossless' },
					...choices.formats
				];
			case 'rated':
				return RATED_CHOICES;
			case 'only':
				return ONLY_CHOICES;
			case 'order':
				return (kind ? ORDER_CHOICES[kind] : undefined) ?? [];
			case 'changes':
				return CHANGES_CHOICES;
			case 'smart':
				return choices.smartLists;
			default:
				return [];
		}
	}

	function current(chip: ChipId): string {
		const params = source.params ?? {};
		switch (chip) {
			case 'count':
				return String(params.limit ?? 1);
			case 'genre':
				return typeof params.genre === 'string' ? params.genre : '';
			case 'decade':
				return params.decade !== undefined ? String(params.decade) : '';
			case 'format':
				return params.lossless === true ? 'lossless' : String(params.format ?? '');
			case 'rated':
				return params.rating !== undefined ? String(params.rating) : '';
			case 'only':
				return params.favorites === true ? 'favorites' : '';
			case 'order':
				return String(params.sort ?? '');
			case 'changes':
				return String(params.changes ?? '');
			case 'smart':
				return String(params.playlist_id ?? '');
			default:
				return '';
		}
	}

	function pick(chip: ChipId, option: ChipOption, close: () => void) {
		if (chip === 'smart') draft.setList(source.id, option.value, option.label);
		else draft.setChip(source.id, chip, option.value, option.label);
		close();
	}

	const kindChoices = $derived(
		KINDS.map((each) => ({
			kind: each,
			label: KIND_LABELS[each],
			off: house && each === 'smart_playlist'
		}))
	);
</script>

{#snippet list(chip: ChipId, close: () => void)}
	{@const options = optionsFor(chip)}
	<div class="dn-sentence__list" role="group" aria-label={CHIP_LEADS[chip]}>
		{#each options as option (option.value)}
			<Button
				variant="ghost"
				size="sm"
				active={current(chip) === option.value}
				aria-pressed={current(chip) === option.value}
				onclick={() => pick(chip, option, close)}
			>
				{option.label}
			</Button>
		{:else}
			<p class="text-sm text-muted">Nothing in the library to pick yet.</p>
		{/each}
	</div>
{/snippet}

<div class="dn-sentence">
	<span class="dn-sentence__letter" aria-hidden="true">{letter}</span>
	<span class="dn-sentence__words">
		<span class="dn-sentence__lead">Show</span>
		{#if kind && isCounted(kind)}
			<Popover
				label={chipLabel('count', source)}
				title="How many"
				size="xs"
				caret
				align="start"
				class="dn-sentence__chip"
			>
				{#snippet children(close)}{@render list('count', close)}{/snippet}
			</Popover>
		{/if}
		<Popover
			label={kind ? KIND_LABELS[kind] : source.read}
			title="What source {letter} shows"
			size="xs"
			caret
			align="start"
			class="dn-sentence__chip"
		>
			{#snippet children(close)}
				<div class="dn-sentence__list" role="group" aria-label="What it shows">
					{#each kindChoices as each (each.kind)}
						<Button
							variant="ghost"
							size="sm"
							active={kind === each.kind}
							aria-pressed={kind === each.kind}
							disabled={each.off}
							title={each.off
								? 'Smart playlists are personal. House cards cannot read them.'
								: undefined}
							onclick={() => {
								close();
								if (kind !== each.kind) draft.setSourceKind(source.id, each.kind);
							}}
						>
							{each.label}
						</Button>
					{/each}
				</div>
			{/snippet}
		</Popover>
		{#each chips as chip (chip)}
			<span class="dn-sentence__dot" aria-hidden="true">·</span>
			<span class="dn-sentence__lead">{CHIP_LEADS[chip]}</span>
			<Popover
				label={chipLabel(chip, source)}
				title="Source {letter}: {CHIP_LEADS[chip]}"
				size="xs"
				caret
				align="start"
				class="dn-sentence__chip"
			>
				{#snippet children(close)}
					{#if chip === 'artist'}
						<SpotArtistField
							label="Artist"
							value={typeof source.params?.artist_id === 'string' ? source.params.artist_id : ''}
							onchange={(id, name) => {
								draft.setArtist(source.id, id, name);
								if (id) close();
							}}
						/>
					{:else}
						{@render list(chip, close)}
					{/if}
				{/snippet}
			</Popover>
		{/each}
	</span>
</div>

<style>
	.dn-sentence {
		display: flex;
		align-items: flex-start;
		gap: 0.625rem;
	}
	.dn-sentence__letter {
		display: inline-grid;
		place-items: center;
		width: 1.5rem;
		height: 1.5rem;
		flex-shrink: 0;
		border: 1px solid var(--dn-edge);
		border-radius: 999px;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
	}
	.dn-sentence__words {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.375rem;
		min-width: 0;
		font-size: 0.875rem;
	}
	.dn-sentence__lead {
		color: var(--dn-muted);
	}
	.dn-sentence__dot {
		color: var(--dn-muted);
	}
	.dn-sentence__list {
		display: grid;
		gap: 0.125rem;
		max-height: 16rem;
		overflow-y: auto;
		justify-items: start;
	}
</style>
