<script lang="ts">
	import { onMount } from 'svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { RotateCcw } from 'lucide-svelte';
	import type { WantedRetryingItem } from '$lib/features/requests/queries/wanted.svelte';
	import { nowSeconds, startSharedClock } from '$lib/stores/clock.svelte';
	import Button from '$lib/ui/Button.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import RequestRow from './RequestRow.svelte';
	import { formatEta } from './requestItems';

	interface Props {
		item: WantedRetryingItem;
		ownerName?: string;
	}

	let { item, ownerName }: Props = $props();

	onMount(() => startSharedClock());

	const nextTryLabel = $derived(
		item.next_retry_at == null ? null : formatEta(item.next_retry_at - nowSeconds())
	);
	const attempt = $derived(Math.min(item.retry_count + 1, item.max_attempts));
	const canReviewHeld = $derived(item.waiting_on_held && item.held_entry_id != null);
</script>

{#snippet cover()}
	<AlbumImage
		mbid={item.musicbrainz_id}
		customUrl={item.cover_url ?? null}
		alt={item.album_title}
		size="sm"
		rounded="none"
		className="w-full h-full"
	/>
{/snippet}

{#snippet aside()}
	{#if canReviewHeld}
		<Button
			variant="warning-outline"
			size="display-sm"
			class="max-sm:min-h-11"
			href={withBasePath(`/downloads?held=${item.held_entry_id}#queue-to-decide`)}
		>
			Review held copy
		</Button>
	{:else}
		<Button
			variant="outline"
			size="display-sm"
			class="max-sm:min-h-11"
			href={withBasePath('/downloads')}
		>
			Manage in Downloads
		</Button>
	{/if}
{/snippet}

<!-- Read-only: this album is still the retry ladder's job (managed from the
     downloads queue); the watcher takes over here once the ladder exhausts.
     While a copy of it is held, the ladder waits for that copy's review:
     its owner or an admin can open the entry, a co-requester sees why. -->
<RequestRow {cover} {aside} tone={canReviewHeld ? 'warning' : null}>
	<div class="rq-head">
		<a
			href={withBasePath(`/album/${item.musicbrainz_id}`)}
			class="rq-title"
			title={item.album_title}
		>
			{item.album_title}
		</a>
		{#if item.waiting_on_held}
			<span
				class="rq-pill {canReviewHeld ? 'rq-pill--warning' : 'rq-pill--outline rq-pill--warning'}"
			>
				Held copy waiting
			</span>
		{:else}
			<span class="rq-pill rq-pill--warning">
				<RotateCcw aria-hidden="true" />
				Still hunting
			</span>
		{/if}
	</div>
	<p class="rq-artist">
		{item.artist_name}{item.year ? ` • ${item.year}` : ''}
	</p>
	<p class="rq-meta mt-2">
		<span>retry {attempt} of {item.max_attempts}</span>
		{#if item.waiting_on_held}
			<span>
				{canReviewHeld ? 'paused until held copy is reviewed' : "waiting on requester's held copy"}
			</span>
		{:else if nextTryLabel}
			<span>next try {nextTryLabel}</span>
		{/if}
		{#if ownerName}
			<span>requested by {ownerName}</span>
		{/if}
	</p>
</RequestRow>

<style>
	.rq-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.375rem 1.25rem;
		margin-bottom: 0.25rem;
	}
	.rq-head .rq-title {
		min-width: 0;
	}
</style>
