<script lang="ts">
	import { Copy, Play, Plus, Trash2 } from 'lucide-svelte';
	import ContextMenu, { type MenuItem } from './ContextMenu.svelte';
	import type { MenuPoint } from './menuTrigger';
	import Modal from './Modal.svelte';

	interface Props {
		trigger?: 'icon' | 'button' | 'text' | 'point';
		triggerVariant?: 'ghost' | 'neutral';
		label?: string;
		leadingDisabled?: boolean;
		middleDisabled?: boolean;
		allDisabled?: boolean;
		onaction?: (name: string) => void;
	}

	let {
		trigger = 'icon',
		triggerVariant = 'ghost',
		label = 'Track actions',
		leadingDisabled = false,
		middleDisabled = false,
		allDisabled = false,
		onaction
	}: Props = $props();

	let actionModalOpen = $state(false);
	let hostModalOpen = $state(false);
	let pointAt = $state<MenuPoint | null>(null);

	const items = $derived<MenuItem[]>([
		{
			label: 'Play next',
			icon: Play,
			disabled: allDisabled || leadingDisabled,
			onclick: () => onaction?.('play-next')
		},
		{
			label: 'Add to playlist',
			icon: Plus,
			disabled: allDisabled || middleDisabled,
			onclick: () => {
				onaction?.('open-modal');
				actionModalOpen = true;
			}
		},
		{
			label: 'Copy link',
			icon: Copy,
			disabled: allDisabled,
			onclick: () => onaction?.('copy-link')
		},
		{
			label: 'Remove',
			icon: Trash2,
			disabled: allDisabled,
			onclick: () => onaction?.('remove')
		}
	]);

	const modalItems = $derived<MenuItem[]>([
		{
			label: 'Inspect source',
			icon: Play,
			onclick: () => onaction?.('modal-inspect')
		},
		{
			label: 'Delete source',
			icon: Trash2,
			onclick: () => onaction?.('modal-delete')
		}
	]);
</script>

<div class="flex items-center gap-4 p-8">
	{#if trigger === 'point'}
		<button type="button" onclick={() => (pointAt = { x: 120, y: 120 })}>Open point menu</button>
		<ContextMenu trigger="point" {label} {items} at={pointAt} onclose={() => (pointAt = null)} />
	{:else}
		<ContextMenu {trigger} {triggerVariant} {label} {items} />
	{/if}

	<button type="button" onclick={() => (hostModalOpen = true)}>Open host modal</button>
	<button type="button">Outside control</button>
</div>

<Modal bind:open={actionModalOpen} title="Action dialog">
	<input aria-label="Playlist title" />
	{#snippet actions()}
		<button type="button" onclick={() => (actionModalOpen = false)}>Done</button>
	{/snippet}
</Modal>

<Modal bind:open={hostModalOpen} title="Host dialog">
	<p>Dialog body</p>
	<ContextMenu label="Dialog actions" items={modalItems} />
	{#snippet actions()}
		<button type="button" onclick={() => (hostModalOpen = false)}>Close dialog</button>
	{/snippet}
</Modal>
