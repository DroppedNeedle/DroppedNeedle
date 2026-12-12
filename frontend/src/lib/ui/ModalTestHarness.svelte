<script lang="ts">
	import Modal from './Modal.svelte';

	interface Props {
		dismissible?: boolean;
		size?: 'md' | 'sheet' | 'story';
		description?: string;
		onclose?: () => void;
		onrequestclose?: () => void;
	}

	let { dismissible = true, size = 'md', description, onclose, onrequestclose }: Props = $props();

	let open = $state(false);
	let mounted = $state(true);
	let opens = $state(true);
</script>

<div role="dialog" aria-label="Drawer" tabindex="-1">
	{#if opens}
		<button type="button" onclick={() => (open = true)}>Open settings</button>
	{/if}
</div>
<p>{open ? 'Dialog is open' : 'Dialog is closed'}</p>

{#if mounted}
	<Modal
		bind:open
		title="Rename playlist"
		{size}
		{description}
		{dismissible}
		{onclose}
		{onrequestclose}
	>
		<input aria-label="Playlist name" />
		{#snippet actions()}
			<button type="button" onclick={() => (open = false)}>Cancel</button>
			<button type="button" onclick={() => (mounted = false)}>Remove dialog</button>
			<button type="button" onclick={() => (mounted = opens = false)}>Remove both</button>
		{/snippet}
	</Modal>
{/if}
