<!-- The Jam in the player's own drawer, in place of its queue: on every page of the host's, and for a member who listens along. -->
<script lang="ts">
	import { currentJam } from '../queries/jam.svelte';
	import JamPanel from './JamPanel.svelte';

	const jam = $derived(currentJam());
</script>

{#if jam}<JamPanel {jam} />{/if}
