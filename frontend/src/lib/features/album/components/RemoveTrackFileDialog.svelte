<script lang="ts">
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';

	interface Props {
		trackTitle: string;
		removing: boolean;
		/** The error asked whether to remove it for everyone, which Remove now does. */
		forEveryone?: boolean;
		onconfirm: () => void | Promise<void>;
		onclose: () => void;
	}

	let { trackTitle, removing, forEveryone = false, onconfirm, onclose }: Props = $props();

	let open = $state(true);
</script>

<ConfirmDialog
	bind:open
	title={forEveryone ? 'Remove for everyone?' : 'Remove File'}
	confirmLabel={forEveryone ? 'Remove for everyone' : 'Remove'}
	tone="danger"
	paper
	pending={removing}
	{onconfirm}
	oncancel={onclose}
>
	<p class="text-muted">
		{#if forEveryone}
			Remove <span class="font-semibold text-base-content">{trackTitle}</span> from the server for everyone?
			Its file goes to the recycle bin. Put it back from the album page.
		{:else}
			Remove <span class="font-semibold text-base-content">{trackTitle}</span> from your library? Its
			file goes to the recycle bin. Put it back from the album page.
		{/if}
	</p>
</ConfirmDialog>
