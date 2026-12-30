<script lang="ts">
	import { Radar, Search, X } from 'lucide-svelte';

	import {
		createCancelSearchMutation,
		createDismissSearchMutation,
		getSearchJobQuery,
		createPickSearchCandidateMutation,
		policyBreak,
		type CandidateRefusal,
		type SearchCandidate
	} from '$lib/features/downloads/queries/SearchQueries.svelte';
	import { getPluginSourcesQuery } from '$lib/features/settings/queries/plugins/PluginSourceQueries.svelte';

	import SearchResultCard, { REFUSAL_LABELS } from './SearchResultCard.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';

	let {
		jobId,
		onClose,
		closable = true,
		broadening = false,
		onSearchAnyEdition
	}: {
		jobId: string;
		onClose?: () => void;
		/** False drops Close, for a host that hides the panel itself and leaves the search waiting. */
		closable?: boolean;
		/** True while the host is cancelling a pinned search and starting an unpinned one. */
		broadening?: boolean;
		/** Broaden a pinned search to any official edition of the album. */
		onSearchAnyEdition?: () => void;
	} = $props();

	const jobQuery = getSearchJobQuery(() => jobId);
	const pick = createPickSearchCandidateMutation();
	const dismiss = createDismissSearchMutation();
	const cancel = createCancelSearchMutation();

	let showAll = $state(false);
	let pickingIndex = $state<number | null>(null);
	// A pick commits the download; keep every button locked afterwards so a
	// second click can't start a duplicate.
	let picked = $state(false);

	const job = $derived(jobQuery.data);
	const candidates = $derived(job?.candidates ?? []);
	const busy = $derived(
		picked || pickingIndex !== null || broadening || dismiss.isPending || cancel.isPending
	);

	// Sources are not comparable with each other, so each gets its own group,
	// ranked within. Plugin groups take the plugin's display name.
	const sourcesQuery = getPluginSourcesQuery();
	const sourceLabels = $derived(
		Object.fromEntries(
			(sourcesQuery.data?.sources ?? []).map((source) => [
				source.key.startsWith('plugin:') ? source.key : `plugin:${source.key}`,
				source.display_name || source.key
			])
		)
	);
	function labelFor(source: string): string {
		if (source === 'soulseek') return 'Soulseek';
		if (source === 'usenet') return 'Usenet';
		if (source === 'deezer') return 'Deezer';
		return sourceLabels[source] ?? source.replace(/^plugin:/, '');
	}
	const groups = $derived.by(() => {
		const bySource: { key: string; label: string; items: SearchCandidate[] }[] = [];
		for (const candidate of candidates) {
			let group = bySource.find((g) => g.key === candidate.source);
			if (!group) {
				group = { key: candidate.source, label: labelFor(candidate.source), items: [] };
				bySource.push(group);
			}
			group.items.push(candidate);
		}
		return bySource;
	});
	const hasMore = $derived(groups.some((g) => g.items.length > 3));
	const topRecommendedIndex = $derived(
		groups
			.flatMap((g) => (showAll ? g.items : g.items.slice(0, 3)))
			.find((c) => c.tier === 'recommended')?.candidate_index ?? null
	);

	// A candidate outside the download settings is picked only once the
	// person confirms it.
	let confirming = $state<{ index: number; refusal: CandidateRefusal } | null>(null);
	let confirmOpen = $state(false);
	const confirmMessage = $derived.by(() => {
		if (!confirming) return '';
		return `${REFUSAL_LABELS[confirming.refusal]}. Download it anyway?`;
	});

	function askFirst(index: number, refusal: CandidateRefusal) {
		confirming = { index, refusal };
		confirmOpen = true;
	}

	function handlePick(candidate: SearchCandidate) {
		if (busy) return;
		const refusal = candidate.refusal?.[0];
		if (refusal) {
			askFirst(candidate.candidate_index, refusal);
			return;
		}
		const index = candidate.candidate_index;
		pickingIndex = index;
		pick.mutate(
			{ jobId, candidate_index: index },
			{
				onSuccess: () => (picked = true),
				onError: (err) => {
					pickingIndex = null;
					const refused = policyBreak(err);
					if (refused) askFirst(index, refused);
				}
			}
		);
	}

	async function confirmPick() {
		if (!confirming) return;
		const index = confirming.index;
		pickingIndex = index;
		try {
			await pick.mutateAsync({ jobId, candidate_index: index, confirm_policy_break: true });
			picked = true;
		} finally {
			if (!picked) pickingIndex = null;
		}
	}

	function handleDismiss() {
		if (busy) return;
		dismiss.mutate(jobId, { onSuccess: () => onClose?.() });
	}

	function handleClose() {
		if (job?.status === 'searching' || job?.status === 'completed' || job?.status === 'failed') {
			cancel.mutate(jobId, { onSuccess: () => onClose?.() });
		} else {
			onClose?.();
		}
	}
</script>

<section class="mt-3 space-y-3 border-t border-line pt-3" aria-label="Manual search results">
	{#if jobQuery.isLoading}
		<div class="skeleton h-20 w-full rounded-box"></div>
	{:else if jobQuery.isError}
		<p class="text-sm text-error">Couldn't load this search. Try searching again.</p>
	{:else if job}
		{#if job.status === 'searching'}
			<div class="flex items-center gap-2 text-sm text-muted" role="status">
				<span class="loading loading-spinner loading-sm motion-keep" aria-hidden="true"></span>
				Searching your download sources for {job.album_title}. This can take a minute or two.
			</div>
		{:else if job.status === 'matched'}
			<p class="text-sm text-success">
				Downloading your pick. Its progress shows in the queue above.
			</p>
		{:else if job.status === 'cancelled'}
			<p class="text-sm text-muted">This search was closed.</p>
		{:else if job.reason}
			<div class="rounded-box border border-line bg-base-100 px-3 py-2 text-sm">
				<p class="font-semibold">{job.reason.text}</p>
				<p class="text-muted">{job.reason.action}</p>
			</div>
		{/if}

		{#if job.status === 'completed' && candidates.length > 0}
			<div class="flex flex-wrap items-center justify-between gap-2">
				<p class="text-xs text-muted">
					{#if job.edition_pinned}
						{candidates.length}
						{candidates.length === 1 ? 'candidate' : 'candidates'}<span aria-hidden="true">
							&nbsp;·&nbsp;
						</span>Pinned edition{#if job.tracks_total != null}<span aria-hidden="true">
								&nbsp;·&nbsp;
							</span>{job.tracks_total}
							{job.tracks_total === 1 ? 'track' : 'tracks'}{/if}
					{:else}
						{candidates.length}
						{candidates.length === 1 ? 'candidate' : 'candidates'}<span aria-hidden="true">
							&nbsp;·&nbsp;
						</span>Best match (any edition). Picking is safe: every file is checked before it
						reaches your library.
					{/if}
				</p>
				{#if job.edition_pinned && onSearchAnyEdition}
					<Button variant="ghost" size="xs" onclick={onSearchAnyEdition} disabled={busy}>
						{broadening ? 'Searching...' : 'Search any edition'}
					</Button>
				{/if}
			</div>
			{#each groups as group (group.key)}
				{@const visible = showAll ? group.items : group.items.slice(0, 3)}
				<div class="space-y-1.5">
					<p class="font-mono text-xs font-semibold tracking-[0.16em] text-muted uppercase">
						{group.label}
					</p>
					<div
						class="divide-y divide-line overflow-hidden rounded-box border border-line bg-base-100"
					>
						{#each visible as candidate (candidate.candidate_index)}
							<SearchResultCard
								{candidate}
								isTopRecommended={candidate.candidate_index === topRecommendedIndex}
								picking={pickingIndex === candidate.candidate_index}
								disabled={busy}
								onPick={() => handlePick(candidate)}
							/>
						{/each}
					</div>
				</div>
			{/each}
		{/if}

		<div class="flex flex-wrap items-center justify-between gap-2">
			{#if hasMore && job.status === 'completed'}
				<Button variant="ghost" size="xs" onclick={() => (showAll = !showAll)}>
					{showAll ? 'Show fewer' : `Show all ${candidates.length} candidates`}
				</Button>
			{:else}
				<span></span>
			{/if}
			<div class="flex flex-wrap items-center justify-end gap-1">
				{#if job.edition_pinned && onSearchAnyEdition && (job.status === 'failed' || (job.status === 'completed' && candidates.length === 0))}
					<Button variant="ghost" size="xs" onclick={onSearchAnyEdition} disabled={busy}>
						{broadening ? 'Searching...' : 'Search any edition'}
					</Button>
				{/if}
				{#if (job.status === 'completed' || (job.status === 'failed' && job.reason?.code === 'sources_failed')) && job.release_group_mbid}
					<Button
						variant="ghost"
						size="xs"
						icon={Radar}
						onclick={handleDismiss}
						disabled={busy}
						title="Turn all of these down and put the album on the watchlist. It is checked again on a schedule."
					>
						None of these - keep watching
					</Button>
				{/if}
				{#if closable}
					<Button
						variant="ghost"
						size="xs"
						icon={X}
						onclick={handleClose}
						disabled={busy && !picked}
					>
						{job.status === 'searching' ? 'Stop search' : 'Close'}
					</Button>
				{/if}
			</div>
		</div>
	{:else}
		<p class="flex items-center gap-2 text-sm text-muted">
			<Search class="h-4 w-4" /> No search to show.
		</p>
	{/if}

	<ConfirmDialog
		bind:open={confirmOpen}
		title="Pick this source?"
		message={confirmMessage}
		confirmLabel="Download anyway"
		onconfirm={confirmPick}
		oncancel={() => (confirming = null)}
	/>
</section>
