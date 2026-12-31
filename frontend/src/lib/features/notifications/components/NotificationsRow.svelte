<!--
	Profile > Linked accounts > Notifications: folded SettingsRow header showing
	the caller's channels and delivery health, delegating the expanded editor and
	guardUnsaved hook to NotificationsRowBody.
-->
<script lang="ts">
	import { getMyNotificationsQuery } from '$lib/features/notifications/queries/notifications.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import NotificationsRowBody from './NotificationsRowBody.svelte';
	import { targetNeedsAttention } from './deliveryWords';

	const query = getMyNotificationsQuery();

	const activeEventsCount = $derived.by(() => {
		const ev = query.data?.events;
		if (!ev) return 0;
		return [
			ev.request_ready,
			ev.request_failed,
			ev.request_decided,
			ev.wanted_arrived,
			ev.follow_release_queued,
			ev.follow_release_out
		].filter(Boolean).length;
	});

	const needsAttention = $derived.by(() => {
		const d = query.data;
		if (!d) return false;
		return (
			(d.ntfy.configured && targetNeedsAttention(d.ntfy)) ||
			(d.discord.configured && targetNeedsAttention(d.discord))
		);
	});

	const rowChip = $derived.by(() => {
		const d = query.data;
		if (!d) return query.isError ? ({ label: 'Not loaded', tone: 'error' } as const) : null;
		if (!d.available) return { label: 'Off on this server', tone: 'neutral' } as const;
		if (needsAttention) return { label: 'Needs you', tone: 'warning' } as const;
		if (d.has_targets) return { label: 'On', tone: 'success' } as const;
		return { label: 'Not set up', tone: 'neutral' } as const;
	});

	const foldedChannels = $derived.by(() => {
		const d = query.data;
		if (!d || !d.has_targets) return undefined;
		const names: string[] = [];
		if (d.ntfy.configured) names.push('ntfy');
		if (d.discord.configured) names.push('Discord');
		return names.join(' & ');
	});
</script>

<SettingsRow block="my-notifications" chip={rowChip}>
	{#snippet value()}
		{#if !query.data}
			<SettingsValue loading={!query.isError} failed={query.isError} />
		{:else if foldedChannels}
			<SettingsValue
				text={foldedChannels}
				quiet={needsAttention ? 'check delivery status' : `${activeEventsCount} of 5 events`}
			/>
		{:else}
			<SettingsValue quiet="ntfy and Discord alerts for your requests" />
		{/if}
	{/snippet}

	<QueryBoundary {query} what="your notification settings">
		{#snippet children(data)}
			<NotificationsRowBody {data} />
		{/snippet}
	</QueryBoundary>
</SettingsRow>
