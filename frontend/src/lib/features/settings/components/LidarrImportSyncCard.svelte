<!--
	Artist sync, under the Lidarr connection: Lidarr's monitored artists, the
	new ones ticked, and Import, which follows them at once.
-->
<script lang="ts">
	import { CircleCheck, RefreshCw } from 'lucide-svelte';

	import { ApiError } from '$lib/api/errors';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import { getLidarrImportCandidatesQuery } from '$lib/features/settings/queries/lidarr-import.svelte';
	import { createImportFromLidarrMutation } from '$lib/features/settings/queries/lidarr-import.svelte';
	import type { LidarrImportResult } from '$lib/features/settings/queries/lidarr-import.svelte';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		unlocked: boolean;
	}

	let { unlocked }: Props = $props();

	let selected = $state.raw<string[]>([]);
	let result = $state.raw<LidarrImportResult | null>(null);
	let importError = $state<string | null>(null);
	let seededFor: string | null = null;

	const candidatesQuery = getLidarrImportCandidatesQuery(() => unlocked);
	const candidates = $derived(candidatesQuery.data?.artists ?? []);
	const total = $derived(candidatesQuery.data?.total ?? 0);
	const selectable = $derived(candidates.filter((c) => !c.already_following));
	const followedCount = $derived(candidates.filter((c) => c.already_following).length);
	const newCount = $derived(selectable.length);
	const allSelected = $derived(selectable.length > 0 && selected.length === selectable.length);
	const importMutation = createImportFromLidarrMutation();

	// A 4xx carries the server's sentence on what to fix; anything else is Lidarr out of reach.
	const candidatesFailure = $derived.by(() => {
		const error = candidatesQuery.error;
		if (error instanceof ApiError && error.status >= 400 && error.status < 500) {
			return error.message;
		}
		return "Couldn't reach Lidarr. Check the connection above.";
	});

	// Seed key: the candidate list identity. Reset the pre-check when the list
	// identity changes (fresh fetch, connection change), but never re-seed once
	// an import result is showing.
	const listKey = $derived(
		candidates.map((c) => `${c.mbid}:${c.already_following ? '1' : '0'}`).join(',')
	);

	$effect(() => {
		if (!unlocked) {
			selected = [];
			seededFor = null;
			return;
		}
		if (result) return;
		if (candidates.length > 0 && seededFor !== listKey) {
			selected = selectable.map((c) => c.mbid);
			seededFor = listKey;
		}
	});

	function toggle(mbid: string) {
		selected = selected.includes(mbid) ? selected.filter((m) => m !== mbid) : [...selected, mbid];
	}

	function toggleAll() {
		selected = allSelected ? [] : selectable.map((c) => c.mbid);
	}

	async function runImport() {
		importError = null;
		result = null;
		try {
			result = await importMutation.mutateAsync(selected);
			selected = [];
		} catch (e: unknown) {
			importError = (e as { message?: string })?.message ?? 'Could not import from Lidarr';
		}
	}
</script>

<section class="flex flex-col gap-3 border-t border-line pt-4">
	<h4 class="dn-set-kicker">Artist sync</h4>
	{#if !unlocked}
		<p class="text-sm text-muted">Save the Lidarr address and key to choose artists.</p>
	{:else}
		<QueryBoundary query={candidatesQuery} what="Lidarr artists">
			{#snippet loading()}
				<div class="space-y-1.5" aria-busy="true" aria-label="Loading monitored artists">
					{#each Array(4) as _, i (`lidarr-sync-skel-${i}`)}
						<div class="flex animate-pulse items-center gap-3 rounded-box bg-base-100 p-2.5">
							<div class="size-5 rounded bg-base-300"></div>
							<div class="size-10 rounded-full bg-base-300"></div>
							<div class="h-3.5 w-40 rounded bg-base-300"></div>
						</div>
					{/each}
				</div>
			{/snippet}
			{#snippet failed(_error, retry)}
				<div class="alert alert-error py-2 text-sm" role="alert">{candidatesFailure}</div>
				<div>
					<Button size="sm" onclick={retry}>Retry</Button>
				</div>
			{/snippet}
			{#if total === 0}
				<p class="py-6 text-center text-sm text-muted">No monitored artists in Lidarr.</p>
				<Button size="sm" onclick={() => void candidatesQuery.refetch()}>Check again</Button>
			{:else if newCount > 0}
				<div class="alert py-2 text-sm">
					{followedCount} of {total} in your follows · {newCount} new
				</div>

				{#if !result}
					<div class="flex items-center justify-between">
						<label class="flex cursor-pointer items-center gap-2 text-sm font-medium">
							<input
								type="checkbox"
								class="checkbox checkbox-sm"
								checked={allSelected}
								disabled={selectable.length === 0}
								onchange={toggleAll}
							/>
							Select all
						</label>
						<span class="text-sm text-muted">
							{selected.length} of {selectable.length} selected
						</span>
					</div>
				{/if}

				<div class="max-h-80 space-y-1.5 overflow-y-auto">
					{#each candidates as candidate (candidate.mbid)}
						<label
							class="flex items-center gap-3 rounded-box p-2.5 transition-colors {candidate.already_following
								? 'text-muted'
								: 'cursor-pointer bg-base-300 hover:bg-selected'}"
						>
							<input
								type="checkbox"
								class="checkbox checkbox-sm"
								checked={selected.includes(candidate.mbid)}
								disabled={candidate.already_following || !!result}
								onchange={() => toggle(candidate.mbid)}
							/>
							<div class="size-10 shrink-0 overflow-hidden rounded-full">
								<ArtistImage
									mbid={candidate.mbid}
									alt={candidate.name}
									rounded="full"
									className="h-full w-full object-cover"
								/>
							</div>
							<span class="min-w-0 flex-1 truncate text-sm font-medium">{candidate.name}</span>
							{#if candidate.would_auto_download}
								<StatusChip size="xs" tone="neutral" class="shrink-0">Auto-download</StatusChip>
							{/if}
							{#if candidate.already_following}
								<StatusChip size="xs" tone="neutral" class="shrink-0">Following</StatusChip>
							{/if}
						</label>
					{/each}
				</div>

				{#if result}
					<div class="alert alert-success flex-col items-start py-2.5 text-sm">
						<span class="font-medium">
							{result.imported} imported · {result.already_following} already following · {result.skipped_invalid}
							skipped
						</span>
						{#if result.auto_download_enabled > 0}
							<span class="text-muted">
								Auto-download enabled for {result.auto_download_enabled} artists.
							</span>
						{/if}
					</div>
				{/if}
				{#if importError}
					<div class="alert alert-error py-2 text-sm">{importError}</div>
				{/if}

				<div class="flex items-center justify-end gap-3">
					{#if result}
						<Button
							size="sm"
							onclick={() => {
								result = null;
								importError = null;
								seededFor = null;
							}}
						>
							Select remaining
						</Button>
					{/if}
					<Button
						variant="outline"
						size="sm"
						icon={RefreshCw}
						loading={importMutation.isPending}
						disabled={selected.length === 0}
						onclick={() => void runImport()}
					>
						Import{selected.length > 0 ? ` ${selected.length}` : ''}
					</Button>
				</div>
			{:else}
				<div class="alert alert-success py-2 text-sm">
					<CircleCheck class="size-4 shrink-0" aria-hidden="true" />
					All {total} monitored artists are in your follows.
				</div>
				<Button size="sm" onclick={() => void candidatesQuery.refetch()}>Check again</Button>

				{#if result}
					<div class="alert alert-success flex-col items-start py-2.5 text-sm">
						<span class="font-medium">
							{result.imported} imported · {result.already_following} already following · {result.skipped_invalid}
							skipped
						</span>
						{#if result.auto_download_enabled > 0}
							<span class="text-muted">
								Auto-download enabled for {result.auto_download_enabled} artists.
							</span>
						{/if}
					</div>
				{/if}
				{#if importError}
					<div class="alert alert-error py-2 text-sm">{importError}</div>
				{/if}
			{/if}
		</QueryBoundary>
	{/if}
</section>
