<script lang="ts">
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import type { AlbumDetailView, AlbumView, TrackView } from '$lib/features/library/queries/types';
	import type { MembershipPreviewResponse } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import { formatCopyMeta } from '$lib/features/library/components/edition/editionCopy';
	import {
		getLibraryAlbumDetailQuery,
		getLibraryAlbumsQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import {
		createApplyAlbumMembershipMutation,
		createPreviewAlbumMembershipMutation,
		createSetAlbumGroupingLockMutation,
		type MembershipPreviewInput
	} from '$lib/features/library/queries/LibraryCatalogMutations.svelte';

	type Action = 'split' | 'merge' | 'move' | 'reset';
	interface Props {
		album: AlbumDetailView;
		tracks: TrackView[];
		/** Other copies of the same release group, pre-listed above the search box. */
		siblingCopies?: AlbumView[];
		/** Optional target album id to pre-select when opening in merge/move mode. */
		initialTargetId?: string | null;
		/** Fired after a grouping change applies successfully. */
		onapplied?: (result: { action: Action; targetAlbumId: string | null }) => void;
	}
	let { album, tracks, siblingCopies = [], initialTargetId = null, onapplied }: Props = $props();
	let shown = $state(false);
	let action = $state<Action>('split');
	let selectedTrackIds = $state<string[]>([]);
	let targetSearch = $state('');
	let targetAlbumId = $state<string | null>(null);
	let identityChoice = $state<'detach' | 'retain_manual'>('detach');
	let newTitle = $state('');
	let confirmed = $state(false);
	let stalePreview = $state(false);
	let previewResult = $state<MembershipPreviewResponse | null>(null);

	const needsTarget = $derived(action === 'merge' || action === 'move');
	const siblings = $derived(siblingCopies.filter((item) => item.id !== album.id));
	const siblingIds = $derived(new Set(siblings.map((item) => item.id)));
	const targetAlbums = getLibraryAlbumsQuery(
		() => ({
			limit: 48,
			sort: 'name',
			order: 'asc',
			...(targetSearch ? { q: targetSearch } : {})
		}),
		() => shown && needsTarget && targetSearch.trim().length >= 2
	);
	const sourceAlbum = getLibraryAlbumDetailQuery(() => (shown ? album.id : ''));
	const targetAlbum = getLibraryAlbumDetailQuery(() =>
		shown && targetAlbumId ? targetAlbumId : ''
	);
	const splitPreview = createPreviewAlbumMembershipMutation('split');
	const mergePreview = createPreviewAlbumMembershipMutation('merge');
	const movePreview = createPreviewAlbumMembershipMutation('move');
	const resetPreview = createPreviewAlbumMembershipMutation('reset');
	const splitApply = createApplyAlbumMembershipMutation('split');
	const mergeApply = createApplyAlbumMembershipMutation('merge');
	const moveApply = createApplyAlbumMembershipMutation('move');
	const resetApply = createApplyAlbumMembershipMutation('reset');
	const setGroupingLock = createSetAlbumGroupingLockMutation();

	const liveAlbum = $derived(sourceAlbum.data ?? album);
	let groupingLocked = $derived(liveAlbum.grouping_locked);
	let latestRevision = $derived(liveAlbum.row_revision);
	let lockError = $state<string | null>(null);

	async function toggleGroupingLock(next: boolean): Promise<void> {
		const previous = groupingLocked;
		groupingLocked = next;
		lockError = null;
		try {
			const updated = await setGroupingLock.mutateAsync({
				albumId: liveAlbum.id,
				locked: next,
				expectedAlbumRevision: latestRevision
			});
			if (typeof updated?.album_revision === 'number') {
				latestRevision = updated.album_revision;
			}
			await sourceAlbum.refetch();
			toastStore.show({
				message: next
					? 'Track grouping locked. Rescans will keep these tracks together.'
					: 'Track grouping unlocked.',
				type: 'success'
			});
		} catch (error) {
			groupingLocked = previous;
			lockError =
				error instanceof Error && error.message
					? error.message
					: 'Could not update track grouping lock.';
			reloadRevisions();
		}
	}

	const previewMutation = $derived(
		action === 'split'
			? splitPreview
			: action === 'merge'
				? mergePreview
				: action === 'move'
					? movePreview
					: resetPreview
	);
	const applyMutation = $derived(
		action === 'split'
			? splitApply
			: action === 'merge'
				? mergeApply
				: action === 'move'
					? moveApply
					: resetApply
	);

	function selectTarget(id: string): void {
		targetAlbumId = id;
		previewMutation.reset();
		previewResult = null;
	}

	/** Opens the dialog on one of the four actions; the page's menu lists them. */
	export function start(next: Action, preselectTargetId?: string | null): void {
		action = next;
		selectedTrackIds = next === 'reset' || next === 'merge' ? tracks.map((track) => track.id) : [];
		targetSearch = '';
		const requested = preselectTargetId ?? initialTargetId;
		if (next === 'merge' || next === 'move') {
			if (requested && requested !== album.id) {
				targetAlbumId = requested;
			} else if (next === 'merge' && siblings.length === 1) {
				targetAlbumId = siblings[0].id;
			} else {
				targetAlbumId = null;
			}
		} else {
			targetAlbumId = null;
		}
		newTitle = '';
		identityChoice = 'detach';
		confirmed = false;
		stalePreview = false;
		previewMutation.reset();
		previewResult = null;
		shown = true;
	}

	function toggleTrack(trackId: string, selected: boolean): void {
		selectedTrackIds = selected
			? [...new Set([...selectedTrackIds, trackId])]
			: selectedTrackIds.filter((id) => id !== trackId);
		previewMutation.reset();
		previewResult = null;
	}

	function request(): MembershipPreviewInput {
		const revisions: Record<string, number> = { [album.id]: latestRevision };
		if (targetAlbum.data) revisions[targetAlbum.data.id] = targetAlbum.data.row_revision;
		return {
			track_ids: selectedTrackIds,
			expected_album_revisions: revisions,
			target_album_id: targetAlbumId,
			title: action === 'split' && newTitle.trim() ? newTitle.trim() : null,
			identity_choice: identityChoice
		};
	}

	// The preview token covers the edition choice: drop the old preview
	// first so it can never be applied with the new choice.
	function chooseIdentity(choice: 'detach' | 'retain_manual'): void {
		identityChoice = choice;
		previewResult = null;
		void preview();
	}

	// A refused change may mean the page's revisions are old: the next preview
	// needs the current ones.
	function reloadRevisions(): void {
		void sourceAlbum.refetch();
		if (targetAlbumId) void targetAlbum.refetch();
	}

	async function preview(): Promise<void> {
		confirmed = false;
		stalePreview = false;
		try {
			previewResult = await previewMutation.mutateAsync({
				albumId: album.id,
				request: request()
			});
		} catch {
			previewResult = null;
			reloadRevisions();
		}
	}

	async function apply(): Promise<void> {
		if (!previewResult || !confirmed) return;
		const appliedAction = action;
		const appliedTarget = targetAlbumId;
		try {
			await applyMutation.mutateAsync({
				albumId: album.id,
				request: request(),
				previewToken: previewResult.preview_token
			});
			shown = false;
			onapplied?.({ action: appliedAction, targetAlbumId: appliedTarget });
		} catch {
			confirmed = false;
			stalePreview = true;
			reloadRevisions();
			previewMutation.reset();
			previewResult = null;
		}
	}

	const previewError = $derived(
		previewMutation.error instanceof Error && previewMutation.error.message
			? previewMutation.error.message
			: 'Could not preview this grouping change.'
	);
	const trackTitle = (id: string) => tracks.find((track) => track.id === id)?.title ?? id;
	const editionTone: Record<string, string> = {
		kept: 'text-muted',
		moved: 'text-success',
		remap_queued: 'text-info',
		cleared: 'text-warning'
	};
	const canPreview = $derived(
		selectedTrackIds.length > 0 && (!needsTarget || (targetAlbumId !== null && !!targetAlbum.data))
	);
	const title = $derived(
		action === 'split'
			? 'Split album'
			: action === 'merge'
				? 'Merge with another local album'
				: action === 'move'
					? 'Move tracks'
					: 'Reset manual grouping'
	);
</script>

<Modal
	bind:open={shown}
	{title}
	description="Changes how tracks are grouped in DroppedNeedle. Does not touch files on disk."
	size="xl"
	focusTitle
>
	{#if authStore.isAdmin}
		<div class="mb-4 rounded-box border border-base-content/10 px-3 py-2.5">
			<ToggleRow
				label="Lock track grouping"
				description="Keep automatic rescans from splitting or regrouping this album."
				bind:checked={() => groupingLocked, (next) => void toggleGroupingLock(next)}
				disabled={setGroupingLock.isPending}
			/>
			{#if lockError}
				<p class="mt-2 text-xs text-error" role="alert">{lockError}</p>
			{/if}
		</div>
	{/if}
	{#if stalePreview}
		<div class="alert alert-warning text-sm">
			The local grouping changed after this preview. Review the current tracks and preview the
			change again.
		</div>
	{/if}
	{#if previewMutation.isError}
		<div class="alert alert-error mt-4 text-sm">
			{previewError} Nothing has been changed.
		</div>
	{/if}

	{#if needsTarget}
		<section class="mt-5" aria-labelledby="target-album-title">
			<h3 id="target-album-title" class="font-semibold">Choose the other local album</h3>
			{#if siblings.length > 0}
				<div class="mt-2 rounded-box border border-base-content/10 p-2">
					<p class="px-2 pb-1 text-xs font-semibold tracking-wide text-muted uppercase">
						Other copies of this album
					</p>
					{#each siblings as item (item.id)}
						<label class="flex cursor-pointer items-center gap-3 rounded-lg p-2 hover:bg-base-200">
							<input
								type="radio"
								name="target-local-album"
								class="radio radio-sm"
								checked={targetAlbumId === item.id}
								onchange={() => selectTarget(item.id)}
							/>
							<span class="min-w-0">
								<strong class="block truncate">{item.title}</strong>
								<span class="block text-xs text-muted">
									{formatCopyMeta(item)}
								</span>
							</span>
						</label>
					{/each}
				</div>
			{/if}
			<Input
				label="Search local albums"
				class="mt-2 w-full"
				placeholder="Search local albums"
				bind:value={targetSearch}
			/>
			{#if targetSearch.trim().length >= 2}
				<div class="mt-2 max-h-44 overflow-auto rounded-box border border-base-content/10 p-2">
					{#each (targetAlbums.data?.items ?? []).filter((item) => item.id !== album.id && !siblingIds.has(item.id)) as item (item.id)}
						<label class="flex cursor-pointer items-center gap-3 rounded-lg p-2 hover:bg-base-200">
							<input
								type="radio"
								name="target-local-album"
								class="radio radio-sm"
								checked={targetAlbumId === item.id}
								onchange={() => selectTarget(item.id)}
							/>
							<span class="min-w-0">
								<strong class="block truncate">{item.title}</strong>
								<span class="block text-xs text-muted">
									{[item.artist_name, formatCopyMeta(item)].filter(Boolean).join(' · ')}
								</span>
							</span>
						</label>
					{/each}
				</div>
			{/if}
		</section>
	{/if}

	{#if action === 'split'}
		<label class="mt-5 block">
			<span class="font-semibold">New album title</span>
			<span class="block text-xs text-muted">Leave empty to keep "{album.title}".</span>
			<Input
				label="New album title"
				class="mt-2 w-full"
				placeholder={album.title}
				bind:value={newTitle}
				oninput={() => {
					previewMutation.reset();
					previewResult = null;
				}}
			/>
		</label>
	{/if}

	{#if action === 'split' || action === 'move'}
		<fieldset class="mt-5">
			<legend class="font-semibold">Tracks included</legend>
			<div
				class="mt-2 grid max-h-64 gap-1 overflow-auto rounded-box border border-base-content/10 p-2 md:grid-cols-2"
			>
				{#each tracks as track (track.id)}
					<label class="flex cursor-pointer items-center gap-2 rounded-lg p-2 hover:bg-base-200">
						<input
							type="checkbox"
							class="checkbox checkbox-sm"
							checked={selectedTrackIds.includes(track.id)}
							onchange={(event) => toggleTrack(track.id, event.currentTarget.checked)}
						/>
						<span class="truncate">{track.disc_number}.{track.track_number} {track.title}</span>
					</label>
				{/each}
			</div>
		</fieldset>
	{:else if action === 'merge'}
		<p class="mt-5 text-sm text-muted">
			All {tracks.length} tracks of "{album.title}" move to the album you pick, and this album folds
			into it. Old links to this album keep working.
		</p>
	{:else}
		<p class="mt-5 text-sm text-muted">
			Every track of "{album.title}" goes back to where a library scan would put it, using its tags
			and folder. The preview shows where each one lands.
		</p>
	{/if}

	{#if previewResult}
		{@const result = previewResult}
		<Card as="section" padding="md" class="mt-5" aria-label="Preview">
			<h3 class="font-semibold">Preview</h3>
			<ul class="mt-2 space-y-2 text-sm">
				{#each result.automatic_groups as group, index (group.local_album_id ?? `new-${index}`)}
					<li>
						<span class="font-semibold">
							{group.track_ids.length}
							{group.track_ids.length === 1 ? 'track' : 'tracks'}
						</span>
						go to
						<strong>{group.title}</strong>
						{#if group.album_artist_name}<span class="text-muted">
								by {group.album_artist_name}
							</span>{/if}
						<span class="badge badge-ghost badge-sm ml-1">
							{group.created ? 'new album' : 'existing album'}
						</span>
						{#if group.track_ids.length <= 6}
							<span class="block text-xs text-muted">
								{group.track_ids.map(trackTitle).join(', ')}
							</span>
						{/if}
					</li>
				{/each}
			</ul>
			{#if result.aliases.length}
				<p class="mt-2 text-sm text-muted">
					{result.aliases.length === 1 ? 'One album' : `${result.aliases.length} albums`} will be left
					empty and fold into the album above. Links to it keep working.
				</p>
			{/if}
			{#if result.edition_changes.length}
				<h4 class="mt-4 text-sm font-semibold">Editions</h4>
				<ul class="mt-1 space-y-1 text-sm">
					{#each result.edition_changes as change, index (`${change.local_album_id}-${change.change}-${index}`)}
						<li class={editionTone[change.change] ?? ''}>
							<strong>{change.album_title || 'New album'}:</strong>
							{change.reason.message}
							{#if change.change === 'cleared'}
								<span class="block text-xs text-muted">{change.reason.action}</span>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
			{#if result.identity_conflicts.length}
				<div class="alert alert-warning mt-3 text-sm">
					<div class="w-full">
						<p>
							These albums are matched to different editions. Choose what the album that receives
							the tracks keeps; the preview updates.
						</p>
						<label class="mt-2 flex items-center gap-2">
							<input
								type="radio"
								name="identity-choice"
								class="radio radio-sm"
								checked={identityChoice === 'detach'}
								onchange={() => chooseIdentity('detach')}
							/> Drop all of them and let DroppedNeedle identify the album again
						</label>
						<label class="mt-2 flex items-center gap-2">
							<input
								type="radio"
								name="identity-choice"
								class="radio radio-sm"
								checked={identityChoice === 'retain_manual'}
								onchange={() => chooseIdentity('retain_manual')}
							/> Keep the edition of the album that receives the tracks
						</label>
					</div>
				</div>
			{/if}
			<label class="mt-4 flex items-start gap-2 text-sm">
				<input type="checkbox" class="checkbox checkbox-sm mt-0.5" bind:checked={confirmed} />
				<span>I understand this changes local grouping and preserves files and tags.</span>
			</label>
		</Card>
	{/if}

	{#snippet actions()}
		<Button variant="ghost" onclick={() => (shown = false)}>Cancel</Button>
		{#if previewResult}
			<Button
				variant="primary"
				disabled={!confirmed || applyMutation.isPending}
				onclick={() => void apply()}
			>
				Apply {title.toLowerCase()}
			</Button>
		{:else}
			<Button
				variant="primary"
				disabled={!canPreview || previewMutation.isPending}
				onclick={() => void preview()}
			>
				Preview changes
			</Button>
		{/if}
	{/snippet}
</Modal>
