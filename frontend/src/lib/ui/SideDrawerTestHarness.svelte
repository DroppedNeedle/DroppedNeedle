<script lang="ts">
	import Modal from './Modal.svelte';
	import SideDrawer from './SideDrawer.svelte';

	interface Props {
		empty?: boolean;
		onclose?: () => void;
	}

	let { empty = false, onclose }: Props = $props();

	let open = $state(false);
	let modalOpen = $state(false);
	let showOpener = $state(true);
</script>

<div class="flex items-center gap-3 p-4">
	{#if showOpener}
		<button type="button" onclick={() => (open = true)}>Open drawer</button>
	{/if}
	<button type="button">Background button</button>
</div>

<SideDrawer
	bind:open
	label="Track inspector"
	closeLabel="Close track inspector"
	onclose={() => onclose?.()}
>
	<div class="flex flex-col gap-3 p-4">
		{#if empty}
			<p>Read-only details</p>
		{:else}
			<button type="button" class="hidden">Hidden display button</button>
			<button type="button" hidden>Hidden attr button</button>
			<div inert>
				<button type="button">Inert button</button>
			</div>
			<input type="hidden" value="secret" />
			<textarea aria-label="Notes"></textarea>
			<div tabindex="0" role="button">Custom focusable</div>
			<button type="button" onclick={() => (modalOpen = true)}>Open nested modal</button>
			<button
				type="button"
				onclick={() => {
					showOpener = false;
					open = false;
				}}
			>
				Close without opener
			</button>
			<details>
				<summary>Technical details</summary>
				<p>Codec metadata</p>
			</details>
		{/if}
	</div>
</SideDrawer>

<Modal bind:open={modalOpen} title="Confirm undo">
	<input aria-label="Reason" />
	{#snippet actions()}
		<button type="button" onclick={() => (modalOpen = false)}>Cancel</button>
	{/snippet}
</Modal>
