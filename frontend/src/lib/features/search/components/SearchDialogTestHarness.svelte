<!-- Test harness pairing SearchDialog with a focusable opener, typing field, and global Cmd/Ctrl+K + / listener. -->
<script lang="ts">
	import { onMount } from 'svelte';
	import SearchDialog from './SearchDialog.svelte';
	import Input from '$lib/ui/Input.svelte';
	import { matchCommandSlipShortcut } from '$lib/shell/playerSession';
	import type { NavViewer } from '$lib/shell/navItems';

	interface Props {
		open?: boolean;
		viewer?: NavViewer;
	}

	let { open = $bindable(false), viewer }: Props = $props();

	onMount(() => {
		const onKeydown = (e: KeyboardEvent) => {
			const slip = matchCommandSlipShortcut(e, open);
			if (slip) {
				e.preventDefault();
				open = slip === 'open' ? true : !open;
			}
		};
		document.addEventListener('keydown', onKeydown);
		return () => document.removeEventListener('keydown', onKeydown);
	});
</script>

<div>
	<button type="button" onclick={() => (open = true)}>Open command slip</button>
	<Input label="Outside text input" />
	<SearchDialog bind:open {viewer} />
</div>
