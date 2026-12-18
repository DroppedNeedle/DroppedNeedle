<!--
	Albums the library holds more than once: every release group two or more
	albums own, unmatched albums beside same-named ones, and one recording on
	two albums, marked when two copies share a release, the copies name
	different releases, one has fewer tracks, or they share a recording. Each
	copy opens its album page. Nothing here deletes or merges.
-->
<script lang="ts">
	import { CopyCheck, GitMerge } from 'lucide-svelte';

	import {
		getDuplicateAlbumsQuery,
		type DuplicateClass,
		type DuplicateCopy,
		type DuplicateDecisionSource,
		type DuplicateGroup
	} from '../queries/DuplicateQueries.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { formatBytes, isValidMbid } from '$lib/utils/formatting';
	import { albumCopyHref, albumHref } from '$lib/utils/entityRoutes';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import PageShell from '$lib/ui/PageShell.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		/** Omit the outer PageShell when rendered inside Check albums tabs. */
		embedded?: boolean;
	}

	let { embedded = false }: Props = $props();

	const duplicates = getDuplicateAlbumsQuery();
	const groups = $derived(duplicates.data?.pages.flatMap((page) => page.items) ?? []);

	const classLabels: Record<DuplicateClass, string> = {
		same_release: 'Same release',
		different_releases: 'Different releases',
		incomplete_copy: 'Fewer tracks',
		repeated_recording: 'Repeated recording'
	};

	const sourceLabels: Record<DuplicateDecisionSource, string> = {
		automatic: 'found automatically',
		manual: 'chosen by hand',
		legacy_import: 'carried from v2',
		embedded: 'from the tags'
	};

	function classTone(kind: DuplicateClass): 'warning' | 'info' | 'neutral' {
		if (kind === 'incomplete_copy') return 'warning';
		return kind === 'different_releases' || kind === 'repeated_recording' ? 'info' : 'neutral';
	}

	function mostTracks(group: DuplicateGroup): number {
		return Math.max(...group.copies.map((copy) => copy.track_count));
	}

	function tracksLine(copy: DuplicateCopy): string {
		const tracks = copy.track_count === 1 ? '1 track' : `${copy.track_count} tracks`;
		return `${tracks} · ${formatBytes(copy.total_size_bytes)}`;
	}

	function evidenceLine(copy: DuplicateCopy): string {
		if (copy.evidence === 'file_tags') return 'Grouped by its tags';
		if (copy.evidence === 'same_names') return 'Same title and artist';
		if (copy.evidence === 'recording') return 'Shares the recording';
		return copy.decision_source ? `Matched, ${sourceLabels[copy.decision_source]}` : 'Matched';
	}

	function copyHref(group: DuplicateGroup, copy: DuplicateCopy): string {
		if (copy.evidence === 'stored_match' && !copy.doubted && isValidMbid(group.id)) {
			return albumCopyHref(group.id, copy.album_id);
		}
		return albumHref(copy.album_id);
	}

	function mergeHref(group: DuplicateGroup): string | null {
		if (!isValidMbid(group.id) || group.copies.length < 2) return null;
		const matched = group.copies.find((copy) => copy.evidence === 'stored_match' && !copy.doubted);
		const target = matched ?? group.copies[0];
		return albumCopyHref(group.id, target.album_id, { merge: '1' });
	}
</script>

{#snippet content()}
	<QueryBoundary query={duplicates} what="the duplicates list" isEmpty={() => groups.length === 0}>
		{#snippet empty()}
			<Card variant="bordered" padding="lg">
				<CopyCheck class="mx-auto h-8 w-8 text-success" />
				<p class="mt-3 text-center text-muted">No album is listed twice.</p>
			</Card>
		{/snippet}
		<ul class="flex flex-col gap-3" aria-label="Duplicate groups">
			{#each groups as group, index (group.id)}
				{@const most = mostTracks(group)}
				{@const mergeUrl = authStore.isAdmin ? mergeHref(group) : null}
				<li>
					<Card variant="bordered" padding="md" as="section" aria-labelledby={`duplicate-${index}`}>
						{#snippet header()}
							<div class="flex flex-wrap items-start justify-between gap-3">
								<div class="min-w-0">
									<CardTitle id={`duplicate-${index}`}>{group.title}</CardTitle>
									<p class="truncate text-sm text-muted">
										{group.artist} · {group.copies.length} copies
									</p>
								</div>
								<div class="flex flex-wrap items-center gap-2">
									{#each group.classes as kind (kind)}
										<StatusChip tone={classTone(kind)}>{classLabels[kind]}</StatusChip>
									{/each}
									{#if mergeUrl}
										<Button variant="outline" size="xs" icon={GitMerge} href={mergeUrl}>
											Merge copies...
										</Button>
									{/if}
								</div>
							</div>
						{/snippet}
						<ul class="mt-2 grid gap-2 sm:grid-cols-2">
							{#each group.copies as copy (copy.album_id)}
								<li>
									<Card
										variant="flat"
										padding="sm"
										href={copyHref(group, copy)}
										aria-label={`Open ${copy.title}`}
									>
										<div class="flex min-w-0 items-start gap-3">
											<div class="size-14 shrink-0 overflow-hidden rounded-lg">
												<AlbumImage
													albumId={copy.album_id}
													mbid={group.id}
													available={copy.cover_available}
													alt={copy.title}
													size="full"
													requestSize={250}
													rounded="none"
													className="h-full w-full"
												/>
											</div>
											<div class="min-w-0 flex-1">
												<p class="truncate font-semibold">{copy.title}</p>
												<p class="truncate text-sm text-muted">{copy.artist}</p>
												<p class="mt-1 text-sm">{tracksLine(copy)}</p>
												<div class="mt-1 flex flex-wrap gap-1">
													{#each copy.formats as format (format)}
														<StatusChip size="xs">{format.toUpperCase()}</StatusChip>
													{/each}
													{#if copy.track_count < most}
														<StatusChip size="xs" tone="warning">Fewer tracks</StatusChip>
													{/if}
													{#if copy.doubted}
														<StatusChip size="xs" tone="warning">Guess</StatusChip>
													{/if}
												</div>
												<p class="mt-1 break-all text-xs text-muted">{evidenceLine(copy)}</p>
											</div>
										</div>
									</Card>
								</li>
							{/each}
						</ul>
					</Card>
				</li>
			{/each}
		</ul>
		{#if duplicates.hasNextPage}
			<div class="mt-4 flex justify-center">
				<Button
					variant="ghost"
					loading={duplicates.isFetchingNextPage}
					onclick={() => duplicates.fetchNextPage()}
				>
					Show more
				</Button>
			</div>
		{/if}
	</QueryBoundary>
{/snippet}

{#if embedded}
	{@render content()}
{:else}
	<PageShell
		title="Duplicates"
		subtitle={authStore.isAdmin
			? 'Albums you have more than once. Open any copy or merge copies on the album page.'
			: 'Albums you have more than once. Nothing here changes them.'}
	>
		{@render content()}
	</PageShell>
{/if}
