<script lang="ts">
	import { applyEffects, catalogChanged } from '$lib/queries/effects';
	import {
		TriangleAlert,
		Check,
		CircleDot,
		Disc3,
		FilePenLine,
		FolderHeart,
		History,
		ListMusic,
		RotateCcw,
		Trash2
	} from 'lucide-svelte';
	import type { PageData } from './$types';
	import type { LibraryContribution, ReleaseDraft } from '$lib/features/library/queries/types';
	import type { components } from '$lib/api/v3/openapi';
	import ContributionDiscogsSource from '$lib/features/library/components/ContributionDiscogsSource.svelte';
	import ContributionDiscogsComparison from '$lib/features/library/components/ContributionDiscogsComparison.svelte';
	import ContributionMusicBrainzReview from '$lib/features/library/components/ContributionMusicBrainzReview.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { getLibraryContributionQuery } from '$lib/features/library/queries/LibraryContributionQueries.svelte';
	import {
		createCancelLibraryContributionMutation,
		createRebuildLibraryContributionMutation,
		createUpdateLibraryContributionMutation
	} from '$lib/features/library/queries/LibraryContributionMutations.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import { guardUnsaved } from '$lib/ui/settingsSection.svelte';

	type ReleaseTextField = components['schemas']['ReleaseTextField'];
	type ContributionState = components['schemas']['ContributionState'];
	type StepStatus = 'completed' | 'current' | 'upcoming';

	interface StageItem {
		id: 'sources' | 'compare' | 'duplicates' | 'review' | 'musicbrainz';
		label: string;
		detail: string;
		status: StepStatus;
	}

	const STAGE_DEFS = [
		{ id: 'sources', label: 'Sources', detail: 'Local metadata' },
		{ id: 'compare', label: 'Compare', detail: 'Review and correct' },
		{ id: 'duplicates', label: 'Duplicates', detail: 'MusicBrainz check' },
		{ id: 'review', label: 'Review', detail: 'Release preview' },
		{ id: 'musicbrainz', label: 'MusicBrainz', detail: 'Submit and verify' }
	] as const;

	let { data }: { data: PageData } = $props();
	const contributionQuery = getLibraryContributionQuery(() => data.contributionId);
	const saveMutation = createUpdateLibraryContributionMutation();
	const rebuildMutation = createRebuildLibraryContributionMutation();
	const cancelMutation = createCancelLibraryContributionMutation();
	const contribution = $derived(contributionQuery.data);
	let draft = $state<ReleaseDraft | null>(null);
	let loadedDraft = $state<ReleaseDraft | null>(null);
	let loadedRevision = $state(0);
	let cancelOpen = $state(false);

	const mediaCount = $derived(contribution?.local_snapshot.media.length ?? 0);
	const trackCount = $derived(
		contribution?.local_snapshot.media.reduce((total, medium) => total + medium.tracks.length, 0) ??
			0
	);
	const canEdit = $derived(
		Boolean(
			authStore.isTrusted &&
			contribution &&
			['draft', 'ready', 'needs_review'].includes(contribution.state) &&
			contribution.next_actions.includes('edit_draft')
		)
	);
	const draftIsDirty = $derived(
		Boolean(
			canEdit && draft && loadedDraft && JSON.stringify(draft) !== JSON.stringify(loadedDraft)
		)
	);
	const canUseProviderActions = $derived(authStore.isTrusted && !draftIsDirty);
	const capturedAt = $derived(
		contribution ? new Date(contribution.local_snapshot.captured_at * 1000).toLocaleString() : ''
	);

	guardUnsaved({
		get dirty() {
			return draftIsDirty;
		},
		discard: discardLocalEdits
	});

	$effect(() => {
		if (
			contribution &&
			contribution.row_revision !== loadedRevision &&
			(!draftIsDirty || JSON.stringify(draft) === JSON.stringify(contribution.draft))
		) {
			draft = structuredClone(contribution.draft);
			loadedDraft = structuredClone(contribution.draft);
			loadedRevision = contribution.row_revision;
		}
	});

	// Catalog views (library grid, artist pages, home, discover) change exactly
	// once per contribution: when the album lands as `linked`. Track the observed
	// state per contribution id so the sweep fires once on the non-linked ->
	// linked transition (poll-detected server-side verification included), and
	// never on plain revisits of an already-linked contribution. Explicit
	// client-initiated links also sweep via createAttachExistingMusicBrainzReleaseMutation.
	let lastObservedLink: { id: string; state: string | null } = { id: '', state: null };
	let linkCatalogSwept = false;
	$effect(() => {
		const id = contribution?.id ?? '';
		const state = contribution?.state ?? null;
		if (id !== lastObservedLink.id) {
			lastObservedLink = { id, state };
			return;
		}
		if (
			state === 'linked' &&
			lastObservedLink.state !== null &&
			lastObservedLink.state !== 'linked' &&
			!linkCatalogSwept
		) {
			linkCatalogSwept = true;
			void applyEffects(catalogChanged(authStore.user?.id));
		}
		lastObservedLink = { id, state };
	});

	function deriveStages(record: LibraryContribution): StageItem[] {
		const hasDiscogs = Boolean(record.discogs_source?.release);
		const hasFreshDuplicateCheck = Boolean(
			record.duplicate_result && record.duplicate_result.input_revision === record.input_revision
		);
		const hasExactDuplicate = Boolean(
			hasFreshDuplicateCheck &&
			record.duplicate_result?.candidates.some((candidate) => candidate.exact)
		);

		let currentIndex: number;
		let allCompleted = false;

		switch (record.state) {
			case 'linked':
				currentIndex = STAGE_DEFS.length;
				allCompleted = true;
				break;
			case 'verifying':
			case 'seeded':
				currentIndex = 4;
				break;
			case 'ready':
				currentIndex = 3;
				break;
			case 'needs_review':
				currentIndex = record.result_release_mbid ? 4 : 2;
				break;
			case 'stale':
				currentIndex = 0;
				break;
			case 'cancelled':
				currentIndex = -1;
				break;
			case 'draft':
			default:
				if (hasFreshDuplicateCheck) {
					currentIndex = hasExactDuplicate ? 2 : 3;
				} else if (hasDiscogs) {
					currentIndex = 1;
				} else {
					currentIndex = 0;
				}
				break;
		}

		return STAGE_DEFS.map((def, index) => ({
			...def,
			status: allCompleted
				? 'completed'
				: currentIndex < 0
					? 'upcoming'
					: index < currentIndex
						? 'completed'
						: index === currentIndex
							? 'current'
							: 'upcoming'
		}));
	}

	function stateChipTone(
		state: ContributionState
	): 'success' | 'info' | 'warning' | 'neutral' | 'action' {
		switch (state) {
			case 'linked':
				return 'success';
			case 'verifying':
			case 'seeded':
				return 'info';
			case 'ready':
				return 'action';
			case 'needs_review':
			case 'stale':
				return 'warning';
			case 'cancelled':
			case 'draft':
			default:
				return 'neutral';
		}
	}

	const stages = $derived<StageItem[]>(contribution ? deriveStages(contribution) : []);

	function changeField(field: ReleaseTextField, value: string): void {
		field.value = value.trim() ? value : null;
		field.source = 'entered_here';
	}

	function useReleaseValue(
		field:
			| 'title'
			| 'artist_credit'
			| 'release_date'
			| 'country'
			| 'label'
			| 'catalogue_number'
			| 'barcode',
		value: string | null,
		source: 'local' | 'discogs'
	): void {
		if (!draft) return;
		draft[field].value = value;
		draft[field].source = source;
	}

	function useMediumValue(
		position: number,
		field: 'title' | 'format',
		value: string | null,
		source: 'local' | 'discogs'
	): void {
		const medium = draft?.media.find((item) => item.position === position);
		if (!medium) return;
		medium[field].value = value;
		medium[field].source = source;
	}

	function useTrackValues(
		localTrackId: string,
		title: string | null,
		artistName: string | null,
		source: 'local' | 'discogs'
	): void {
		const track = draft?.media
			.flatMap((medium) => medium.tracks)
			.find((item) => item.local_track_id === localTrackId);
		if (!track) return;
		track.title.value = title;
		track.title.source = source;
		track.artist_name.value = artistName;
		track.artist_name.source = source;
	}

	function discardLocalEdits(): void {
		if (!contribution) return;
		draft = structuredClone(contribution.draft);
		loadedDraft = structuredClone(contribution.draft);
		loadedRevision = contribution.row_revision;
	}

	function save(): void {
		if (!contribution || !draft || saveMutation.isPending) return;
		const snapshot = $state.snapshot(draft);
		saveMutation.mutate(
			{
				contributionId: contribution.id,
				expectedRowRevision: loadedRevision,
				draft: snapshot
			},
			{
				onSuccess(saved) {
					const normalized = structuredClone(saved.draft);
					loadedDraft = structuredClone(normalized);
					loadedRevision = saved.row_revision;
					if (!draft || JSON.stringify($state.snapshot(draft)) === JSON.stringify(snapshot)) {
						draft = normalized;
					}
				}
			}
		);
	}

	function rebuild(): void {
		if (!contribution || rebuildMutation.isPending) return;
		rebuildMutation.mutate({
			contributionId: contribution.id,
			expectedRowRevision: contribution.row_revision
		});
	}

	// Resolves once the cancel lands, so the dialog stays open until then.
	function cancel(): Promise<void> {
		const current = contribution;
		if (!current) return Promise.resolve();
		return new Promise((resolve, reject) =>
			cancelMutation.mutate(
				{ contributionId: current.id, expectedRowRevision: current.row_revision },
				{ onSuccess: () => resolve(), onError: reject }
			)
		);
	}
</script>

<svelte:head><title>MusicBrainz contribution - DroppedNeedle</title></svelte:head>

<div class="min-h-[calc(100vh-200px)] pb-16">
	{#if contribution}
		<ListPageHeader
			compact
			fitTitle
			eyebrow="Prepare a MusicBrainz release"
			title={contribution.local_snapshot.title || 'Untitled local album'}
			lede="Check what DroppedNeedle read from your files. Your corrections are saved to this draft only and won't change the album or its files."
			backHref={withBasePath(`/album/${contribution.local_album_id}`)}
			backLabel="Back to album"
			backStyle="link"
		>
			{#snippet actions()}
				<StatusChip
					tone={stateChipTone(contribution.state)}
					icon={CircleDot}
					class="justify-self-start"
				>
					{contribution.state.replace('_', ' ')}
				</StatusChip>
			{/snippet}
		</ListPageHeader>
	{:else}
		<ListPageHeader
			compact
			title="MusicBrainz contribution"
			backHref={withBasePath('/library')}
			backLabel="Back to library"
			backStyle="link"
		/>
	{/if}

	<div class="mx-auto w-full max-w-7xl px-4 pt-2 sm:px-6 lg:px-8">
		{#if contributionQuery.isLoading}
			<div class="grid gap-6 lg:grid-cols-[15rem_minmax(0,1fr)]" role="status" aria-busy="true">
				<div class="space-y-3">
					<div class="skeleton h-12 w-full rounded-box lg:h-72"></div>
				</div>
				<div class="space-y-5">
					<div class="skeleton h-20 w-full rounded-box"></div>
					<div class="skeleton h-64 w-full rounded-box"></div>
					<div class="skeleton h-80 w-full rounded-box"></div>
				</div>
			</div>
		{:else if contributionQuery.isError || !contribution}
			<div class="mx-auto max-w-xl py-16">
				<div class="alert alert-error" role="alert">
					<TriangleAlert class="size-5 shrink-0" aria-hidden="true" />
					<div>
						<h2 class="font-bold">Couldn't open this contribution</h2>
						<p class="text-sm">
							It may have been removed, or the album is no longer in the library.
						</p>
					</div>
					<Button size="sm" onclick={() => contributionQuery.refetch()}>Retry</Button>
				</div>
			</div>
		{:else}
			<div class="grid gap-6 lg:grid-cols-[15rem_minmax(0,1fr)] lg:items-start">
				<aside class="min-w-0 lg:sticky lg:top-5" aria-label="Contribution progress">
					<div class="rounded-box border border-line bg-base-200 p-2 lg:p-4">
						<p
							class="hidden font-mono text-xs font-semibold tracking-[0.18em] text-muted uppercase lg:block"
						>
							Contribution steps
						</p>
						<ol
							class="flex items-center gap-1.5 overflow-x-auto lg:mt-3 lg:flex-col lg:items-stretch lg:gap-1 lg:overflow-visible"
						>
							{#each stages as stage, index (stage.id)}
								<li
									data-step-status={stage.status}
									aria-current={stage.status === 'current' ? 'step' : undefined}
									class={[
										'flex shrink-0 items-center gap-2 rounded-field border px-2.5 py-2 lg:grid lg:grid-cols-[1.5rem_minmax(0,1fr)] lg:items-start lg:gap-2.5 lg:px-2.5 lg:py-2.5',
										stage.status === 'current'
											? 'border-action-edge bg-selected text-base-content'
											: stage.status === 'completed'
												? 'border-line bg-base-100 text-base-content'
												: 'border-transparent text-muted'
									]}
								>
									<span
										class={[
											'grid size-6 shrink-0 place-items-center rounded-full border font-mono text-xs font-bold',
											stage.status === 'completed'
												? 'border-success bg-success/15 text-success'
												: stage.status === 'current'
													? 'border-action-edge bg-action text-action-content'
													: 'border-edge bg-base-100 text-muted'
										]}
										aria-hidden="true"
									>
										{#if stage.status === 'completed'}
											<Check class="size-3.5" />
										{:else}
											{index + 1}
										{/if}
									</span>
									<span class="min-w-0">
										<span class="block text-xs font-semibold whitespace-nowrap lg:text-sm">
											{stage.label}
										</span>
										<span class="hidden text-xs text-muted lg:block">{stage.detail}</span>
									</span>
								</li>
							{/each}
						</ol>
					</div>
				</aside>

				<div class="min-w-0 space-y-6">
					<dl
						aria-label="Local snapshot facts"
						class="grid divide-y divide-line overflow-hidden rounded-box border border-line bg-base-200 sm:grid-cols-3 sm:divide-x sm:divide-y-0"
					>
						<div class="min-w-0 px-4 py-3 sm:px-5">
							<dt class="font-mono text-xs tracking-wider text-muted uppercase">Artist credit</dt>
							<dd class="mt-0.5 truncate text-sm font-semibold">
								{contribution.local_snapshot.album_artist_name || 'Missing'}
							</dd>
						</div>
						<div class="min-w-0 px-4 py-3 sm:px-5">
							<dt class="font-mono text-xs tracking-wider text-muted uppercase">
								Media and tracks
							</dt>
							<dd class="mt-0.5 font-mono text-sm font-semibold tabular-nums">
								{mediaCount}
								{mediaCount === 1 ? 'medium' : 'media'}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span>{trackCount}
								{trackCount === 1 ? 'track' : 'tracks'}
							</dd>
						</div>
						<div class="min-w-0 px-4 py-3 sm:px-5">
							<dt class="font-mono text-xs tracking-wider text-muted uppercase">Local snapshot</dt>
							<dd class="mt-0.5 truncate font-mono text-sm font-semibold tabular-nums">
								{capturedAt}
							</dd>
						</div>
					</dl>

					{#if contribution.state === 'stale'}
						<section
							class="rounded-box border border-warning/40 bg-warning/10 p-5"
							aria-labelledby="stale-title"
						>
							<div class="flex items-start gap-3">
								<History class="mt-0.5 size-5 shrink-0 text-warning" aria-hidden="true" />
								<div class="min-w-0 flex-1">
									<h2 id="stale-title" class="font-bold">The local album changed</h2>
									<p class="mt-1 text-sm text-muted">
										Rebuild the draft before continuing. The previous version stays in the audit
										history.
									</p>
									{#if contribution.next_actions.includes('rebuild')}
										<Button
											variant="primary"
											size="sm"
											icon={RotateCcw}
											class="mt-4"
											loading={rebuildMutation.isPending}
											onclick={rebuild}
										>
											Rebuild draft
										</Button>
									{/if}
								</div>
							</div>
						</section>
					{:else if contribution.state === 'cancelled'}
						<Card variant="bordered" as="section" class="text-center">
							<Trash2 class="mx-auto size-8 text-muted" aria-hidden="true" />
							<h2 class="mt-1 text-lg font-bold">This contribution was cancelled</h2>
							<p class="text-sm text-muted">You can start a fresh draft from the album page.</p>
						</Card>
					{:else if draft}
						{@const currentDraft = draft}
						{#if draftIsDirty}
							<div class="alert alert-info" role="status">
								<FilePenLine class="size-5 shrink-0" aria-hidden="true" />
								<div class="min-w-0 flex-1">
									<p class="font-semibold">Save this draft before checking provider data</p>
									<p class="text-sm">Discogs and MusicBrainz actions use the last saved version.</p>
								</div>
								<Button variant="ghost" size="sm" onclick={discardLocalEdits}>Discard edits</Button>
							</div>
						{/if}
						<Card variant="bordered" padding="none" as="section" aria-label="Local metadata">
							<div
								class="flex flex-wrap items-start justify-between gap-3 border-b border-line px-5 py-4 sm:px-6"
							>
								<div class="flex items-start gap-3">
									<div
										class="grid size-10 shrink-0 place-items-center rounded-box border border-line bg-base-100 text-primary"
										aria-hidden="true"
									>
										<FolderHeart class="size-5" />
									</div>
									<div>
										<h2 class="font-bold">Local metadata</h2>
										<p class="text-sm text-muted">Read from the indexed audio files</p>
									</div>
								</div>
								<StatusChip tone="success" icon={Check}>Current</StatusChip>
							</div>
							<div class="grid gap-4 p-5 sm:grid-cols-2 sm:p-6">
								<div class="sm:col-span-2">
									{@render draftField('Release title', currentDraft.title, {
										help: currentDraft.title.source.replace('_', ' ')
									})}
								</div>
								{@render draftField('Artist credit', currentDraft.artist_credit)}
								{@render draftField('Release date', currentDraft.release_date, {
									placeholder: 'YYYY, YYYY-MM, or YYYY-MM-DD'
								})}
								{@render draftField('Country', currentDraft.country)}
								{@render draftField('Label', currentDraft.label)}
								{@render draftField('Catalogue number', currentDraft.catalogue_number)}
								{@render draftField('Barcode', currentDraft.barcode, { inputmode: 'numeric' })}
								{@render draftField('Packaging', currentDraft.packaging)}
							</div>
						</Card>

						<ContributionDiscogsSource {contribution} canMutate={canUseProviderActions} />

						<ContributionDiscogsComparison
							{contribution}
							draft={currentDraft}
							canMutate={canUseProviderActions}
							onuse={useReleaseValue}
							onusemedium={useMediumValue}
							onusetrack={useTrackValues}
						/>

						<Card variant="bordered" padding="none" as="section" aria-label="Track list">
							<div class="flex items-center gap-3 border-b border-line px-5 py-4 sm:px-6">
								<ListMusic class="size-5 shrink-0 text-primary" aria-hidden="true" />
								<div>
									<h2 class="font-bold">Track list</h2>
									<p class="text-sm text-muted">Positions stay tied to the local album</p>
								</div>
							</div>
							<div class="divide-y divide-line">
								{#each currentDraft.media as medium (medium.position)}
									<div class="p-5 sm:p-6">
										<div class="mb-3 flex items-center gap-2">
											<Disc3 class="size-4 text-muted" aria-hidden="true" />
											<h3 class="font-mono text-xs font-bold tracking-wider uppercase">
												Medium {medium.position}
											</h3>
										</div>
										<div class="mb-4 grid gap-3 sm:grid-cols-2">
											{@render draftField('Medium title', medium.title, { size: 'sm' })}
											{@render draftField('MusicBrainz format', medium.format, {
												size: 'sm',
												placeholder: 'For example, CD or 12" Vinyl'
											})}
										</div>
										<div class="space-y-2">
											{#each medium.tracks as track (track.local_track_id)}
												<div
													class="grid gap-2 rounded-box border border-line bg-base-100 p-3 sm:grid-cols-[3rem_minmax(0,1fr)_minmax(10rem,0.65fr)] sm:items-center"
												>
													<span class="font-mono text-sm font-bold text-muted tabular-nums">
														{track.disc_number}.{track.track_number || '-'}
													</span>
													<Input
														size="sm"
														label="Title for track {track.track_number}"
														class="w-full"
														value={track.title.value ?? ''}
														disabled={!canEdit}
														oninput={(event) => changeField(track.title, event.currentTarget.value)}
													/>
													<Input
														size="sm"
														label="Artist for track {track.track_number}"
														class="w-full"
														value={track.artist_name.value ?? ''}
														disabled={!canEdit}
														oninput={(event) =>
															changeField(track.artist_name, event.currentTarget.value)}
													/>
												</div>
											{/each}
										</div>
									</div>
								{/each}
							</div>
						</Card>

						{#if contribution.validation.length}
							<section
								class="rounded-box border border-warning/40 bg-warning/10 p-5"
								aria-labelledby="validation-title"
							>
								<h2 id="validation-title" class="flex items-center gap-2 font-bold">
									<TriangleAlert class="size-4 text-warning" aria-hidden="true" /> Still needed
								</h2>
								<ul class="mt-2 list-inside list-disc text-sm text-muted">
									{#each contribution.validation as issue (issue.code + issue.field)}
										<li>{issue.message}</li>
									{/each}
								</ul>
							</section>
						{/if}

						<ContributionMusicBrainzReview {contribution} canMutate={canUseProviderActions} />

						{#if authStore.isTrusted && (contribution.next_actions.includes('cancel') || canEdit)}
							<SaveBar
								onsave={save}
								dirty={canEdit || contribution.next_actions.includes('cancel')}
								saving={saveMutation.isPending}
								disabled={!canEdit}
								saveLabel="Save draft"
								ondiscard={contribution.next_actions.includes('cancel')
									? () => (cancelOpen = true)
									: undefined}
								discardLabel="Cancel"
								status={{ tone: 'info', message: 'Changes stay in this contribution draft' }}
							/>
						{/if}
					{/if}
				</div>
			</div>
		{/if}
	</div>
</div>

<UnsavedChangesGuard />

<ConfirmDialog
	bind:open={cancelOpen}
	title="Cancel this contribution?"
	message="The draft will close. Your library and audio files won't be changed."
	confirmLabel="Cancel contribution"
	cancelLabel="Keep draft"
	tone="danger"
	pending={cancelMutation.isPending}
	onconfirm={cancel}
/>

{#snippet draftField(
	label: string,
	field: ReleaseTextField,
	extra: {
		help?: string;
		placeholder?: string;
		inputmode?: 'numeric';
		size?: 'sm' | 'md';
	} = {}
)}
	<Field {label} help={extra.help}>
		{#snippet children(control)}
			<Input
				{...control}
				{label}
				size={extra.size}
				class="w-full"
				value={field.value ?? ''}
				disabled={!canEdit}
				placeholder={extra.placeholder}
				inputmode={extra.inputmode}
				oninput={(event) => changeField(field, event.currentTarget.value)}
			/>
		{/snippet}
	</Field>
{/snippet}
