<script lang="ts">
	import type { PluginSourceHealth } from '$lib/features/settings/queries/plugins/PluginSourceQueries.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		health: PluginSourceHealth;
	}

	let { health }: Props = $props();

	const looks: Record<
		PluginSourceHealth,
		{ label: string; tone: 'success' | 'warning' | 'error' | 'neutral' }
	> = {
		ok: { label: 'Healthy', tone: 'success' },
		degraded: { label: 'Restarting', tone: 'warning' },
		error: { label: 'Error', tone: 'error' },
		unknown: { label: 'Checking', tone: 'neutral' }
	};
	const look = $derived(looks[health]);
</script>

<StatusChip tone={look.tone} size="xs">{look.label}</StatusChip>
