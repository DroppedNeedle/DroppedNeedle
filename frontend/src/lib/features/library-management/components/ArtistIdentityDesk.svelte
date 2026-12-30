<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import {
		ArrowUpRight,
		BadgeCheck,
		CircleAlert,
		FingerprintPattern,
		Merge,
		Search,
		ShieldQuestionMark,
		Split,
		Undo2,
		UsersRound
	} from 'lucide-svelte';
	import { onDestroy, onMount } from 'svelte';
	import { SvelteURLSearchParams } from 'svelte/reactivity';

	import {
		createApplyArtistMergeMutation,
		createPreviewArtistMergeMutation
	} from '$lib/features/library/queries/LibraryCatalogMutations.svelte';
	import type { ArtistMergePreviewResponse } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import {
		createDismissArtistDuplicateGroupMutation,
		createUndoArtistJoinMutation,
		getArtistDuplicateGroupQuery,
		getArtistDuplicateGroupsQuery,
		getArtistReconciliationProgressQuery
	} from '$lib/features/library/queries/artist-reconciliation.svelte';
	import type {
		ArtistDuplicateGroupSummary,
		ArtistReconciliationGroupState
	} from '$lib/features/library/queries/artist-reconciliation.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatRow, { type Stat } from '$lib/ui/StatRow.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	import ArtistIdentityDeskSkeleton from './ArtistIdentityDeskSkeleton.svelte';

	const SEARCH_DEBOUNCE_MS = 200;

	const stateOptions: Array<{ value: ArtistReconciliationGroupState | ''; label: string }> = [
		{ value: '', label: 'All groups' },
		{ value: 'waiting_for_identity', label: 'Waiting for identity' },
		{ value: 'provider_conflict', label: 'Provider conflict' },
		{ value: 'ambiguous_credit_structure', label: 'Ambiguous credit structure' },
		{ value: 'same_name_only', label: 'Same name only' },
		{ value: 'credits_moved', label: 'Songs moved' },
		{ value: 'shared_provider_identity', label: 'Same MusicBrainz artist' },
		{ value: 'resolved_automatically', label: 'Resolved automatically' }
	];

	function parseState(value: string | null): ArtistReconciliationGroupState | '' {
		return stateOptions.some((option) => option.value === value)
			? (value as ArtistReconciliationGroupState)
			: '';
	}

	const urlFilterState = $derived(parseState(page.url.searchParams.get('state')));
	const urlSearch = $derived(page.url.searchParams.get('q') ?? '');
	const urlSelectedGroupId = $derived(page.url.searchParams.get('group'));

	let filterState = $state<ArtistReconciliationGroupState | ''>(
		parseState(page.url.searchParams.get('state'))
	);
	let search = $state(page.url.searchParams.get('q') ?? '');
	let debouncedSearch = $state((page.url.searchParams.get('q') ?? '').trim());
	let selectedGroupId = $state<string | null>(page.url.searchParams.get('group'));
	let searchTimer: ReturnType<typeof setTimeout> | null = null;
	let lastUrlKey = `${page.url.searchParams.get('state') ?? ''}|${page.url.searchParams.get('q') ?? ''}|${page.url.searchParams.get('group') ?? ''}`;

	let isWide = $state(false);
	let survivingId = $state('');
	let providerChoice = $state<'detach' | 'retain_survivor'>('retain_survivor');
	let confirmed = $state(false);
	let stalePreview = $state(false);
	let previewResult = $state.raw<ArtistMergePreviewResponse | null>(null);
	let previewRequest = $state<{
		source_artist_ids: string[];
		surviving_artist_id: string;
		expected_revisions: Record<string, number>;
	} | null>(null);
	let mergeOpen = $state(false);
	let dismissOpen = $state(false);
	let undoOpen = $state(false);

	const progressQuery = getArtistReconciliationProgressQuery(() => authStore.isAdmin);
	const groupsQuery = getArtistDuplicateGroupsQuery(() => ({
		state: filterState || undefined,
		search: debouncedSearch || undefined
	}));
	const groups = $derived(groupsQuery.data?.pages.flatMap((response) => response.items) ?? []);
	const requestedArtistId = $derived(page.url.searchParams.get('artist'));
	const selectedSummary = $derived(
		groups.find((group) => group.id === selectedGroupId) ??
			groups.find((group) => group.members.some((member) => member.id === requestedArtistId)) ??
			groups[0] ??
			null
	);
	const effectiveGroupId = $derived(selectedGroupId ?? selectedSummary?.id ?? null);
	const detailQuery = getArtistDuplicateGroupQuery(() => selectedSummary?.id ?? null);
	const detail = $derived(detailQuery.data ?? null);
	const effectiveSurvivorId = $derived.by(() => {
		if (!detail) return survivingId;
		if (survivingId && detail.members.some((member) => member.id === survivingId)) {
			return survivingId;
		}
		return detail.recommended_survivor_id ?? detail.members[0]?.id ?? '';
	});
	const chosenSurvivor = $derived(
		detail?.members.find(
			(member) => member.id === (previewRequest?.surviving_artist_id ?? effectiveSurvivorId)
		) ?? null
	);
	const retiredMembers = $derived(
		detail?.members.filter(
			(member) => member.id !== (previewRequest?.surviving_artist_id ?? effectiveSurvivorId)
		) ?? []
	);
	const hasActiveFilters = $derived(Boolean(search.trim() || filterState));

	const progressStats = $derived.by((): Stat[] => {
		const data = progressQuery.data;
		if (!data) return [];
		const accentReview = data.genuine_review_count > 0;
		const accentWaiting = !accentReview && data.waiting_for_identity_count > 0;
		return [
			{
				label: 'Resolved automatically',
				value: data.automatically_resolved_count.toLocaleString()
			},
			{
				label: 'Waiting for identity',
				value: data.waiting_for_identity_count.toLocaleString(),
				accent: accentWaiting
			},
			{
				label: 'Needs judgement',
				value: data.genuine_review_count.toLocaleString(),
				accent: accentReview
			},
			{
				label: 'Provider conflicts',
				value: data.provider_conflict_count.toLocaleString()
			}
		];
	});

	// Sync external URL changes (e.g. back/forward navigation) without clobbering
	// active local typing while a search debounce is pending.
	$effect(() => {
		const nextKey = `${urlFilterState}|${urlSearch}|${urlSelectedGroupId ?? ''}`;
		if (nextKey === lastUrlKey) return;
		lastUrlKey = nextKey;
		filterState = urlFilterState;
		search = urlSearch;
		debouncedSearch = urlSearch.trim();
		selectedGroupId = urlSelectedGroupId;
	});

	onMount(() => {
		const media = window.matchMedia('(min-width: 64rem)');
		const update = () => {
			isWide = media.matches;
		};
		update();
		media.addEventListener('change', update);
		return () => media.removeEventListener('change', update);
	});

	onDestroy(() => {
		if (searchTimer) clearTimeout(searchTimer);
	});

	function stateLabel(state: ArtistReconciliationGroupState): string {
		return stateOptions.find((option) => option.value === state)?.label ?? state;
	}

	const basisLabels: Record<NonNullable<ArtistDuplicateGroupSummary['merge_basis']>, string> = {
		musicbrainz_proof: 'MusicBrainz proof',
		same_name: 'Same name',
		v2_placeholder: 'v2 upgrade'
	};

	function stateTone(
		state: ArtistReconciliationGroupState
	): 'success' | 'info' | 'neutral' | 'warning' {
		if (state === 'resolved_automatically') return 'success';
		if (state === 'waiting_for_identity') return 'info';
		if (state === 'same_name_only') return 'neutral';
		return 'warning';
	}

	function compactId(value: string): string {
		return value.length > 18 ? `${value.slice(0, 8)}…${value.slice(-6)}` : value;
	}

	function syncUrl(options: { clearGroup?: boolean } = {}): void {
		const params = new SvelteURLSearchParams();
		const nextGroupId = options.clearGroup ? null : effectiveGroupId;
		if (filterState) params.set('state', filterState);
		if (debouncedSearch) params.set('q', debouncedSearch);
		if (nextGroupId) params.set('group', nextGroupId);
		lastUrlKey = `${filterState}|${debouncedSearch}|${nextGroupId ?? ''}`;
		void goto(
			withBasePath(`/library/management/artists${params.size ? `?${params.toString()}` : ''}`),
			{
				noScroll: true,
				keepFocus: true,
				replaceState: true
			}
		);
	}

	function handleSearchInput(): void {
		if (searchTimer) clearTimeout(searchTimer);
		const trimmed = search.trim();
		searchTimer = setTimeout(() => {
			searchTimer = null;
			if (debouncedSearch === trimmed) return;
			debouncedSearch = trimmed;
			selectedGroupId = null;
			providerChoice = 'retain_survivor';
			syncUrl({ clearGroup: true });
		}, SEARCH_DEBOUNCE_MS);
	}

	function handleStateChange(nextState: ArtistReconciliationGroupState | ''): void {
		filterState = nextState;
		selectedGroupId = null;
		providerChoice = 'retain_survivor';
		syncUrl({ clearGroup: true });
	}

	function clearFilters(): void {
		if (searchTimer) {
			clearTimeout(searchTimer);
			searchTimer = null;
		}
		search = '';
		debouncedSearch = '';
		filterState = '';
		selectedGroupId = null;
		providerChoice = 'retain_survivor';
		syncUrl({ clearGroup: true });
	}

	function selectGroup(group: ArtistDuplicateGroupSummary): void {
		selectedGroupId = group.id;
		survivingId = group.recommended_survivor_id ?? group.members[0]?.id ?? '';
		providerChoice = 'retain_survivor';
		previewResult = null;
		previewRequest = null;
		stalePreview = false;
		confirmed = false;
		syncUrl();
	}

	function mergeRequest() {
		if (!detail || !effectiveSurvivorId) return null;
		return {
			source_artist_ids: detail.members.map((member) => member.id),
			surviving_artist_id: effectiveSurvivorId,
			expected_revisions: detail.member_revisions
		};
	}

	async function openMerge(): Promise<void> {
		const request = mergeRequest();
		if (!request) return;
		providerChoice = 'retain_survivor';
		confirmed = false;
		stalePreview = false;
		previewResult = null;
		previewRequest = request;
		previewSequence += 1;
		try {
			previewResult = await previewArtist.mutateAsync({
				...request,
				provider_choice: providerChoice
			});
			mergeOpen = true;
		} catch {
			previewResult = null;
			previewRequest = null;
		}
	}

	// The preview token covers the provider choice, so a changed choice is
	// previewed again before it can be applied.
	// Only the latest request's answer counts: a slower, older preview
	// must not replace the one for the current choice.
	let previewSequence = 0;
	async function chooseProvider(choice: 'detach' | 'retain_survivor'): Promise<void> {
		if (!previewRequest) return;
		providerChoice = choice;
		confirmed = false;
		previewResult = null;
		const request = previewRequest;
		const sequence = ++previewSequence;
		try {
			const result = await previewArtist.mutateAsync({ ...request, provider_choice: choice });
			if (sequence === previewSequence) previewResult = result;
		} catch {
			if (sequence === previewSequence) previewResult = null;
		}
	}

	async function mergeArtists(): Promise<void> {
		if (!previewRequest || !previewResult || !confirmed) return;
		try {
			await applyArtist.mutateAsync({
				...previewRequest,
				preview_token: previewResult.preview_token,
				provider_choice: providerChoice
			});
			mergeOpen = false;
			selectedGroupId = null;
			syncUrl({ clearGroup: true });
		} catch {
			confirmed = false;
			stalePreview = true;
			previewResult = null;
		}
	}

	async function dismissGroup(): Promise<void> {
		if (!detail) return;
		await dismissMutation.mutateAsync({
			groupId: detail.id,
			expectedMemberRevisions: detail.member_revisions
		});
		selectedGroupId = null;
		syncUrl({ clearGroup: true });
	}

	async function undoJoin(): Promise<void> {
		if (!detail) return;
		await undoMutation.mutateAsync({ groupId: detail.id });
		selectedGroupId = null;
		syncUrl({ clearGroup: true });
	}

	const previewArtist = createPreviewArtistMergeMutation();
	const applyArtist = createApplyArtistMergeMutation();
	const dismissMutation = createDismissArtistDuplicateGroupMutation();
	const undoMutation = createUndoArtistJoinMutation();
</script>

<div class="pb-14">
	<ListPageHeader
		compact
		eyebrow="Provider proof desk"
		title="Artist identity"
		lede="MusicBrainz proof merges artists. Records with the same name join by themselves, and you can undo that here. Other similar names never merge."
		backHref={withBasePath('/library/management?tab=activity')}
		backLabel="Back to Activity"
		backStyle="link"
	/>

	<div class="mx-auto w-full max-w-7xl space-y-5 px-4 pt-2 sm:px-6 lg:px-8">
		{#if progressQuery.isLoading}
			<div class="skeleton h-24 rounded-box"></div>
		{:else if progressQuery.isError}
			<div class="alert alert-error" role="alert">
				Could not load artist reconciliation progress.
			</div>
		{:else if progressStats.length > 0}
			<Card as="section" variant="bordered" padding="md">
				<StatRow stats={progressStats} label="Artist identity counts" phoneRows />
			</Card>
		{/if}

		<div
			class="flex flex-wrap items-center gap-2 rounded-box border border-line bg-base-200 p-3"
			role="search"
			aria-label="Filter artist groups"
		>
			<Input
				type="search"
				icon={Search}
				label="Search artist groups"
				class="min-w-0 flex-1 basis-56"
				bind:value={search}
				oninput={handleSearchInput}
				placeholder="Search names or local artists"
			/>
			<SelectField
				bare
				label="Evidence state"
				options={stateOptions}
				value={filterState}
				onchange={handleStateChange}
			/>
			{#if hasActiveFilters}
				<Button variant="ghost" size="sm" class="min-h-11 sm:min-h-9" onclick={clearFilters}>
					Clear filters
				</Button>
			{/if}
		</div>

		{#if groupsQuery.isLoading}
			<ArtistIdentityDeskSkeleton />
		{:else if groupsQuery.isError}
			<div class="alert alert-error" role="alert">Could not load artist identity groups.</div>
		{:else if !groups.length}
			<div class="rounded-box border border-line bg-base-200 px-6 py-14 text-center">
				<BadgeCheck class="mx-auto size-10 text-success" aria-hidden="true" />
				<h2 class="mt-3 font-display text-xl">No matching artist groups</h2>
				<p class="mx-auto mt-1 max-w-lg text-sm text-muted">
					{hasActiveFilters
						? 'Try clearing or widening the current filters.'
						: 'No artist identity groups need review right now.'}
				</p>
				{#if hasActiveFilters}
					<Button variant="outline" size="sm" class="mt-4" onclick={clearFilters}>
						Clear filters
					</Button>
				{/if}
			</div>
		{:else}
			<div class="grid items-start gap-5 lg:grid-cols-[minmax(0,1fr)_24rem]">
				<div class="space-y-3" aria-label="Artist identity dossiers">
					{#each groups as group (group.id)}
						{@const isSelected = selectedSummary?.id === group.id}
						<button
							type="button"
							aria-pressed={isSelected}
							class={[
								'w-full cursor-pointer rounded-box border p-4 text-left transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus',
								isSelected
									? 'border-action-edge bg-selected'
									: 'border-line bg-base-200 hover:bg-neutral'
							]}
							onclick={() => selectGroup(group)}
						>
							<div class="flex flex-wrap items-start justify-between gap-3">
								<div class="min-w-0">
									<p class="font-display text-lg">{group.display_name}</p>
									<p class="mt-1 font-mono text-xs text-muted tabular-nums">
										{group.member_count} local records<span aria-hidden="true">
											&nbsp;·&nbsp;
										</span>{group.affected_reference_count.toLocaleString()} references
									</p>
								</div>
								<StatusChip tone={stateTone(group.state)}>{stateLabel(group.state)}</StatusChip>
							</div>
							<div class="mt-3 flex flex-wrap gap-2">
								{#each group.members as member (member.id)}
									<span
										class="rounded-field border border-line bg-base-100 px-2 py-0.5 font-mono text-xs"
									>
										{member.name}<span aria-hidden="true">&nbsp;·&nbsp;</span>{compactId(member.id)}
									</span>
								{/each}
							</div>
						</button>
						{#if !isWide && isSelected}
							<div class="pt-1">
								{@render identityInspector()}
							</div>
						{/if}
					{/each}
					{#if groupsQuery.hasNextPage}
						<Button
							variant="outline"
							class="w-full"
							disabled={groupsQuery.isFetchingNextPage}
							onclick={() => void groupsQuery.fetchNextPage()}
						>
							{groupsQuery.isFetchingNextPage ? 'Loading…' : 'Load more groups'}
						</Button>
					{/if}
				</div>

				{#snippet identityInspector()}
					<aside class={isWide ? 'sticky top-24' : ''} aria-label="Artist identity inspector">
						{#if !selectedSummary}
							<Card variant="bordered" class="text-center">
								<FingerprintPattern class="mx-auto size-8 text-muted" aria-hidden="true" />
								<p class="mt-3 font-semibold">Select a dossier</p>
								<p class="mt-1 text-sm text-muted">
									Inspect evidence and persisted references here.
								</p>
							</Card>
						{:else if detailQuery.isLoading}
							<div class="skeleton h-96 rounded-box"></div>
						{:else if detailQuery.isError || !detail}
							<div class="alert alert-error" role="alert">Could not load this artist dossier.</div>
						{:else}
							<div
								class={[
									'flex flex-col overflow-hidden rounded-box border border-line bg-base-200',
									isWide && 'max-h-[calc(100vh-8rem)]'
								]}
							>
								<header class="shrink-0 border-b border-line p-4">
									<div class="flex items-start justify-between gap-3">
										<div class="min-w-0">
											<p class="font-mono text-xs tracking-wider text-muted uppercase">
												Evidence dossier
											</p>
											<h2 class="mt-1 font-display text-xl">{detail.display_name}</h2>
										</div>
										<StatusChip tone={stateTone(detail.state)}>
											{stateLabel(detail.state)}
										</StatusChip>
									</div>
									<p class="mt-2 text-sm text-muted">{detail.reason.message}</p>
									<p class="mt-1 text-sm text-muted">{detail.reason.action}</p>
									{#if detail.merge_basis}
										<p class="mt-2 text-sm">
											<span class="text-muted">Merged on</span>
											<strong>{basisLabels[detail.merge_basis]}</strong>
										</p>
									{/if}
								</header>

								<div class={['space-y-5 p-4', isWide && 'min-h-0 flex-1 overflow-y-auto']}>
									<section aria-labelledby="local-records-title">
										<h3
											id="local-records-title"
											class="flex items-center gap-2 text-sm font-semibold"
										>
											<UsersRound class="size-4 text-muted" aria-hidden="true" /> Local records
										</h3>
										<div class="mt-2 space-y-2">
											{#each detail.members as member (member.id)}
												{@const chosen =
													detail.state !== 'resolved_automatically' &&
													effectiveSurvivorId === member.id}
												<label
													class={[
														'block rounded-field border p-3 transition-colors',
														detail.state !== 'resolved_automatically' && 'cursor-pointer',
														chosen
															? 'border-action-edge bg-selected'
															: 'border-line bg-base-100 hover:bg-neutral'
													]}
												>
													<span class="flex items-start gap-2">
														{#if detail.state !== 'resolved_automatically'}
															<input
																type="radio"
																class="radio radio-sm mt-0.5"
																name="artist-merge-survivor"
																checked={effectiveSurvivorId === member.id}
																onchange={() => (survivingId = member.id)}
																value={member.id}
															/>
														{/if}
														<span class="min-w-0 flex-1">
															<strong>{member.name}</strong>{#if member.disambiguation}<span
																	class="block text-xs text-muted"
																>
																	{member.disambiguation}
																</span>{/if}<span
																class="block font-mono text-xs break-all text-muted"
															>
																{member.id}<span aria-hidden="true">&nbsp;·&nbsp;</span>revision
																{member.row_revision}
															</span>
														</span>
													</span>
													<span class="mt-2 block font-mono text-xs text-muted tabular-nums">
														{member.album_credit_count} album<span aria-hidden="true">
															&nbsp;·&nbsp;
														</span>{member.track_credit_count} track credits<span
															aria-hidden="true"
														>
															&nbsp;·&nbsp;
														</span>{member.proven_credit_count}/{member.active_credit_count} proven
													</span>
													{#if member.provider_mbid}<span
															class="mt-1 block font-mono text-xs break-all text-primary"
														>
															MusicBrainz {member.provider_mbid}
														</span>{/if}
												</label>
											{/each}
										</div>
									</section>

									<section aria-labelledby="references-title">
										<h3 id="references-title" class="text-sm font-semibold">
											References that would move
										</h3>
										<dl class="mt-2 grid grid-cols-2 gap-2 text-sm">
											{#each Object.entries(detail.reference_counts) as [kind, count] (kind)}
												<div class="rounded-field border border-line bg-base-100 p-2.5">
													<dt class="text-xs text-muted">{kind.replaceAll('_', ' ')}</dt>
													<dd class="font-mono font-semibold tabular-nums">{count}</dd>
												</div>
											{/each}
										</dl>
									</section>

									<section aria-labelledby="provider-evidence-title">
										<h3
											id="provider-evidence-title"
											class="flex items-center gap-2 text-sm font-semibold"
										>
											<FingerprintPattern class="size-4 text-muted" aria-hidden="true" /> Exact provider
											evidence
										</h3>
										{#if detail.evidence.length}
											<ul class="mt-2 space-y-2 text-sm">
												{#each detail.evidence as item (`${item.subject_kind}:${item.subject_id}:${item.artist_mbid}`)}
													<li class="rounded-field border border-line bg-base-100 p-2.5">
														<strong>{item.subject_name}</strong>
														<span class="block text-xs text-muted">
															{item.subject_kind} credit "{item.credited_name}{item.join_phrase}"
														</span>
														<span class="block font-mono text-xs break-all text-primary">
															{item.artist_mbid}
														</span>
													</li>
												{/each}
											</ul>
										{:else}
											<p
												class="mt-2 flex gap-2 rounded-field border border-warning/40 bg-warning/10 p-3 text-sm"
											>
												<ShieldQuestionMark
													class="size-4 shrink-0 text-warning"
													aria-hidden="true"
												/>
												No complete provider proof is stored for this group.
											</p>
										{/if}
									</section>

									{#if detail.releases.length}
										<section aria-labelledby="release-work-title">
											<h3 id="release-work-title" class="text-sm font-semibold">
												Release identity work
											</h3>
											<ul class="mt-2 space-y-2 text-sm">
												{#each detail.releases as release (release.id)}
													<li
														class="flex items-center justify-between gap-2 rounded-field border border-line bg-base-100 p-2.5"
													>
														<span class="min-w-0">
															{release.name}<span class="block text-xs text-muted">
																{release.identity_ready
																	? release.exact_track_mapping_ready
																		? 'Exact release and tracks matched'
																		: 'Needs exact track mapping'
																	: 'Needs release identification'}
															</span>
														</span>
														<IconButton
															size="xs"
															shape="square"
															icon={ArrowUpRight}
															label={`Open ${release.name}`}
															href={withBasePath(`/album/${release.id}`)}
														/>
													</li>
												{/each}
											</ul>
										</section>
									{/if}
								</div>

								{#if detail.can_undo || detail.state !== 'resolved_automatically'}
									<footer class="shrink-0 space-y-2 border-t border-line bg-base-200 p-4">
										{#if detail.can_undo}
											<Button
												variant="outline"
												icon={Undo2}
												class="w-full"
												disabled={undoMutation.isPending}
												onclick={() => (undoOpen = true)}
											>
												Undo this join
											</Button>
										{/if}

										{#if detail.state !== 'resolved_automatically'}
											<Button
												variant="primary"
												icon={Merge}
												class="w-full"
												disabled={!effectiveSurvivorId || previewArtist.isPending}
												onclick={() => void openMerge()}
											>
												Preview group merge
											</Button>
											<Button
												variant="ghost"
												icon={Split}
												class="w-full"
												disabled={dismissMutation.isPending}
												onclick={() => (dismissOpen = true)}
											>
												Mark records as distinct
											</Button>
										{/if}
									</footer>
								{/if}
							</div>
						{/if}
					</aside>
				{/snippet}

				{#if isWide}
					{@render identityInspector()}
				{/if}
			</div>
		{/if}
	</div>
</div>

<Modal bind:open={mergeOpen} title="Confirm artist group merge" size="lg" focusTitle>
	{#if stalePreview}
		<div class="alert alert-warning">
			<CircleAlert class="size-4 shrink-0" aria-hidden="true" /> The records changed after preview. Close
			this dialog and create a fresh preview.
		</div>
	{:else if previewResult}
		<p class="text-sm text-muted">
			{previewResult.aliases.length} retired IDs will remain aliases. Files, tags, artwork, and paths
			are untouched.
		</p>
		<div class="mt-4 grid gap-3 sm:grid-cols-2" aria-label="Artist merge identities">
			<div class="rounded-box border border-action-edge bg-selected p-3">
				<p class="font-mono text-xs font-semibold tracking-wide text-primary uppercase">
					Chosen survivor
				</p>
				{#if chosenSurvivor}
					<p class="mt-1 font-semibold">{chosenSurvivor.name}</p>
					<p class="font-mono text-xs break-all text-muted">
						{chosenSurvivor.id}
					</p>
					{#if chosenSurvivor.provider_mbid}
						<p class="mt-1 font-mono text-xs break-all text-primary">
							MusicBrainz {chosenSurvivor.provider_mbid}
						</p>
					{/if}
				{/if}
			</div>
			<div class="rounded-box border border-line bg-base-100 p-3">
				<p class="font-mono text-xs font-semibold tracking-wide text-muted uppercase">
					Retired records · {retiredMembers.length}
				</p>
				<ul class="mt-1 space-y-1">
					{#each retiredMembers as member (member.id)}
						<li>
							<span class="font-semibold">{member.name}</span>
							<span class="block font-mono text-xs break-all text-muted">
								{member.id}
							</span>
						</li>
					{/each}
				</ul>
			</div>
		</div>
		<dl class="mt-4 grid grid-cols-2 gap-2 text-sm sm:grid-cols-3">
			{#each Object.entries(previewResult.reference_counts) as [kind, count] (kind)}
				<div class="rounded-field border border-line bg-base-100 p-2.5">
					<dt class="text-xs text-muted">{kind.replaceAll('_', ' ')}</dt>
					<dd class="font-mono font-semibold tabular-nums">{count}</dd>
				</div>
			{/each}
		</dl>
		{#if previewResult.identity_conflicts.length}
			<fieldset class="mt-4 rounded-box border border-warning/40 p-3">
				<legend class="px-1 font-semibold">Provider identity conflict</legend>
				<label class="mt-2 flex gap-2 text-sm">
					<input
						type="radio"
						class="radio radio-sm"
						name="provider-choice"
						checked={providerChoice === 'retain_survivor'}
						onchange={() => void chooseProvider('retain_survivor')}
					/> Keep the chosen survivor's provider identity
				</label>
				<label class="mt-2 flex gap-2 text-sm">
					<input
						type="radio"
						class="radio radio-sm"
						name="provider-choice"
						checked={providerChoice === 'detach'}
						onchange={() => void chooseProvider('detach')}
					/> Detach conflicting provider identities
				</label>
			</fieldset>
		{/if}
		<label class="mt-4 flex items-start gap-2 text-sm">
			<input type="checkbox" class="checkbox checkbox-sm mt-0.5" bind:checked={confirmed} /> Merge all
			records in this dossier and preserve retired IDs as aliases.
		</label>
	{/if}
	{#snippet actions()}
		<Button variant="ghost" onclick={() => (mergeOpen = false)}>Cancel</Button>
		<Button
			variant="primary"
			disabled={!previewResult || !confirmed || applyArtist.isPending || previewArtist.isPending}
			onclick={() => void mergeArtists()}
		>
			Merge artists
		</Button>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={dismissOpen}
	title="Keep these artists distinct?"
	message="This dismisses the current record revisions as a candidate group. If any of these records changes, the evidence can be reviewed again."
	confirmLabel="Mark as distinct"
	focusTitle
	pending={dismissMutation.isPending}
	onconfirm={dismissGroup}
/>

<ConfirmDialog
	bind:open={undoOpen}
	title="Split these artists apart?"
	message="Each record gets back its songs, plays, favorites and ratings, and they stay apart from now on. Anything added since the join stays where it is."
	confirmLabel="Undo join"
	focusTitle
	pending={undoMutation.isPending}
	onconfirm={undoJoin}
/>
