<script lang="ts">
	import { Bell, Clock } from 'lucide-svelte';
	import { getFollowStatusQuery } from '$lib/features/following/queries/FollowQueries.svelte';
	import {
		createSetAutoDownloadMutation,
		createSetFollowMutation
	} from '$lib/features/following/queries/FollowMutations.svelte';
	import type { FollowStatus } from '$lib/features/following/queries/types';
	import Button, { type ButtonSize } from '$lib/ui/Button.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	interface Props {
		artistMbid: string;
		/** The artist's name, kept with a new follow. */
		artistName: string;
		/** The Follow button's size, to match the buttons beside it. */
		size?: ButtonSize;
	}

	let { artistMbid, artistName, size = 'sm' }: Props = $props();

	const NOT_FOLLOWING: FollowStatus = {
		followed: false,
		auto_download: false,
		auto_download_state: 'none'
	};

	const statusQuery = getFollowStatusQuery(() => artistMbid);
	const followMutation = createSetFollowMutation(
		() => artistMbid,
		() => artistName
	);
	const autoDownloadMutation = createSetAutoDownloadMutation(() => artistMbid);

	const status = $derived(statusQuery.data ?? NOT_FOLLOWING);
	const busy = $derived(
		statusQuery.isPending || followMutation.isPending || autoDownloadMutation.isPending
	);
	const declined = $derived(
		status.auto_download_state === 'rejected' || status.auto_download_state === 'revoked'
	);
</script>

<div class="flex flex-col gap-2">
	<Button
		variant="outline"
		active={status.followed}
		{size}
		class="w-fit"
		onclick={() => followMutation.mutate(!status.followed)}
		disabled={busy}
		aria-pressed={status.followed}
		aria-label={status.followed ? 'Following this artist, click to unfollow' : 'Follow this artist'}
	>
		<Bell class="h-4 w-4" fill={status.followed ? 'currentColor' : 'none'} aria-hidden="true" />
		{status.followed ? 'Following' : 'Follow'}
	</Button>

	{#if status.followed}
		<div class="flex flex-wrap items-center gap-2 pl-2">
			<ToggleRow
				leading
				label="Auto-download new releases"
				bind:checked={
					() => status.auto_download,
					(next) => {
						autoDownloadMutation.mutate(next);
					}
				}
				disabled={busy}
			/>

			{#if status.auto_download && status.auto_download_state === 'pending'}
				<StatusChip tone="warning" icon={Clock}>Pending admin approval</StatusChip>
			{:else if declined}
				<span class="text-xs text-muted">Approval declined</span>
			{/if}
		</div>
	{/if}
</div>
