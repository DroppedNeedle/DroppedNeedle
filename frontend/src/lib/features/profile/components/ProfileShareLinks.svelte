<!--
	The caller's share links, in Profile's Share links row: each link's name,
	how many songs, when it was made, when it stops opening and how often it
	was opened, with Copy/Send and Delete. Nothing shows to someone who may not
	share and has no link.
-->
<script lang="ts">
	import { Copy, Share2, Trash2 } from 'lucide-svelte';
	import {
		copyLink,
		createDeleteShareMutation,
		formatShareDate,
		getMySharesQuery,
		hasShareSheet,
		sendLink,
		shareTitle,
		shareUrl,
		type MyShare
	} from '$lib/features/profile/queries/shares.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';

	const sharesQuery = getMySharesQuery();
	const remove = createDeleteShareMutation();
	let pendingDelete = $state<MyShare | null>(null);

	const sheet = hasShareSheet();

	const songWord = (n: number) => (n === 1 ? ' song' : ' songs');

	async function confirmDelete() {
		const share = pendingDelete;
		if (!share) return;
		try {
			await remove.mutateAsync(share.id);
			toastStore.show({ message: 'Link deleted', type: 'success' });
		} catch (error) {
			toastStore.fromError(error, "Couldn't delete the link");
		}
		pendingDelete = null;
	}
</script>

<QueryBoundary
	query={sharesQuery}
	what="your share links"
	isEmpty={(data) => !data.can_share && data.shares.length === 0}
>
	{#snippet loading()}
		<!-- only those who may share are likely to have a box here -->
		{#if authStore.isTrusted}
			<div class="skeleton h-14 w-full rounded-lg"></div>
		{/if}
	{/snippet}
	{#snippet empty()}{/snippet}
	{#snippet children(data)}
		<div>
			<p class="mb-3 text-sm text-muted">
				Anyone with a link can play and save its songs until it expires.
			</p>

			{#if data.shares.length > 0}
				<div class="overflow-x-auto max-sm:overflow-visible">
					<table class="ca-table sl-table table table-sm">
						<thead>
							<tr>
								<th>Name</th>
								<th>Songs</th>
								<th>Made</th>
								<th>Until</th>
								<th>Opened</th>
								<th class="text-right"><span class="sr-only">Actions</span></th>
							</tr>
						</thead>
						<tbody>
							{#each data.shares as share (share.id)}
								<tr>
									<td class="sl-name max-w-48 truncate font-semibold" title={shareTitle(share)}>
										{shareTitle(share)}
									</td>
									<td class="sl-fact dn-stack-fact font-mono text-xs tabular-nums">
										{share.song_count}<span class="sm:hidden">
											{songWord(share.song_count)}
										</span>
									</td>
									<td class="sl-fact dn-stack-fact font-mono text-xs tabular-nums">
										<span class="sm:hidden">Made&nbsp;</span>{formatShareDate(share.created_at)}
									</td>
									<td class="sl-fact dn-stack-fact font-mono text-xs tabular-nums">
										<span class="sm:hidden">Until&nbsp;</span>{formatShareDate(share.expires_at)}
									</td>
									<td class="sl-fact dn-stack-fact font-mono text-xs tabular-nums">
										{share.visit_count}<span class="sm:hidden">&nbsp;opened</span>
									</td>
									<td class="sl-actions">
										<div class="flex justify-end gap-2 max-sm:justify-start">
											<Button
												variant="outline"
												size="xs"
												class="max-sm:min-h-11 [@media(pointer:coarse)]:min-h-11"
												icon={sheet ? Share2 : Copy}
												aria-label={`${sheet ? 'Send' : 'Copy'} the link to ${shareTitle(share)}`}
												onclick={() =>
													sheet
														? void sendLink(shareUrl(share), shareTitle(share))
														: void copyLink(shareUrl(share))}
											>
												{sheet ? 'Send' : 'Copy'}
											</Button>
											<Button
												variant="danger-outline"
												size="xs"
												class="max-sm:min-h-11 [@media(pointer:coarse)]:min-h-11"
												icon={Trash2}
												aria-label={`Delete the link to ${shareTitle(share)}`}
												onclick={() => (pendingDelete = share)}
											>
												Delete
											</Button>
										</div>
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{:else}
				<div class="rounded-lg border border-dashed border-edge p-5 text-center text-sm text-muted">
					No share links yet. Make one with Share link on a song, album or playlist.
				</div>
			{/if}
		</div>
	{/snippet}
</QueryBoundary>

<ConfirmDialog
	bind:open={
		() => pendingDelete !== null,
		(open) => {
			if (!open) pendingDelete = null;
		}
	}
	title={`Delete the link to "${pendingDelete ? shareTitle(pendingDelete) : ''}"?`}
	message="The link stops opening at once, for everyone you sent it to."
	confirmLabel="Delete"
	tone="danger"
	pending={remove.isPending}
	onconfirm={confirmDelete}
/>

<style>
	/* A phone stacks each link: its name, a line of facts, then its buttons. */
	@media (max-width: 639px) {
		.sl-table thead {
			display: none;
		}
		.sl-table,
		.sl-table tbody {
			display: block;
		}
		.sl-table tr {
			display: flex;
			flex-wrap: wrap;
			align-items: baseline;
			column-gap: 0.5rem;
			row-gap: 0.375rem;
			padding: 0.75rem 0;
			border-bottom: 1px solid var(--dn-line);
		}
		.sl-table tr:last-child {
			border-bottom: 0;
		}
		.sl-table td {
			display: block;
			padding: 0;
			border: 0;
		}
		.sl-table .sl-name {
			flex-basis: 100%;
			max-width: none;
		}
		.sl-table .sl-fact {
			color: var(--dn-muted);
		}
		.sl-table .sl-actions {
			flex-basis: 100%;
			padding-top: 0.25rem;
		}
	}
</style>
