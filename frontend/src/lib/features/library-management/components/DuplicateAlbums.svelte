<!--
	Duplicate albums (a release group held more than once or unmatched albums
	sharing a title and album artist) and repeated recordings (verified
	recordings held across two or more distinct release groups). Each copy
	opens its album page. Nothing here deletes or merges.
-->
<script lang="ts">
	import type { Component } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { CopyCheck, GitMerge, Scale } from 'lucide-svelte';

	import {
		getDuplicateAlbumsQuery,
		type DuplicateClass,
		type DuplicateCopy,
		type DuplicateDecisionSource,
		type DuplicateGroup,
		type DuplicateKind
	} from '../queries/DuplicateQueries.svelte';
	import { fetchLocalAlbumTracksV3 } from '$lib/features/library/queries/LocalV3Queries.svelte';
	import type {
		ComparatorPair,
		ComparatorTrack
	} from '$lib/features/mastering/MasteringComparatorModal.svelte';
	import { pairDuplicateTracks } from '$lib/features/mastering/duplicatePairing';
	import { formatDrRange } from '$lib/features/mastering/drLog';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { formatBytes, isValidMbid } from '$lib/utils/formatting';
	import { albumCopyHref, albumHref } from '$lib/utils/entityRoutes';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import PageShell from '$lib/ui/PageShell.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import {
		albumIntegrityChip,
		drBadgeTone,
		formatDrBadge
	} from '$lib/features/library/components/audioHealthBadges';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		/** Omit the outer PageShell when rendered inside Check albums tabs. */
		embedded?: boolean;
	}

	let { embedded = false }: Props = $props();

	let kind = $state<DuplicateKind>(
		page.url.searchParams.get('kind') === 'recordings' ? 'recordings' : 'albums'
	);

	function selectKind(next: DuplicateKind): void {
		kind = next;
		if (page.url.protocol === 'http:' || page.url.protocol === 'https:') {
			const url = new URL(page.url);
			if (next === 'albums') url.searchParams.delete('kind');
			else url.searchParams.set('kind', next);
			void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
		}
	}
	const duplicates = getDuplicateAlbumsQuery(() => kind);
	const groups = $derived(duplicates.data?.pages.flatMap((page) => page.items) ?? []);
	const isRecordings = $derived(kind === 'recordings');

	const kindOptions: { value: DuplicateKind; label: string }[] = [
		{ value: 'albums', label: 'Albums' },
		{ value: 'recordings', label: 'Repeated recordings' }
	];

	const classLabels: Record<DuplicateClass, string> = {
		same_release: 'Same release',
		different_releases: 'Different releases',
		incomplete_copy: 'Fewer tracks'
	};

	const sourceLabels: Record<DuplicateDecisionSource, string> = {
		automatic: 'found automatically',
		manual: 'chosen by hand',
		legacy_import: 'imported match',
		embedded: 'from the tags'
	};

	function classTone(groupClass: DuplicateClass): 'warning' | 'info' | 'neutral' {
		if (groupClass === 'incomplete_copy') return 'warning';
		return groupClass === 'different_releases' ? 'info' : 'neutral';
	}

	function mostTracks(group: DuplicateGroup): number {
		return Math.max(...group.copies.map((copy) => copy.track_count));
	}

	function groupSubtitle(group: DuplicateGroup): string {
		const count =
			group.kind === 'recordings'
				? `on ${group.copies.length} albums`
				: `${group.copies.length} copies`;
		return group.artist ? `${group.artist} · ${count}` : count;
	}

	function tracksLine(copy: DuplicateCopy): string {
		const tracks = copy.track_count === 1 ? '1 track' : `${copy.track_count} tracks`;
		return `${tracks} · ${formatBytes(copy.total_size_bytes)}`;
	}

	function evidenceLine(copy: DuplicateCopy): string {
		if (copy.evidence === 'recording') {
			return copy.decision_source
				? `Verified recording, ${sourceLabels[copy.decision_source]}`
				: 'Verified recording';
		}
		if (copy.evidence === 'file_tags') return 'Grouped by its tags';
		if (copy.evidence === 'same_names') return 'Same title and artist';
		return copy.decision_source ? `Matched, ${sourceLabels[copy.decision_source]}` : 'Matched';
	}

	function copyHref(copy: DuplicateCopy): string {
		if (copy.release_group_mbid && !copy.doubted) {
			return albumCopyHref(copy.release_group_mbid, copy.album_id);
		}
		return albumHref(copy.album_id);
	}

	function coverMbid(group: DuplicateGroup, copy: DuplicateCopy): string {
		return (
			copy.release_group_mbid ?? (group.kind === 'albums' && isValidMbid(group.id) ? group.id : '')
		);
	}

	function mergeHref(group: DuplicateGroup): string | null {
		if (group.kind !== 'albums' || !isValidMbid(group.id) || group.copies.length < 2) return null;
		const matched = group.copies.find((copy) => copy.evidence === 'stored_match' && !copy.doubted);
		const target = matched ?? group.copies[0];
		return albumCopyHref(group.id, target.album_id, { merge: '1' });
	}

	type ComparatorModalComponent = Component<{
		open: boolean;
		sideA: ComparatorTrack;
		sideB: ComparatorTrack;
		pairs?: readonly ComparatorPair[];
		onclose: () => void;
	}>;
	let compareOpen = $state(false);
	let compareLoadingId = $state<string | null>(null);
	let CompareModal = $state.raw<ComparatorModalComponent | null>(null);
	let comparePairs = $state.raw<ComparatorPair[]>([]);

	async function compareDuplicateGroup(group: DuplicateGroup): Promise<void> {
		if (group.copies.length < 2) return;
		const copyA = group.copies[0];
		const copyB = group.copies[1];
		compareLoadingId = group.id;
		try {
			const [tracksA, tracksB, mod] = await Promise.all([
				fetchLocalAlbumTracksV3(copyA.album_id),
				fetchLocalAlbumTracksV3(copyB.album_id),
				CompareModal
					? Promise.resolve({ default: CompareModal })
					: import('$lib/features/mastering/MasteringComparatorModal.svelte')
			]);
			const pairs = pairDuplicateTracks(
				{ id: group.id, kind: group.kind },
				{ title: copyA.title, formats: copyA.formats },
				{ title: copyB.title, formats: copyB.formats },
				tracksA.items,
				tracksB.items
			);
			if (pairs.length === 0) {
				toastStore.show({
					message: 'No matching tracks found between these two copies.',
					type: 'info'
				});
				return;
			}
			comparePairs = pairs;
			CompareModal = mod.default;
			compareOpen = true;
		} catch (err) {
			toastStore.fromError(err, 'Could not load tracks for A/B comparison.');
		} finally {
			compareLoadingId = null;
		}
	}
</script>

{#snippet content()}
	<div class="mb-4 flex flex-col gap-x-4 gap-y-2 sm:flex-row sm:flex-wrap sm:items-center">
		<SegmentedChoice
			label="Duplicate type"
			size="sm"
			options={kindOptions}
			bind:value={() => kind, selectKind}
		/>
		<p class="min-h-10 text-sm text-muted sm:min-h-5 sm:leading-5">
			{isRecordings
				? 'Verified recordings held on two or more different albums.'
				: 'Albums held more than once.'}
		</p>
	</div>
	<QueryBoundary
		query={duplicates}
		what={isRecordings ? 'the repeated recordings list' : 'the duplicates list'}
		isEmpty={() => groups.length === 0}
	>
		{#snippet empty()}
			<EmptyState
				icon={CopyCheck}
				title={isRecordings ? 'No repeated recordings' : 'No duplicate albums'}
				description={isRecordings
					? 'No verified recording appears on more than one album.'
					: 'No album is listed twice.'}
			/>
		{/snippet}
		<ul
			class="flex flex-col gap-3"
			aria-label={isRecordings ? 'Repeated recordings' : 'Duplicate groups'}
		>
			{#each groups as group, index (group.id)}
				{@const most = group.kind === 'albums' ? mostTracks(group) : 0}
				{@const mergeUrl = authStore.isAdmin ? mergeHref(group) : null}
				<li>
					<Card variant="bordered" padding="md" as="section" aria-labelledby={`duplicate-${index}`}>
						{#snippet header()}
							<div class="flex flex-wrap items-start justify-between gap-3">
								<div class="min-w-0">
									<CardTitle id={`duplicate-${index}`}>{group.title}</CardTitle>
									<p class="truncate text-sm text-muted">{groupSubtitle(group)}</p>
								</div>
								{#if group.classes.length > 0 || mergeUrl || group.copies.length >= 2}
									<div class="flex flex-wrap items-center gap-2">
										{#each group.classes as groupClass (groupClass)}
											<StatusChip tone={classTone(groupClass)}>
												{classLabels[groupClass]}
											</StatusChip>
										{/each}
										{#if group.copies.length >= 2}
											<Button
												variant="outline"
												size="xs"
												icon={Scale}
												loading={compareLoadingId === group.id}
												onclick={() => void compareDuplicateGroup(group)}
											>
												Compare A/B
											</Button>
										{/if}
										{#if mergeUrl}
											<Button variant="outline" size="xs" icon={GitMerge} href={mergeUrl}>
												Merge copies...
											</Button>
										{/if}
									</div>
								{/if}
							</div>
						{/snippet}
						<ul class="mt-2 grid grid-cols-1 gap-2 sm:grid-cols-2">
							{#each group.copies as copy (copy.album_id)}
								{@const drLabel =
									group.kind === 'recordings'
										? formatDrBadge(copy.dr_score)
										: formatDrRange(copy.dr_score, copy.dr_min, copy.dr_max)}
								{@const integrity = albumIntegrityChip(copy.integrity_status)}
								<li class="min-w-0">
									<Card
										variant="flat"
										padding="sm"
										href={copyHref(copy)}
										aria-label={`Open ${copy.title}`}
									>
										<div class="flex min-w-0 items-start gap-3">
											<div class="size-14 shrink-0 overflow-hidden rounded-box">
												<AlbumImage
													albumId={copy.album_id}
													mbid={coverMbid(group, copy)}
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
													{#if drLabel}
														<StatusChip size="xs" tone={drBadgeTone(copy.dr_score)}>
															{drLabel}
														</StatusChip>
													{/if}
													{#if integrity}
														<StatusChip size="xs" tone={integrity.tone}>
															{integrity.label}
														</StatusChip>
													{/if}
													{#if group.kind === 'albums' && copy.track_count < most}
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
			? 'Duplicate albums and repeated recordings. Open any copy, or merge duplicate albums on the album page.'
			: 'Duplicate albums and repeated recordings. Nothing here changes them.'}
	>
		{@render content()}
	</PageShell>
{/if}

{#if compareOpen && CompareModal && comparePairs.length > 0}
	<CompareModal
		bind:open={compareOpen}
		sideA={comparePairs[0].sideA}
		sideB={comparePairs[0].sideB}
		pairs={comparePairs}
		onclose={() => (compareOpen = false)}
	/>
{/if}
