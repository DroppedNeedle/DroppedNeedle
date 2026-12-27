<script lang="ts">
	import { TriangleAlert, ShieldCheck, Trash2 } from 'lucide-svelte';

	import EmptyState from '$lib/ui/EmptyState.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { albumHref } from '$lib/utils/entityRoutes';
	import {
		createDeleteQuarantineEntryMutation,
		getQuarantineQuery,
		type QuarantineEntry
	} from '$lib/features/downloads/queries/QuarantineQueries.svelte';

	import { formatSourceName } from './sourceName';

	const query = getQuarantineQuery();
	const del = createDeleteQuarantineEntryMutation();

	const entries = $derived(query.data?.pages.flatMap((page) => page.items) ?? []);

	// two-step inline confirm: the deletion is permanent
	let confirmId = $state<number | null>(null);
	let confirmGroupEl = $state<HTMLDivElement | undefined>(undefined);

	$effect(() => {
		if (confirmId === null) return;
		const onKeydown = (event: KeyboardEvent) => {
			if (event.key === 'Escape' && !del.isPending) {
				confirmId = null;
			}
		};
		const onPointerDown = (event: PointerEvent) => {
			if (del.isPending) return;
			if (
				confirmGroupEl &&
				event.target instanceof Node &&
				!confirmGroupEl.contains(event.target)
			) {
				confirmId = null;
			}
		};
		document.addEventListener('keydown', onKeydown);
		document.addEventListener('pointerdown', onPointerDown);
		return () => {
			document.removeEventListener('keydown', onKeydown);
			document.removeEventListener('pointerdown', onPointerDown);
		};
	});

	function requestDelete(id: number) {
		if (confirmId === id) {
			del.mutate(id);
			confirmId = null;
		} else {
			confirmId = id;
		}
	}

	function cancelDelete() {
		confirmId = null;
	}

	function fmtDate(ts: number): string {
		return new Date(ts * 1000).toLocaleDateString(undefined, {
			month: 'short',
			day: 'numeric',
			year: 'numeric'
		});
	}

	function capitalize(text: string): string {
		return text.replace(/^\p{Ll}/u, (ch) => ch.toLocaleUpperCase());
	}

	function metaParts(entry: QuarantineEntry): string[] {
		const parts: string[] = [];
		const source = formatSourceName(entry.source);
		if (source) parts.push(source);
		if (entry.username || entry.folder) {
			parts.push([entry.username, entry.folder].filter(Boolean).join(' / '));
		} else if (entry.release_name && entry.release_name !== entry.album_title) {
			parts.push(entry.release_name);
		}
		if (entry.file_count > 1) {
			parts.push(`${entry.file_count} files`);
		}
		parts.push(fmtDate(entry.quarantined_at));
		return parts;
	}
</script>

<QueryBoundary {query} what="the quarantine list" isEmpty={() => entries.length === 0}>
	{#snippet loading()}
		<div class="space-y-2" aria-busy="true">
			<div class="skeleton h-20 w-full rounded-box"></div>
			<div class="skeleton h-20 w-full rounded-box"></div>
		</div>
	{/snippet}
	{#snippet empty()}
		<EmptyState
			icon={ShieldCheck}
			title="Nothing quarantined"
			description="Files that fail verification are held here. There's nothing to review."
		/>
	{/snippet}
	<ul class="space-y-2" aria-label="Quarantined sources">
		{#each entries as entry (entry.id)}
			{@const meta = metaParts(entry)}
			{@const href = entry.release_group_mbid ? albumHref(entry.release_group_mbid) : null}
			{@const confirming = confirmId === entry.id}
			{@const actionLabel = confirming ? 'Confirm - delete & allow retry' : 'Delete & allow retry'}
			<li>
				<Card variant="bordered" padding="md">
					<div class="q-row">
						<TriangleAlert class="q-icon-warn" aria-hidden="true" />
						<div class="q-body">
							<p class="q-title">
								{#if href}
									<a class="q-album-link" {href}>{entry.album_title}</a>
								{:else}
									<span class="q-plain-title">{entry.album_title}</span>
								{/if}
								{#if entry.artist_name}
									<span class="q-dot" aria-hidden="true">·</span>
									<span class="q-artist">{entry.artist_name}</span>
								{/if}
							</p>
							<p class="q-meta">
								{#each meta as part, i (i)}
									{#if i > 0}
										<span class="q-dot" aria-hidden="true">·</span>
									{/if}
									{#if part.length <= 16}
										<span class="q-meta-nowrap">{part}</span>
									{:else}
										{part}
									{/if}
								{/each}
							</p>
							<p class="q-reason">{entry.reason_text}</p>
							{#if entry.detail}
								<p class="q-finding">{capitalize(entry.detail)}</p>
							{/if}
						</div>
						<div class="q-action">
							{#if confirming}
								<div class="flex flex-wrap items-center gap-2" bind:this={confirmGroupEl}>
									<Button
										variant="danger"
										size="sm"
										icon={Trash2}
										class="gap-1 max-sm:min-h-11 max-sm:flex-1"
										aria-label={`${actionLabel}: ${entry.album_title}`}
										onclick={() => requestDelete(entry.id)}
										disabled={del.isPending}
									>
										{actionLabel}
									</Button>
									<Button
										variant="ghost"
										size="sm"
										class="max-sm:min-h-11"
										onclick={cancelDelete}
										disabled={del.isPending}
									>
										Cancel
									</Button>
								</div>
							{:else}
								<Button
									variant="outline"
									size="sm"
									icon={Trash2}
									class="gap-1 max-sm:min-h-11 max-sm:w-full"
									aria-label={`${actionLabel}: ${entry.album_title}`}
									onclick={() => requestDelete(entry.id)}
									disabled={del.isPending}
								>
									{actionLabel}
								</Button>
							{/if}
						</div>
					</div>
				</Card>
			</li>
		{/each}
	</ul>
	{#if query.hasNextPage}
		<div class="mt-3 flex justify-center">
			<Button
				variant="ghost"
				class="max-sm:min-h-11"
				loading={query.isFetchingNextPage}
				onclick={() => query.fetchNextPage()}
			>
				Show more
			</Button>
		</div>
	{/if}
</QueryBoundary>

<style>
	.q-row {
		display: flex;
		flex-wrap: nowrap;
		align-items: flex-start;
		gap: 0.75rem;
	}

	.q-row :global(.q-icon-warn) {
		width: 1.25rem;
		height: 1.25rem;
		flex: none;
		margin-top: 0.125rem;
		color: var(--color-warning);
	}

	.q-body {
		min-width: 0;
		flex: 1;
	}

	.q-title {
		margin: 0;
		font-size: 0.9375rem;
		line-height: 1.35;
		color: var(--color-base-content);
		overflow-wrap: anywhere;
	}

	.q-album-link {
		font-weight: 600;
		color: var(--color-base-content);
		text-decoration: none;
	}

	.q-album-link:hover {
		color: var(--color-primary);
		text-decoration: underline;
		text-underline-offset: 2px;
	}

	.q-plain-title {
		font-weight: 600;
		color: var(--color-base-content);
	}

	.q-artist {
		font-weight: 400;
		color: var(--dn-muted);
	}

	.q-dot {
		margin-inline: 0.125rem;
		color: var(--dn-muted);
	}

	.q-meta {
		margin: 0.25rem 0 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		line-height: 1.5;
		color: var(--dn-muted);
		font-variant-numeric: tabular-nums;
		overflow-wrap: anywhere;
	}

	.q-meta-nowrap {
		white-space: nowrap;
	}

	.q-reason {
		margin: 0.375rem 0 0;
		font-size: 0.8125rem;
		line-height: 1.45;
		color: var(--color-base-content);
		overflow-wrap: break-word;
	}

	.q-finding {
		margin: 0.2rem 0 0;
		font-size: 0.75rem;
		line-height: 1.45;
		color: var(--dn-muted);
		overflow-wrap: break-word;
	}

	.q-action {
		flex: none;
		margin-top: 0.05rem;
	}

	@media (max-width: 639px) {
		.q-row {
			flex-wrap: wrap;
		}
		.q-action {
			flex: 1 0 100%;
			margin-top: 0.25rem;
		}
	}
</style>
