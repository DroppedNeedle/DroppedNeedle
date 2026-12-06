<!--
	One card in the library: its name, its kind, whether this board holds
	it (and in how many spots), and Place, Edit, Export and Delete. A
	house copy carries the inverse tape. On a phone Export and Delete fold
	into the row's menu. A button that cannot be used says why as its title.
-->
<script lang="ts">
	import { Download, Pencil, Trash2 } from 'lucide-svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import Button from '$lib/ui/Button.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import type { CustomCardSummary } from '../queries/cards.svelte';
	import { KIND_WORDS } from './copy';

	interface Props {
		card: CustomCardSummary;
		/** Spots on the board being arranged. */
		spots: number;
		/** "On Home" or "On the house layout". */
		placedWord: string;
		/** Why it cannot be placed now, or nothing. */
		placeBlocked: string;
		/** Why it does not run here ("Code cards are off"), or nothing. */
		off: string;
		/** Edit is offered. */
		canEdit: boolean;
		/** Delete is offered. */
		canDelete: boolean;
		/** Export is offered. */
		canExport: boolean;
		onplace: () => void;
		onedit: () => void;
		onexport: () => void;
		ondelete: () => void;
	}

	let {
		card,
		spots,
		placedWord,
		placeBlocked,
		off,
		canEdit,
		canDelete,
		canExport,
		onplace,
		onedit,
		onexport,
		ondelete
	}: Props = $props();

	const phone = new MediaQuery('max-width: 639px');
	const more = $derived([
		...(canExport ? [{ label: 'Export', icon: Download, onclick: onexport }] : []),
		...(canDelete ? [{ label: 'Delete', icon: Trash2, onclick: ondelete }] : [])
	]);
</script>

<div class="dn-my-card">
	<span class="dn-my-card__name">
		<span class="dn-my-card__title">{card.title}</span>
		<span class="dn-my-card__state">
			<span class="dn-my-card__kind">{KIND_WORDS[card.kind]}</span>
			{#if card.scope === 'house'}
				<Tape look="inverse" size="sm">House copy</Tape>
			{/if}
			{#if off}
				<StatusChip size="xs">Off</StatusChip>
				<span>{off}</span>
			{:else if spots > 0}
				<StatusChip size="xs" tone="action">{placedWord}</StatusChip>
				{#if spots > 1}<span class="dn-my-card__spots">{spots} spots</span>{/if}
			{:else}
				<StatusChip size="xs">Not placed</StatusChip>
			{/if}
		</span>
	</span>
	<span class="dn-my-card__acts">
		<Button
			variant="outline"
			size="sm"
			disabled={Boolean(placeBlocked)}
			title={placeBlocked || undefined}
			onclick={onplace}
		>
			{spots > 0 ? 'Place again' : 'Place'}
		</Button>
		{#if canEdit}
			<Button variant="ghost" size="sm" icon={Pencil} onclick={onedit}>Edit</Button>
		{/if}
		{#if phone.current}
			{#if more.length}
				<ContextMenu items={more} label="More for {card.title}" />
			{/if}
		{:else}
			{#if canExport}
				<Button variant="ghost" size="sm" icon={Download} onclick={onexport}>Export</Button>
			{/if}
			{#if canDelete}
				<IconButton
					variant="danger-ghost"
					icon={Trash2}
					label="Delete {card.title}"
					onclick={ondelete}
				/>
			{/if}
		{/if}
	</span>
</div>

<style>
	.dn-my-card {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem 0.75rem;
		min-height: 3rem;
		padding: 0.5rem 0;
		border-bottom: 1px solid var(--dn-line);
	}
	.dn-my-card__name {
		display: grid;
		gap: 0.25rem;
		flex: 1 1 12rem;
		min-width: 0;
	}
	.dn-my-card__title {
		overflow: hidden;
		font-weight: 600;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-my-card__state {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.375rem;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	.dn-my-card__kind {
		padding: 0 0.3125rem;
		border: 1px solid var(--dn-line);
		border-radius: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 700;
		letter-spacing: 0.1em;
		text-transform: uppercase;
	}
	.dn-my-card__spots {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.06em;
		text-transform: uppercase;
	}
	.dn-my-card__acts {
		display: flex;
		flex: none;
		align-items: center;
		gap: 0.25rem;
	}
</style>
