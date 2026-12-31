<script lang="ts">
	import { tick, untrack } from 'svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { FOR_EVERYONE } from '$lib/features/library/state/place';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import EditionList from './EditionList.svelte';
	import EditionListSkeleton from './EditionListSkeleton.svelte';
	import EditionFind from './EditionFind.svelte';
	import EditionNoneRight from './EditionNoneRight.svelte';
	import EditionCopyDetailPane from './EditionCopyDetailPane.svelte';
	import {
		LEFT_UNMANAGED_NOTE,
		SHEET_DESCRIPTION,
		USE_ANYWAY,
		USE_ANYWAY_NOTE,
		failureSentence,
		fitsNoFile,
		planFit
	} from './editionCopy';
	import { createEditionCopyQueries } from './editionCopyQueries.svelte';
	import { createEditionCopyActions } from './editionCopyActions.svelte';

	interface Props {
		open: boolean;
		copies: AlbumView[];
		groupMbid: string;
		onclose?: (movedTo: string | null) => void;
		backLabel?: string | null;
		onsettled?: () => void;
		oncopychange?: (survivorAlbumId: string) => void;
		onmerge?: () => void;
		onorganizefiles?: (albumId: string) => void;
		onUseLocalTags?: () => Promise<void> | void;
	}

	let {
		open = $bindable(false),
		copies,
		groupMbid,
		onclose,
		backLabel = null,
		onsettled,
		oncopychange,
		onmerge,
		onorganizefiles,
		onUseLocalTags
	}: Props = $props();

	const integrations = useIntegrationStatus();
	// "Any acquisition source is set up": slskd, Usenet or a plugin.
	const sourceReady = $derived(integrations.current.download_client);

	const userId = () => authStore.user?.id;
	const canEdit = $derived(authStore.isTrusted);
	const isAdmin = $derived(authStore.isAdmin);

	let copyId = $state('');
	let selected = $state<string | null>(null);
	let initialisedFor = '';
	let skipCopyReset = false;
	let step = $state<'list' | 'detail'>('list');
	let view = $state<'compare' | 'next' | 'handedBack'>('compare');
	let filter = $state('');
	let findTitle = $state('');
	let findArtist = $state('');
	let searchArgs = $state<{ title: string; artist: string } | null>(null);
	// A release group link pasted into "Not listed?": its editions are listed.
	let pastedGroup = $state<string | null>(null);
	let fits = $state<Record<string, string>>({});

	const data = createEditionCopyQueries({
		userId,
		open: () => open,
		copies: () => copies,
		groupMbid: () => groupMbid,
		copyId: () => copyId,
		selected: () => selected,
		canEdit: () => canEdit,
		searchArgs: () => searchArgs,
		pastedGroup: () => pastedGroup,
		filter: () => filter,
		fits: () => fits,
		view: () => view
	});

	const copyActions = createEditionCopyActions({
		userId,
		copyId: () => copyId,
		copy: () => data.copy,
		album: () => data.albumQuery.data,
		refetchAlbum: () => data.albumQuery.refetch(),
		group: () => data.group,
		groupMbid: () => groupMbid,
		status: () => data.status,
		selected: () => selected,
		selectedPlan: () => data.selectedPlan,
		lastRemoval: () => data.lastRemoval,
		onUseLocalTags: () => onUseLocalTags,
		onsettled: () => onsettled,
		setView: (next) => (view = next),
		setStep: (next) => (step = next),
		adoptJoinedCopy: (survivorId) => {
			skipCopyReset = true;
			initialisedFor = survivorId;
			copyId = survivorId;
			oncopychange?.(survivorId);
		},
		resetInit: () => {
			initialisedFor = '';
		}
	});

	let wasOpen = false;
	$effect(() => {
		const isOpen = open;
		if (isOpen && !wasOpen) untrack(reset);
		wasOpen = isOpen;
	});

	function reset(): void {
		copyId = copies[0]?.id ?? '';
		initialisedFor = '';
		selected = null;
		step = 'list';
		view = 'compare';
		filter = '';
		findTitle = '';
		findArtist = '';
		searchArgs = null;
		pastedGroup = null;
		copyActions.resetAll();
	}

	// A new copy starts over on its own edition, unless an immediate join
	// switched copyId to the surviving copy while showing Next steps.
	$effect(() => {
		void copyId;
		untrack(() => {
			if (skipCopyReset) {
				skipCopyReset = false;
				return;
			}
			selected = null;
			view = 'compare';
			copyActions.resetForCopyChange();
		});
	});

	// Open on the album's own edition, else the closest candidate. The
	// search starts filled in with the album's own title and artist; a
	// local album has no editions to list, so it searches straight away.
	$effect(() => {
		if (!open || !data.status || initialisedFor === copyId) return;
		initialisedFor = copyId;
		selected =
			data.currentRelease ??
			data.status.candidates.find((candidate) => candidate.release_mbid)?.release_mbid ??
			null;
		if (data.copy) {
			findTitle = data.copy.title;
			findArtist = data.copy.artist_name;
			if (!data.group && canEdit) {
				searchArgs = { title: data.copy.title, artist: data.copy.artist_name };
			}
		}
	});

	// Remember each plan's fit, so a row keeps it after the selection moves on.
	$effect(() => {
		for (const plan of [data.currentPlan, data.selectedPlan]) {
			const fit = plan ? planFit(plan) : null;
			if (plan && fit && untrack(() => fits[plan.release_mbid]) !== fit) {
				fits[plan.release_mbid] = fit;
			}
		}
	});

	// On a phone the detail replaces the list, so focus moves to its heading.
	async function focusDetail(): Promise<void> {
		if (!window.matchMedia('(max-width: 767px)').matches) return;
		await tick();
		const heading = document.getElementById('edition-detail-title');
		(heading ?? document.getElementById('edition-selected'))?.focus();
	}

	function select(release: string): void {
		selected = release;
		copyActions.clearActionError();
		view = 'compare';
		step = 'detail';
		void focusDetail();
	}

	function finish(): void {
		open = false;
		onclose?.(copyActions.movedTo);
	}
</script>

<Modal
	bind:open
	size="sheet"
	title="Edition of {data.copy?.title ?? 'this album'}"
	description={SHEET_DESCRIPTION}
	onclose={finish}
>
	<div class="flex flex-col md:h-full md:min-h-0">
		{#if copies.length > 1 || data.steppedBack || data.reasonShown}
			<div class="flex flex-col gap-2 px-4 pt-3 md:px-6">
				{#if copies.length > 1}
					<div class="max-w-2xl">
						<SelectField
							label="Which copy?"
							bind:value={copyId}
							options={data.copyOptions}
							class="truncate pr-9"
						/>
					</div>
				{/if}
				{#if data.steppedBack}
					<p class="alert alert-warning py-2 text-sm" role="note">{LEFT_UNMANAGED_NOTE}</p>
				{/if}
				{#if data.reasonShown}
					<p class="text-sm text-muted">
						{data.reasonShown}{#if data.disputed.length}
							Listen to {data.disputed.join(', ')}.{/if}
					</p>
				{/if}
			</div>
		{/if}

		<div
			class="grid flex-1 md:min-h-0 md:grid-cols-[minmax(0,2fr)_minmax(0,3fr)] md:divide-x md:divide-base-content/10"
		>
			<div
				class="flex-col gap-6 px-4 py-4 md:flex md:overflow-y-auto md:px-6 {step === 'detail'
					? 'hidden'
					: 'flex'}"
				aria-label="Editions"
				role="region"
			>
				<QueryBoundary query={data.statusQuery} what="the album's edition">
					{#snippet loading()}<EditionListSkeleton />{/snippet}
					<EditionList
						groups={data.filtered.visibleGroups}
						{selected}
						bind:filter
						showFilter={data.filtered.allRows.length > 6}
						onselect={select}
					/>
					{#if data.editionsQuery.isLoading}
						<EditionListSkeleton />
					{:else if data.editionsQuery.isError || data.namedEditionsQuery.isError || data.pastedEditionsQuery.isError}
						<p class="text-sm text-muted">
							{failureSentence(
								data.editionsQuery.error ??
									data.namedEditionsQuery.error ??
									data.pastedEditionsQuery.error,
								"The other editions can't be listed right now."
							)}
						</p>
					{/if}
					{#if data.searchQuery.isError}
						<p class="text-sm text-muted" role="alert">
							{failureSentence(data.searchQuery.error, "MusicBrainz couldn't be searched.")}
						</p>
					{:else if searchArgs && data.searchQuery.data && data.searchQuery.data.items.length === 0}
						<p class="text-sm text-muted">MusicBrainz found no releases for that.</p>
					{/if}
				</QueryBoundary>
				{#if canEdit}
					<EditionFind
						bind:title={findTitle}
						bind:artist={findArtist}
						searching={data.searchQuery.isFetching}
						onpaste={select}
						onpastegroup={(mbid) => (pastedGroup = mbid)}
						onsearch={() => (searchArgs = { title: findTitle.trim(), artist: findArtist.trim() })}
					/>
				{/if}
				{#if isAdmin && data.albumQuery.data}
					<div class="rounded-box border border-base-content/10 px-3 py-2.5">
						<ToggleRow
							label="Lock track grouping"
							description="Keep automatic rescans from splitting or regrouping this album."
							bind:checked={
								() => data.albumQuery.data?.grouping_locked ?? false,
								(next) => void copyActions.toggleGroupingLock(next)
							}
							disabled={copyActions.lockingGrouping}
						/>
					</div>
				{/if}
				{#if isAdmin && data.status}
					<EditionNoneRight
						album={data.customAlbum}
						canLeave={data.hold?.kind !== 'your_choice'}
						done={copyActions.noneRight.done}
						error={copyActions.noneRight.error}
						onkeep={copyActions.keepOwnTrackList}
						onleave={copyActions.leaveAlone}
					/>
				{/if}
				<div class="flex flex-wrap gap-2 md:hidden">
					{@render footerLinks()}
				</div>
			</div>

			<EditionCopyDetailPane
				{step}
				{view}
				userId={userId()}
				{copyId}
				group={data.group}
				tracksGroup={copyActions.tracksGroup}
				status={data.status}
				currentPlan={data.currentPlan}
				{selected}
				selectedPlan={data.selectedPlan}
				selectedPlanPending={data.selectedPlanQuery.isPending}
				selectedPlanError={data.selectedPlanQuery.isError}
				selectedPlanErrorObj={data.selectedPlanQuery.error}
				refetchSelectedPlan={data.selectedPlanQuery.refetch}
				selectedIsCurrent={data.selectedIsCurrent}
				selectedTrackDiffs={data.selectedCandidate?.track_diffs ?? []}
				hiddenByFilter={data.filtered.hiddenByFilter}
				{canEdit}
				held={Boolean(data.hold)}
				{sourceReady}
				pickedName={data.pickedName}
				chosen={copyActions.chosen}
				actionError={copyActions.actionError}
				putBackCount={data.lastRemoval?.files ?? null}
				tracks={copyActions.tracks}
				bind:getMissing={copyActions.getMissing}
				bind:replaceVersions={copyActions.replaceVersions}
				primaryAction={data.primaryKind ? primaryAction : undefined}
				{footerLinks}
				onback={() => (step = 'list')}
				onundo={copyActions.undoChange}
				onacquire={copyActions.acquireTracks}
				onremoveextras={copyActions.moveExtras}
				onputback={copyActions.putBack}
				onmatch={copyActions.matchTrack}
				onunmatch={copyActions.unmatchTrack}
				onmerge={onmerge
					? () => {
							finish();
							onmerge();
						}
					: undefined}
				onorganizefiles={onorganizefiles
					? () => {
							const targetId = copyId;
							open = false;
							onorganizefiles(targetId);
						}
					: undefined}
			/>
		</div>
	</div>

	{#snippet actions()}
		<div class="flex items-center gap-2">
			<div class="hidden flex-1 flex-wrap gap-2 md:flex">
				{@render footerLinks()}
			</div>
			<div class="flex min-w-0 flex-1 flex-wrap items-center gap-2 md:hidden">
				{#if step === 'detail' && data.primaryKind}
					{@render primaryAction()}
				{/if}
			</div>
			<Button size="sm" onclick={finish}>{backLabel ?? 'Done'}</Button>
		</div>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={copyActions.confirmEveryone}
	title="Remove for everyone?"
	message={FOR_EVERYONE}
	confirmLabel="Remove for everyone"
	tone="danger"
	paper
	pending={copyActions.removingExtras}
	onconfirm={() => copyActions.moveExtras(copyActions.everyonesExtras, true)}
/>

{#snippet primaryAction()}
	{#if data.primaryKind === 'keep'}
		<AsyncButton
			variant="primary"
			size="sm"
			pending={copyActions.confirming}
			onclick={copyActions.keepEdition}
		>
			That's right
		</AsyncButton>
	{:else if data.primaryKind === 'use'}
		{@const noneFit = data.selectedPlan ? fitsNoFile(data.selectedPlan) : false}
		{#if noneFit}
			<AsyncButton
				variant="outline"
				size="sm"
				pending={copyActions.choosing}
				onclick={copyActions.useAnyway}
			>
				{USE_ANYWAY}
			</AsyncButton>
			<span class="hidden text-sm text-muted md:inline">{USE_ANYWAY_NOTE}</span>
		{:else}
			<AsyncButton
				variant="primary"
				size="sm"
				pending={copyActions.choosing}
				pendingLabel="Matching your files..."
				disabled={!data.selectedPlan}
				onclick={copyActions.useEdition}
			>
				Use this edition
			</AsyncButton>
		{/if}
	{/if}
{/snippet}

{#snippet footerLinks()}
	{#if canEdit && onUseLocalTags && view === 'compare'}
		<AsyncButton variant="ghost" size="sm" onclick={copyActions.handleUseLocalTags}>
			Keep my tags, just file it
		</AsyncButton>
	{/if}
	{#if canEdit && data.letChooseLabel && view !== 'handedBack'}
		<AsyncButton
			variant="ghost"
			size="sm"
			pending={copyActions.handingBack}
			onclick={copyActions.letChoose}
		>
			{data.letChooseLabel}
		</AsyncButton>
	{/if}
	{#if canEdit && data.status?.undo_available && view === 'compare'}
		<AsyncButton
			variant="ghost"
			size="sm"
			pending={copyActions.undoing}
			onclick={copyActions.undoChange}
		>
			Undo last change
		</AsyncButton>
	{/if}
{/snippet}
