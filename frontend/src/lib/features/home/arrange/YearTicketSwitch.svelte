<!--
	The year ticket's switch, in Home's header while Home is arranged: the
	ticket shows in the header when your year in review is ready.
-->
<script lang="ts">
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import type { HomeArrangeSession } from './session.svelte';

	let { session }: { session: HomeArrangeSession } = $props();
</script>

<ToggleRow
	leading
	label="Year ticket"
	bind:checked={() => session.showYear, (show: boolean) => session.setYear(show)}
/>
