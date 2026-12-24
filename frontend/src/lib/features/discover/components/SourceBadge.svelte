<!-- Where a shelf's picks come from: an acid label for an outside source, a plain one for the library. -->
<script lang="ts">
	import type { components } from '$lib/api/v3/openapi';
	import ListenBrainzIcon from '$lib/media/icons/ListenBrainzIcon.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		source?: components['schemas']['ShelfSource'];
	}

	let { source }: Props = $props();
</script>

{#if source === 'listenbrainz'}
	<StatusChip tone="action" size="xs" icon={ListenBrainzIcon}>ListenBrainz</StatusChip>
{:else if source === 'library' || source === 'local'}
	<StatusChip size="xs">{source}</StatusChip>
{:else if source}
	<StatusChip tone="action" size="xs">{source}</StatusChip>
{/if}
