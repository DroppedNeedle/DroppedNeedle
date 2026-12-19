<!--
	Add (or Ask, when the caller's adds wait) on a tile of an album the server
	holds but the caller lacks, by the copy's local id. Nothing downloads.
	Mounted only on such tiles, so a grid of albums carries no mutation per
	tile.
-->
<script lang="ts">
	import { Plus } from 'lucide-svelte';
	import { createAddToLibraryMutation } from '$lib/features/library/queries/LibraryPlaces.svelte';
	import Button from '$lib/ui/Button.svelte';
	import { addLabel, addWord } from '../state/place';

	interface Props {
		title: string;
		/** The local album the server holds. */
		albumId: string;
		/** Layout only: position. */
		class?: string;
	}

	let { title, albumId, class: className = '' }: Props = $props();

	const add = createAddToLibraryMutation();

	function press(event: MouseEvent) {
		event.stopPropagation();
		event.preventDefault();
		add.mutate([albumId]);
	}
</script>

<Button
	variant="primary"
	size="xs"
	icon={Plus}
	class={className}
	aria-label={addLabel(title)}
	loading={add.isPending}
	onclick={press}
>
	{addWord()}
</Button>
