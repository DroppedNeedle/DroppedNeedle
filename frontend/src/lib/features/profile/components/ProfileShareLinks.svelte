<!--
	The caller's share links: each one's first song, how many songs, when it
	stops opening and how often it was opened, with Copy and Delete. Shown
	once the caller may share or still has a link.
-->
<script lang="ts">
	import { Copy, Trash2 } from 'lucide-svelte';
	import {
		createDeleteShareMutation,
		getMySharesQuery,
		sendLink,
		shareUrl,
		type MyShare
	} from '$lib/features/profile/queries/shares.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';

	const sharesQuery = getMySharesQuery();
	const remove = createDeleteShareMutation();
	let pendingDelete = $state<MyShare | null>(null);

	const shares = $derived(sharesQuery.data?.shares ?? []);
	const shown = $derived(sharesQuery.data?.can_share === true || shares.length > 0);

	const day = (ms: number) => new Date(ms).toLocaleDateString();
	const songs = (n: number) => `${n} ${n === 1 ? 'song' : 'songs'}`;

	async function confirmDelete() {
		const share = pendingDelete;
		if (!share) return;
		try {
			await remove.mutateAsync(share.id);
			toastStore.show({ message: 'Link deleted', type: 'success' });
		} catch {
			toastStore.show({ message: "Couldn't delete the link", type: 'error' });
		}
		pendingDelete = null;
	}
</script>

{#if shown}
	<section class="sl" aria-label="Share links">
		<h3 class="sl-title">Share links</h3>
		<p class="text-sm text-muted">
			Links you made with Share link on a song, album or playlist. Anyone with one can play and save
			its songs until it expires
			{#if sharesQuery.data}(at most {sharesQuery.data.max_days} days){/if}.
		</p>
		{#if shares.length === 0}
			<p class="text-sm text-muted">No share links yet.</p>
		{:else}
			<ul class="sl-list">
				{#each shares as share (share.id)}
					<li class="sl-row">
						<div class="min-w-0">
							<p class="truncate font-semibold">{share.title || 'Shared songs'}</p>
							<p class="font-mono text-xs text-muted">
								{songs(share.song_count)} · until {day(share.expires_at)} · opened {share.visit_count}
								{share.visit_count === 1 ? 'time' : 'times'}
							</p>
						</div>
						<div class="flex shrink-0 gap-2">
							<Button
								variant="outline"
								size="xs"
								icon={Copy}
								aria-label={`Send the link to ${share.title}`}
								onclick={() => void sendLink(shareUrl(share), share.title)}
							>
								Send
							</Button>
							<Button
								variant="outline"
								size="xs"
								icon={Trash2}
								aria-label={`Delete the link to ${share.title}`}
								onclick={() => (pendingDelete = share)}
							>
								Delete
							</Button>
						</div>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
{/if}

<ConfirmDialog
	bind:open={
		() => pendingDelete !== null,
		(open) => {
			if (!open) pendingDelete = null;
		}
	}
	title={`Delete the link to "${pendingDelete?.title ?? ''}"?`}
	message="The link stops opening at once, for everyone you sent it to."
	confirmLabel="Delete"
	tone="danger"
	pending={remove.isPending}
	onconfirm={confirmDelete}
/>

<style>
	.sl {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		margin-top: 1.5rem;
	}
	.sl-title {
		font-weight: 700;
	}
	.sl-list {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}
	.sl-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 1rem;
	}
</style>
