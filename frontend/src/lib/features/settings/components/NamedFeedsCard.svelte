<!--
	Named read-only feeds, under Code cards on Settings > Home and look: the fixed
	addresses Code cards read by name with dn.feed, each saved on its own.
	A table on a wider screen and stacked rows on a phone: the name (a lock
	where it sends a secret header) and address, type, cache time, who may
	read it, how its last read went and how many cards name it. Add feed and
	Edit open the form inline, asking first while another has unsaved edits;
	Remove asks first, saying how many cards read the feed. While code cards are off the feeds are kept, and the card says
	so.
-->
<script lang="ts">
	import { Lock, Pencil, Plus } from 'lucide-svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { getCustomCardsSettingsQuery } from '$lib/features/cards/queries/cards.svelte';
	import {
		createDeleteCardFeedMutation,
		getAdminCardFeedsQuery,
		type CardFeedAdminView
	} from '$lib/features/settings/queries/cardFeeds.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { confirmDiscard } from '$lib/ui/settingsSection.svelte';
	import NamedFeedForm from './NamedFeedForm.svelte';
	import { cacheText, feedHealth, removeFeedLine, usedByText } from './customCards';

	const MAX_FEEDS = 32;
	// the open form for Add feed: not a slug, which may be any lowercase word
	const NEW = '__new__';
	const feeds = getAdminCardFeedsQuery(() => true);
	const policy = getCustomCardsSettingsQuery(() => true);
	const remove = createDeleteCardFeedMutation();
	const phone = new MediaQuery('max-width: 767px');

	/** The feed whose form is open, or `NEW` for Add feed. */
	let open = $state<string | null>(null);
	let openForm = $state<NamedFeedForm>();

	/** Opens another feed's form, asking first when the open one has edits. */
	function openFeed(next: string) {
		if (openForm) confirmDiscard([openForm.form], () => (open = next));
		else open = next;
	}
	let removing = $state<CardFeedAdminView | null>(null);

	const off = $derived(policy.data?.code_cards_policy === 'off');
	const host = (address: string) => address.replace(/^https?:\/\//i, '');

	function saved(feed: CardFeedAdminView) {
		open = null;
		toastStore.show({ message: `${feed.slug} saved`, type: 'success' });
	}

	async function confirmRemove() {
		const feed = removing;
		if (!feed) return;
		await remove.mutateAsync(feed.slug);
		open = null;
		toastStore.show({ message: `${feed.slug} removed`, type: 'success' });
	}
</script>

{#snippet health(feed: CardFeedAdminView)}
	{@const state = feedHealth(feed)}
	<StatusChip size="xs" tone={state.tone}>{state.text}</StatusChip>
{/snippet}

{#snippet name(feed: CardFeedAdminView)}
	<span class="dn-feeds__name">
		{feed.slug}
		{#if feed.has_secret_header}
			<Lock class="size-3.5 shrink-0" role="img" aria-label="Has a secret header" />
		{/if}
	</span>
	<span class="dn-feeds__address" title={feed.url}>{host(feed.url)}</span>
{/snippet}

{#snippet form(feed: CardFeedAdminView | null, taken: string[])}
	<NamedFeedForm
		bind:this={openForm}
		{feed}
		{taken}
		onsaved={saved}
		oncancel={() => (open = null)}
		onremove={feed ? () => (removing = feed) : undefined}
	/>
{/snippet}

<section class="border-t border-line pt-4">
	<div class="dn-feeds__head">
		<h4 class="dn-set-kicker">Named feeds</h4>
		{#if feeds.data}
			<span class="dn-feeds__count">{feeds.data.feeds.length} of {MAX_FEEDS}</span>
		{/if}
	</div>
	<p class="text-sm text-muted">
		Fixed addresses Code cards read by name. Each feed saves on its own.
	</p>
	{#if off}
		<p class="dn-feeds__kept">Code cards are off. Feeds are kept.</p>
	{/if}
	<QueryBoundary query={feeds} what="the named feeds">
		{#snippet children(answer)}
			{@const taken = answer.feeds.map((feed) => feed.slug)}
			<div class="mt-4 space-y-3">
				{#if answer.feeds.length === 0}
					<p class="text-sm text-muted">No feeds yet.</p>
				{:else if phone.current}
					<ul class="dn-feeds__list">
						{#each answer.feeds as feed (feed.slug)}
							<li>
								{#if open === feed.slug}
									{@render form(feed, taken)}
								{:else}
									<div class="dn-feeds__row">
										<span class="dn-feeds__cell">
											{@render name(feed)}
											<span class="dn-feeds__facts">
												{feed.format.toUpperCase()}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{cacheText(feed.cache_ttl_seconds)}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{feed.allow_members ? 'Everyone' : 'Admins'}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{usedByText(feed.used_by_cards)}
											</span>
											<span>{@render health(feed)}</span>
										</span>
										<Button
											variant="ghost"
											size="sm"
											icon={Pencil}
											aria-label="Edit {feed.slug}"
											onclick={() => openFeed(feed.slug)}
										>
											Edit
										</Button>
									</div>
								{/if}
							</li>
						{/each}
					</ul>
				{:else}
					<div class="overflow-x-auto">
						<table class="dn-feeds__table">
							<thead>
								<tr>
									<th scope="col">Name</th>
									<th scope="col">Type</th>
									<th scope="col">Cache</th>
									<th scope="col">Who</th>
									<th scope="col">Status</th>
									<th scope="col">Used by</th>
									<th scope="col"><span class="sr-only">Edit</span></th>
								</tr>
							</thead>
							<tbody>
								{#each answer.feeds as feed (feed.slug)}
									{#if open === feed.slug}
										<tr>
											<td colspan="7">{@render form(feed, taken)}</td>
										</tr>
									{:else}
										<tr>
											<td><span class="dn-feeds__cell">{@render name(feed)}</span></td>
											<td class="dn-feeds__mono">{feed.format.toUpperCase()}</td>
											<td class="dn-feeds__mono">{cacheText(feed.cache_ttl_seconds)}</td>
											<td>{feed.allow_members ? 'Everyone' : 'Admins'}</td>
											<td>{@render health(feed)}</td>
											<td class="dn-feeds__mono">{usedByText(feed.used_by_cards)}</td>
											<td class="dn-feeds__edit">
												<Button
													variant="ghost"
													size="sm"
													icon={Pencil}
													aria-label="Edit {feed.slug}"
													onclick={() => openFeed(feed.slug)}
												>
													Edit
												</Button>
											</td>
										</tr>
									{/if}
								{/each}
							</tbody>
						</table>
					</div>
				{/if}
				{#if open === NEW}
					{@render form(null, taken)}
				{:else}
					<Button
						variant="outline"
						size="sm"
						icon={Plus}
						disabled={answer.feeds.length >= MAX_FEEDS}
						title={answer.feeds.length >= MAX_FEEDS
							? `${MAX_FEEDS} of ${MAX_FEEDS} feeds. Remove one to add another.`
							: undefined}
						onclick={() => openFeed(NEW)}
					>
						Add feed
					</Button>
				{/if}
			</div>
		{/snippet}
	</QueryBoundary>
</section>

<ConfirmDialog
	bind:open={
		() => removing !== null,
		(shown: boolean) => {
			if (!shown) removing = null;
		}
	}
	title="Remove {removing?.slug ?? 'this feed'}?"
	message={removeFeedLine(removing?.used_by_cards ?? 0)}
	confirmLabel="Remove feed"
	tone="danger"
	pending={remove.isPending}
	onconfirm={confirmRemove}
/>

<style>
	.dn-feeds__head {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.75rem;
	}
	.dn-feeds__count {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-feeds__kept {
		margin-top: 0.75rem;
		padding: 0.625rem 0.75rem;
		border: 1px dashed var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	.dn-feeds__table {
		width: 100%;
		border-collapse: collapse;
		font-size: 0.875rem;
	}
	.dn-feeds__table th {
		padding: 0.375rem 0.5rem;
		border-bottom: 1px solid var(--dn-line);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.1em;
		text-align: left;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-feeds__table td {
		padding: 0.5rem;
		border-bottom: 1px solid var(--dn-line);
		vertical-align: middle;
	}
	.dn-feeds__mono {
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
	}
	.dn-feeds__edit {
		text-align: right;
	}
	.dn-feeds__cell {
		display: grid;
		gap: 0.125rem;
		min-width: 0;
	}
	.dn-feeds__name {
		overflow-wrap: anywhere;
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
	}
	.dn-feeds__address {
		max-width: 22rem;
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-feeds__list {
		display: grid;
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.dn-feeds__row {
		display: flex;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.75rem;
		padding: 0.625rem 0;
		border-bottom: 1px solid var(--dn-line);
	}
	.dn-feeds__facts {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.04em;
		color: var(--dn-muted);
	}
</style>
