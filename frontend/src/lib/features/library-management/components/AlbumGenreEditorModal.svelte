<!--
	Assisted album genre editor sheet for admins: shows current file tags (with
	mixed-track breakdown), cached MusicBrainz & ListenBrainz suggestions plus
	on-demand Fetch latest, RateYourMusic search link, reorderable genre chips
	with canonical + library autocomplete, override mode choice, opt-in
	artist-wide apply, accurate ID3v2.3 -> ID3v2.4 notice, paper confirm before
	writing, and Undo toast with MixedUndoSheet.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import {
		AlertTriangle,
		ChevronDown,
		ChevronLeft,
		ChevronRight,
		ExternalLink,
		Plus,
		RefreshCw,
		Tags
	} from 'lucide-svelte';

	import { getLibraryGenresQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import {
		createApplyAlbumGenresMutation,
		createFetchAlbumGenreSuggestionsMutation,
		createUndoLibraryManagementOperationMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import { rememberLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
	import {
		fetchLibraryManagementOperation,
		getAlbumGenreEditorQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		AlbumGenreEditorResponse,
		AlbumGenreSuggestionsResponse,
		ApplyAlbumGenresResponse,
		GenreSuggestionItem,
		GenreSuggestionState,
		LibraryManagementTagEditMode,
		LibraryManagementUndoBlockedBundle,
		LibraryManagementUndoCleanBundle
	} from '$lib/features/library-management/queries/types';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import NameTag from '$lib/ui/NameTag.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';
	import MixedUndoSheet from './MixedUndoSheet.svelte';

	interface Props {
		open: boolean;
		albumId: string;
		albumTitle?: string;
		/** When launched from the Album queue, offers a Save & next action. */
		hasNext?: boolean;
		onbeforesave?: () => void;
		onsaved?: (result: ApplyAlbumGenresResponse, advanceNext: boolean) => void;
		onclose?: () => void;
	}

	const MAX_GENRES = 32;

	let {
		open = $bindable(false),
		albumId,
		albumTitle = '',
		hasNext = false,
		onbeforesave,
		onsaved,
		onclose
	}: Props = $props();

	const editorQuery = getAlbumGenreEditorQuery(
		() => authStore.user?.id,
		() => albumId,
		() => open && authStore.isAdmin
	);
	const libraryGenresQuery = getLibraryGenresQuery(() => open && authStore.isAdmin);
	const fetchSuggestions = createFetchAlbumGenreSuggestionsMutation();
	const applyGenres = createApplyAlbumGenresMutation();
	const undoOperation = createUndoLibraryManagementOperationMutation();

	let selectedGenres = $state<string[]>([]);
	let initialGenres = $state<string[]>([]);
	let inputValue = $state('');
	let mode = $state<LibraryManagementTagEditMode>('save_override');
	let applyToArtist = $state(false);
	let showTrackBreakdown = $state(false);
	let fetchedForAlbumId = $state<string | null>(null);
	let fetchedSuggestions = $state<AlbumGenreSuggestionsResponse | null>(null);
	let seededKey = $state('');
	let confirmOpen = $state(false);
	let confirmAdvanceNext = $state(false);
	let discardOpen = $state(false);
	let localError = $state('');

	let mixedUndoOpen = $state(false);
	let mixedUndoTarget = $state<{ jobId: string; revision: number } | null>(null);
	let mixedBlocked = $state<LibraryManagementUndoBlockedBundle[]>([]);
	let mixedClean = $state<LibraryManagementUndoCleanBundle[]>([]);

	const editor = $derived(
		editorQuery.data?.local_album_id === albumId ? editorQuery.data : undefined
	);

	// Seed draft state once per open albumId so background refetches never
	// overwrite active unsaved edits.
	$effect(() => {
		if (!open) {
			seededKey = '';
			confirmOpen = false;
			confirmAdvanceNext = false;
			discardOpen = false;
			applyToArtist = false;
			localError = '';
			return;
		}
		if (!editor) return;
		const key = editor.local_album_id;
		if (key === seededKey) return;
		seededKey = key;
		const initial =
			editor.album_override_values.length > 0
				? [...editor.album_override_values]
				: [...editor.current_genres];
		initialGenres = [...initial];
		selectedGenres = initial;
		inputValue = '';
		mode = 'save_override';
		applyToArtist = false;
		showTrackBreakdown = false;
		discardOpen = false;
		localError = '';
		if (fetchedForAlbumId !== editor.local_album_id) {
			fetchedForAlbumId = null;
			fetchedSuggestions = null;
		}
	});

	const isDirty = $derived(
		Boolean(
			seededKey &&
			(mode !== 'save_override' ||
				applyToArtist ||
				inputValue.trim().length > 0 ||
				selectedGenres.length !== initialGenres.length ||
				selectedGenres.some((item, idx) => item !== initialGenres[idx]))
		)
	);

	function handleRequestClose(): void {
		if (applyGenres.isPending) return;
		if (isDirty) {
			discardOpen = true;
			return;
		}
		open = false;
	}

	function handleConfirmDiscard(): void {
		discardOpen = false;
		open = false;
	}

	const effectiveMbState = $derived<GenreSuggestionState>(
		fetchedForAlbumId === albumId && fetchedSuggestions
			? fetchedSuggestions.musicbrainz_cache_state
			: (editor?.musicbrainz_cache_state ?? 'uncached')
	);
	const effectiveLbState = $derived<GenreSuggestionState>(
		fetchedForAlbumId === albumId && fetchedSuggestions
			? fetchedSuggestions.listenbrainz_cache_state
			: (editor?.listenbrainz_cache_state ?? 'uncached')
	);
	const mbSuggestions = $derived<GenreSuggestionItem[]>(
		fetchedForAlbumId === albumId && fetchedSuggestions
			? fetchedSuggestions.musicbrainz_suggestions
			: (editor?.musicbrainz_suggestions ?? [])
	);
	const lbSuggestions = $derived<GenreSuggestionItem[]>(
		fetchedForAlbumId === albumId && fetchedSuggestions
			? fetchedSuggestions.listenbrainz_suggestions
			: (editor?.listenbrainz_suggestions ?? [])
	);

	const selectedLower = $derived(selectedGenres.map((item) => item.toLowerCase()));

	const autocompleteGroups = $derived.by(() => {
		const query = inputValue.trim().toLowerCase();
		const seen = [...selectedLower];
		const canonical: string[] = [];
		for (const name of editor?.canonical_genres ?? []) {
			const lower = name.toLowerCase();
			if (seen.includes(lower)) continue;
			if (query && !lower.includes(query)) continue;
			seen.push(lower);
			canonical.push(name);
			if (canonical.length >= 10) break;
		}
		const library: string[] = [];
		for (const item of libraryGenresQuery.data ?? []) {
			const name = item.name?.trim();
			if (!name) continue;
			const lower = name.toLowerCase();
			if (seen.includes(lower)) continue;
			if (query && !lower.includes(query)) continue;
			seen.push(lower);
			library.push(name);
			if (library.length >= 8) break;
		}
		return { canonical, library };
	});

	const hasAnyOverride = $derived(
		Boolean(editor && (editor.album_override_id || editor.track_override_count > 0))
	);

	const modeOptions = $derived.by(() => {
		const resetLabel = editor?.can_reset_to_rules ? 'Reset to rules' : 'Clear override';
		const resetDisabled = !applyToArtist && !hasAnyOverride;
		return [
			{ value: 'save_override' as const, label: 'Save override' },
			{ value: 'write_once' as const, label: 'Write once' },
			{
				value: 'reset_canonical' as const,
				label: resetLabel,
				disabled: resetDisabled,
				title: resetDisabled ? 'No saved genre override on this album' : undefined
			}
		];
	});

	const showId3v23Notice = $derived(
		Boolean(editor?.has_id3v23_mp3 && mode !== 'reset_canonical' && selectedGenres.length > 1)
	);

	const canSubmit = $derived.by(() => {
		if (!editor || applyGenres.isPending) return false;
		if (mode === 'reset_canonical') {
			return applyToArtist ? editor.artist_writable_album_count > 0 : hasAnyOverride;
		}
		return !applyToArtist || editor.artist_writable_album_count > 0;
	});

	const actionLabel = $derived.by(() => {
		if (!editor) return 'Write genres to album';
		if (mode === 'reset_canonical') {
			if (applyToArtist) {
				return `Reset genres on ${editor.artist_writable_album_count} ${editor.artist_writable_album_count === 1 ? 'album' : 'albums'}`;
			}
			return editor.can_reset_to_rules ? 'Reset genres to rules' : 'Clear override';
		}
		if (applyToArtist) {
			return `Write genres to ${editor.artist_writable_album_count} ${editor.artist_writable_album_count === 1 ? 'album' : 'albums'}`;
		}
		return 'Write genres to album';
	});

	const footerStatusParts = $derived.by((): { left: string; right: string } | null => {
		if (!editor) return null;
		if (mode === 'reset_canonical' && !applyToArtist && !editor.can_reset_to_rules) {
			return { left: 'Database override only', right: '0 files' };
		}
		const albums = applyToArtist ? editor.artist_writable_album_count : 1;
		const tracks = applyToArtist ? editor.artist_writable_track_count : editor.track_count;
		return {
			left: `${albums} ${albums === 1 ? 'album' : 'albums'}`,
			right: `${tracks} ${tracks === 1 ? 'track' : 'tracks'}`
		};
	});

	const confirmCopy = $derived.by(() => {
		if (!editor) return { title: 'Write genres?', message: '', label: 'Confirm' };
		const albums = applyToArtist ? editor.artist_writable_album_count : 1;
		const tracks = applyToArtist ? editor.artist_writable_track_count : editor.track_count;
		const albumPhrase = `${albums} ${albums === 1 ? 'album' : 'albums'}`;
		const trackPhrase = `${tracks} ${tracks === 1 ? 'track' : 'tracks'}`;
		const skippedNote =
			applyToArtist && editor.artist_skipped_album_count > 0
				? ` ${editor.artist_skipped_album_count} ${editor.artist_skipped_album_count === 1 ? 'album' : 'albums'} in read-only or excluded folders will be skipped.`
				: '';

		if (mode === 'reset_canonical') {
			if (!applyToArtist && !editor.can_reset_to_rules) {
				return {
					title: 'Clear saved genre override?',
					message: `Removes the saved genre override for "${editor.title}" without modifying audio files.`,
					label: 'Clear override'
				};
			}
			return {
				title: `Reset genres on ${albumPhrase}?`,
				message: `Drops saved genre overrides and writes rule-projected genres to ${albumPhrase} (${trackPhrase}).${skippedNote} You can undo this change.`,
				label: 'Reset genres'
			};
		}

		const genreSummary =
			selectedGenres.length > 0 ? selectedGenres.join(', ') : 'clear the genre tag';
		const id3Note = showId3v23Notice
			? ' ID3v2.3 MP3 files on this album will upgrade to ID3v2.4 to store multiple genres.'
			: '';
		return {
			title: `Write genres to ${albumPhrase}?`,
			message: `Updates ${albumPhrase} (${trackPhrase}) to: ${genreSummary}.${skippedNote}${id3Note} Every file write can be undone.`,
			label: actionLabel
		};
	});

	function rymSearchUrl(artist: string | null | undefined, title: string): string {
		const term = [artist, title].filter(Boolean).join(' ').trim();
		return `https://rateyourmusic.com/search?searchtype=l&searchterm=${encodeURIComponent(term)}`;
	}

	function cacheStateLabel(state: GenreSuggestionState): string {
		switch (state) {
			case 'cached':
				return 'Cached';
			case 'uncached':
				return 'Not fetched yet';
			case 'unmatched':
				return 'Unmatched';
			case 'off':
				return 'Off';
			case 'unavailable':
				return 'Unavailable';
		}
	}

	function cacheStateTone(state: GenreSuggestionState): 'success' | 'neutral' | 'warning' {
		if (state === 'cached') return 'success';
		if (state === 'unavailable') return 'warning';
		return 'neutral';
	}

	function addGenres(rawValues: string[]): void {
		const next = [...selectedGenres];
		for (const raw of rawValues) {
			for (const part of raw.split(',')) {
				const trimmed = part.trim();
				if (!trimmed) continue;
				const lower = trimmed.toLowerCase();
				if (!next.some((item) => item.toLowerCase() === lower) && next.length < MAX_GENRES) {
					next.push(trimmed);
				}
			}
		}
		selectedGenres = next;
		localError = '';
	}

	function addFromInput(): void {
		if (!inputValue.trim()) return;
		addGenres([inputValue]);
		inputValue = '';
	}

	function handleInputKeydown(event: KeyboardEvent): void {
		if (event.key === 'Enter') {
			event.preventDefault();
			addFromInput();
		}
	}

	function moveGenre(index: number, delta: -1 | 1): void {
		const target = index + delta;
		if (target < 0 || target >= selectedGenres.length) return;
		const next = [...selectedGenres];
		[next[index], next[target]] = [next[target], next[index]];
		selectedGenres = next;
	}

	function removeGenre(index: number): void {
		selectedGenres = selectedGenres.filter((_, idx) => idx !== index);
	}

	function suggestionValues(item: GenreSuggestionItem): string[] {
		return item.mapped_outputs.length > 0 ? item.mapped_outputs : [item.raw_name];
	}

	function suggestionAlreadySelected(item: GenreSuggestionItem): boolean {
		return suggestionValues(item).every((val) => selectedLower.includes(val.toLowerCase()));
	}

	function suggestionLabel(item: GenreSuggestionItem): string {
		if (
			item.mapped_outputs.length > 0 &&
			(item.mapped_outputs.length > 1 ||
				item.mapped_outputs[0].toLowerCase() !== item.raw_name.toLowerCase())
		) {
			return `${item.raw_name} -> ${item.mapped_outputs.join(', ')}`;
		}
		return item.mapped_outputs[0] ?? item.raw_name;
	}

	async function handleFetchLatest(): Promise<void> {
		if (!editor || fetchSuggestions.isPending) return;
		const refreshed = await fetchSuggestions.mutateAsync(editor.local_album_id);
		fetchedForAlbumId = editor.local_album_id;
		fetchedSuggestions = refreshed;
	}

	function requestConfirm(advanceNext: boolean): void {
		if (inputValue.trim()) {
			addFromInput();
		}
		localError = '';
		confirmAdvanceNext = advanceNext;
		confirmOpen = true;
	}

	async function waitForCompletedJob(jobId: string) {
		const deadline = Date.now() + 15_000;
		let detail = await fetchLibraryManagementOperation(jobId);
		while (['queued', 'running'].includes(detail.state) && Date.now() < deadline) {
			await new Promise((resolve) => setTimeout(resolve, 400));
			detail = await fetchLibraryManagementOperation(jobId);
		}
		return detail;
	}

	async function undoGenreJob(jobId: string): Promise<void> {
		try {
			const live = await waitForCompletedJob(jobId);
			if (['queued', 'running'].includes(live.state)) {
				toastStore.show({
					message: 'Genre update is still running. Undo it from Activity once it finishes.',
					type: 'info',
					action: {
						label: 'View in Activity',
						run: () => void goto(withBasePath('/library/management?tab=activity'))
					}
				});
				return;
			}
			if (live.succeeded_count <= 0) {
				toastStore.show({ message: 'No file changes to undo.', type: 'info' });
				return;
			}
			const undoResult = await undoOperation.mutateAsync({
				jobId,
				request: {
					expected_operation_row_revision: live.operation_row_revision,
					idempotency_key: createUuid(),
					mode: 'direct'
				}
			});
			if (undoResult.status === 'needs_review') {
				mixedUndoTarget = { jobId, revision: live.operation_row_revision };
				mixedBlocked = undoResult.blocked_bundles;
				mixedClean = undoResult.clean_bundles;
				mixedUndoOpen = true;
			} else if (undoResult.status === 'preview') {
				rememberLibraryManagementPreviewToken(undoResult.job_id, undoResult.preview_token);
				await goto(
					withBasePath(`/library/management/previews/${encodeURIComponent(undoResult.job_id)}`)
				);
			}
		} catch (error) {
			toastStore.show({
				message: error instanceof Error ? error.message : 'Could not undo genre changes.',
				type: 'error'
			});
		}
	}

	async function confirmMixedUndo(cleanOrdinals: number[]): Promise<void> {
		if (!mixedUndoTarget || !cleanOrdinals.length) return;
		try {
			await undoOperation.mutateAsync({
				jobId: mixedUndoTarget.jobId,
				request: {
					expected_operation_row_revision: mixedUndoTarget.revision,
					idempotency_key: createUuid(),
					mode: 'direct',
					bundle_ordinals: cleanOrdinals
				}
			});
			mixedUndoOpen = false;
			mixedUndoTarget = null;
		} catch (error) {
			toastStore.show({
				message: error instanceof Error ? error.message : 'Could not undo genre changes.',
				type: 'error'
			});
		}
	}

	async function handleConfirmedWrite(): Promise<void> {
		if (!editor) return;
		const scope = applyToArtist ? 'artist' : 'album';
		onbeforesave?.();
		const result = await applyGenres.mutateAsync({
			albumId: editor.local_album_id,
			request: {
				scope,
				mode,
				genres: mode === 'reset_canonical' ? [] : selectedGenres,
				expected_settings_revision: editor.settings_revision,
				expected_policy_revision: editor.policy_revision,
				idempotency_key: createUuid()
			}
		});
		confirmOpen = false;
		const advance = confirmAdvanceNext;
		if (!advance) {
			open = false;
		}

		if (scope === 'artist') {
			const skippedCount = result.skipped_albums.length;
			const skippedText =
				skippedCount > 0
					? ` (${skippedCount} read-only ${skippedCount === 1 ? 'album' : 'albums'} skipped)`
					: '';
			toastStore.show({
				message: `Updating genres across ${result.affected_album_count} ${result.affected_album_count === 1 ? 'album' : 'albums'}${skippedText}`,
				type: 'success',
				action: {
					label: 'View in Activity',
					run: () => void goto(withBasePath('/library/management?tab=activity'))
				}
			});
		} else if (result.affected_track_count === 0) {
			toastStore.show({
				message:
					mode === 'reset_canonical'
						? 'Genre override cleared.'
						: 'Genre override saved (files already matched).',
				type: 'success'
			});
		} else {
			toastStore.show({
				message:
					mode === 'reset_canonical'
						? 'Resetting album genres to profile rules'
						: 'Writing genres to album files',
				type: 'success',
				action: {
					label: 'Undo',
					run: () => void undoGenreJob(result.job_id)
				}
			});
		}

		onsaved?.(result, advance);
	}

	function renderTitle(data: AlbumGenreEditorResponse | undefined): string {
		if (data?.title) return `Edit genres - ${data.title}`;
		return albumTitle ? `Edit genres - ${albumTitle}` : 'Edit album genres';
	}
</script>

<Modal
	bind:open
	size="sheet"
	title={renderTitle(editor)}
	description="Set ordered genres, inspect cached suggestions, and write changes with Undo."
	icon={Tags}
	iconTone="action"
	closeButton
	focusTitle
	dismissible={!applyGenres.isPending}
	onrequestclose={handleRequestClose}
	{onclose}
>
	<div class="h-full space-y-5 overflow-y-auto p-4 md:p-6">
		<QueryBoundary query={editorQuery} what="album genres">
			{#snippet loading()}
				<div class="space-y-4">
					<div class="skeleton h-20 rounded-box"></div>
					<div class="skeleton h-32 rounded-box"></div>
					<div class="skeleton h-28 rounded-box"></div>
				</div>
			{/snippet}

			{#snippet children(data)}
				<!-- Album header + RateYourMusic link -->
				<div class="flex flex-wrap items-start justify-between gap-4">
					<div class="flex min-w-0 items-center gap-3">
						<AlbumImage
							albumId={data.local_album_id}
							alt={data.title}
							size="sm"
							source="local"
							artMissing={!data.has_cover}
						/>
						<div class="min-w-0">
							<h3 class="truncate text-base font-semibold text-title">{data.title}</h3>
							<p class="truncate text-sm text-muted">
								{data.album_artist_name ?? 'Unknown artist'}
								{#if data.year}
									<span aria-hidden="true">&nbsp;·&nbsp;</span>{data.year}
								{/if}
								<span aria-hidden="true">&nbsp;·&nbsp;</span>{data.track_count}
								{data.track_count === 1 ? 'track' : 'tracks'}
								{#if data.formats.length > 0}
									<span aria-hidden="true">&nbsp;·&nbsp;</span>{data.formats.join(' / ')}
								{/if}
							</p>
							<div class="mt-1 flex flex-wrap items-center gap-1.5">
								<StatusChip tone="neutral" size="xs">{data.profile_name}</StatusChip>
								{#if data.album_override_id}
									<StatusChip tone="info" size="xs">Album override active</StatusChip>
								{/if}
								{#if data.track_override_count > 0}
									<StatusChip tone="warning" size="xs">
										{data.track_override_count} track
										{data.track_override_count === 1 ? 'override' : 'overrides'}
									</StatusChip>
								{/if}
							</div>
						</div>
					</div>

					<Button
						variant="outline"
						size="xs"
						icon={ExternalLink}
						href={outsideLink(rymSearchUrl(data.album_artist_name, data.title))}
						target="_blank"
						rel="noopener noreferrer"
					>
						RateYourMusic
					</Button>
				</div>

				<!-- Current file tags & mixed-track breakdown -->
				<Card variant="bordered" padding="sm">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<div class="min-w-0">
							<p class="font-mono text-xs tracking-wider text-muted uppercase">Current file tags</p>
							{#if data.current_genres.length === 0}
								<p class="mt-1 text-sm text-muted">Untagged (no genre tags on disk)</p>
							{:else}
								<p class="mt-1 text-sm text-title">{data.current_genres.join(', ')}</p>
							{/if}
						</div>
						{#if data.mixed_across_tracks}
							<Button
								variant="ghost"
								size="xs"
								icon={ChevronDown}
								onclick={() => (showTrackBreakdown = !showTrackBreakdown)}
							>
								{showTrackBreakdown ? 'Hide tracks' : 'Mixed across tracks'}
							</Button>
						{/if}
					</div>
					{#if data.track_override_count > 0}
						<p class="mt-2 text-xs text-muted">
							Saving an album genre override clears track-level genre overrides on this album so the
							album genres apply cleanly to every track.
						</p>
					{/if}
					{#if data.mixed_across_tracks && showTrackBreakdown}
						<ul class="mt-3 divide-y divide-line border-t border-line pt-2 text-xs">
							{#each data.track_genres as track (track.local_track_id)}
								<li class="flex items-center justify-between gap-3 py-1.5">
									<span class="min-w-0 truncate text-title">
										{track.disc_number > 1 ? `${track.disc_number}-` : ''}{String(
											track.track_number
										).padStart(2, '0')}
										{track.title}
									</span>
									<span class="shrink-0 text-muted">
										{track.genres.length > 0 ? track.genres.join(', ') : 'Untagged'}
									</span>
								</li>
							{/each}
						</ul>
					{/if}
				</Card>

				<!-- Ordered genre chips + autocomplete -->
				<section class="space-y-3" aria-label="Selected album genres">
					<div class="flex items-center justify-between gap-2">
						<p class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
							Genres in order ({selectedGenres.length} / {MAX_GENRES})
						</p>
						{#if selectedGenres.length > 0 && mode !== 'reset_canonical'}
							<span class="text-xs text-muted">#1 is written as the primary genre</span>
						{/if}
					</div>

					{#if mode === 'reset_canonical'}
						<Card variant="note" padding="sm">
							<p class="text-xs text-muted">
								{#if data.can_reset_to_rules}
									Saved genre overrides will be removed and files will be updated from your
									profile's genre rules.
								{:else}
									Saved genre overrides will be removed from the database without rewriting audio
									files.
								{/if}
							</p>
						</Card>
					{:else}
						{#if selectedGenres.length === 0}
							<Card variant="bordered" padding="sm">
								<p class="text-xs text-muted">
									No genres selected. Saving with an empty list clears the genre tag on the album's
									files.
								</p>
							</Card>
						{:else}
							<ol class="flex flex-wrap items-center gap-2">
								{#each selectedGenres as genreName, index (genreName)}
									<li class="inline-flex items-center gap-1">
										<NameTag
											name={`#${index + 1} ${genreName}`}
											surface="base"
											onremove={() => removeGenre(index)}
										/>
										{#if selectedGenres.length > 1}
											<IconButton
												label={`Move ${genreName} earlier`}
												icon={ChevronLeft}
												size="xs"
												variant="ghost"
												class="min-h-11 min-w-11 sm:min-h-0 sm:min-w-0"
												disabled={index === 0}
												onclick={() => moveGenre(index, -1)}
											/>
											<IconButton
												label={`Move ${genreName} later`}
												icon={ChevronRight}
												size="xs"
												variant="ghost"
												class="min-h-11 min-w-11 sm:min-h-0 sm:min-w-0"
												disabled={index === selectedGenres.length - 1}
												onclick={() => moveGenre(index, 1)}
											/>
										{/if}
									</li>
								{/each}
							</ol>
						{/if}

						<div class="flex items-end gap-2">
							<div class="min-w-0 flex-1">
								<Input
									label="Add genre"
									class="w-full"
									placeholder="Search canonical or library genres, or type a custom genre"
									bind:value={inputValue}
									onkeydown={handleInputKeydown}
								/>
							</div>
							<Button
								variant="outline"
								size="md"
								icon={Plus}
								disabled={!inputValue.trim() || selectedGenres.length >= MAX_GENRES}
								onclick={addFromInput}
							>
								Add
							</Button>
						</div>

						{#if autocompleteGroups.canonical.length > 0 || autocompleteGroups.library.length > 0}
							<div class="space-y-2">
								{#if autocompleteGroups.canonical.length > 0}
									<div class="space-y-1">
										<p class="font-mono text-[11px] tracking-wider text-muted uppercase">
											Canonical genres
										</p>
										<div class="flex flex-wrap gap-1.5">
											{#each autocompleteGroups.canonical as suggestion (suggestion)}
												<Button
													variant="outline"
													size="xs"
													disabled={selectedGenres.length >= MAX_GENRES}
													onclick={() => {
														addGenres([suggestion]);
														inputValue = '';
													}}
												>
													{suggestion}
												</Button>
											{/each}
										</div>
									</div>
								{/if}
								{#if autocompleteGroups.library.length > 0}
									<div class="space-y-1">
										<p class="font-mono text-[11px] tracking-wider text-muted uppercase">
											In your library
										</p>
										<div class="flex flex-wrap gap-1.5">
											{#each autocompleteGroups.library as suggestion (suggestion)}
												<Button
													variant="outline"
													size="xs"
													disabled={selectedGenres.length >= MAX_GENRES}
													onclick={() => {
														addGenres([suggestion]);
														inputValue = '';
													}}
												>
													{suggestion}
												</Button>
											{/each}
										</div>
									</div>
								{/if}
							</div>
						{/if}
					{/if}
				</section>

				<!-- Cached provider suggestions + explicit Fetch latest -->
				<Card variant="bordered" padding="sm">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<div>
							<p class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
								Provider suggestions
							</p>
							<p class="text-xs text-muted">
								Opening this editor uses local cache only. Press Fetch latest to ask uncached
								providers.
							</p>
						</div>
						<AsyncButton
							variant="outline"
							size="xs"
							icon={RefreshCw}
							pending={fetchSuggestions.isPending}
							disabled={!data.release_group_mbid || fetchSuggestions.isPending}
							onclick={handleFetchLatest}
						>
							Fetch latest
						</AsyncButton>
					</div>

					<div class="mt-3 space-y-3">
						<div class="space-y-1.5">
							<div class="flex items-center gap-2">
								<span class="text-xs font-semibold text-title">MusicBrainz</span>
								<StatusChip tone={cacheStateTone(effectiveMbState)} size="xs">
									{cacheStateLabel(effectiveMbState)}
								</StatusChip>
							</div>
							{#if mbSuggestions.length > 0}
								<div class="flex flex-wrap gap-1.5">
									{#each mbSuggestions as item (`mb:${item.raw_name}`)}
										<Button
											variant="outline"
											size="xs"
											disabled={mode === 'reset_canonical' ||
												suggestionAlreadySelected(item) ||
												selectedGenres.length >= MAX_GENRES}
											onclick={() => addGenres(suggestionValues(item))}
										>
											{suggestionLabel(item)}
										</Button>
									{/each}
								</div>
							{:else if effectiveMbState === 'cached'}
								<p class="text-xs text-muted">No genres returned by MusicBrainz.</p>
							{/if}
						</div>

						<div class="space-y-1.5 border-t border-line pt-2.5">
							<div class="flex items-center gap-2">
								<span class="text-xs font-semibold text-title">ListenBrainz</span>
								<StatusChip tone={cacheStateTone(effectiveLbState)} size="xs">
									{cacheStateLabel(effectiveLbState)}
								</StatusChip>
							</div>
							{#if lbSuggestions.length > 0}
								<div class="flex flex-wrap gap-1.5">
									{#each lbSuggestions as item (`lb:${item.raw_name}`)}
										<Button
											variant="outline"
											size="xs"
											disabled={mode === 'reset_canonical' ||
												suggestionAlreadySelected(item) ||
												selectedGenres.length >= MAX_GENRES}
											onclick={() => addGenres(suggestionValues(item))}
										>
											{suggestionLabel(item)}
										</Button>
									{/each}
								</div>
							{:else if effectiveLbState === 'cached'}
								<p class="text-xs text-muted">No genres returned by ListenBrainz.</p>
							{/if}
						</div>
					</div>
				</Card>

				<!-- Override mode + opt-in Artist-wide toggle -->
				<div class="space-y-3">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<span class="text-sm font-medium text-title">How to save</span>
						<SegmentedChoice
							label="Genre override mode"
							size="sm"
							options={modeOptions}
							bind:value={mode}
						/>
					</div>

					{#if data.album_artist_id && data.artist_album_count > 1}
						<Card variant="bordered" padding="sm">
							<ToggleRow
								label={`Apply to all ${data.artist_writable_album_count} albums by ${data.album_artist_name ?? 'this artist'}`}
								description={`Updates ${data.artist_writable_album_count} writable ${data.artist_writable_album_count === 1 ? 'album' : 'albums'} (${data.artist_writable_track_count} ${data.artist_writable_track_count === 1 ? 'track' : 'tracks'}) in the background.${data.artist_skipped_album_count > 0 ? ` ${data.artist_skipped_album_count} read-only or excluded ${data.artist_skipped_album_count === 1 ? 'album' : 'albums'} will be skipped.` : ''}`}
								bind:checked={applyToArtist}
								disabled={data.artist_writable_album_count === 0}
							/>
						</Card>
					{/if}
				</div>

				<!-- ID3v2.3 -> ID3v2.4 multi-value notice (kit note warning card) -->
				{#if showId3v23Notice}
					<Card variant="note" tone="warning" padding="sm">
						<div class="flex items-start gap-2 text-xs text-warning">
							<AlertTriangle class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
							<p>
								This album has ID3v2.3 MP3 files. Writing multiple genres upgrades those MP3 tags to
								ID3v2.4 so players read every genre separately.
							</p>
						</div>
					</Card>
				{/if}

				{#if localError}
					<p class="text-sm text-error" role="alert">{localError}</p>
				{/if}
			{/snippet}
		</QueryBoundary>
	</div>

	{#snippet actions()}
		<div class="flex w-full flex-wrap items-center justify-between gap-2">
			<span class="font-mono text-xs text-muted tabular-nums">
				{#if footerStatusParts}
					{footerStatusParts.left}<span aria-hidden="true">
						&nbsp;·&nbsp;
					</span>{footerStatusParts.right}
				{/if}
			</span>
			<div class="flex flex-wrap items-center justify-end gap-2">
				<Button variant="ghost" disabled={applyGenres.isPending} onclick={handleRequestClose}>
					Cancel
				</Button>
				{#if hasNext && !applyToArtist}
					<Button variant="outline" disabled={!canSubmit} onclick={() => requestConfirm(true)}>
						Save & next
					</Button>
				{/if}
				<Button variant="warning" disabled={!canSubmit} onclick={() => requestConfirm(false)}>
					{actionLabel}
				</Button>
			</div>
		</div>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={discardOpen}
	tone="danger"
	title="Discard your genre changes?"
	message="Your unsaved genre edits for this album will be lost."
	confirmLabel="Discard changes"
	cancelLabel="Keep editing"
	onconfirm={handleConfirmDiscard}
/>

<ConfirmDialog
	bind:open={confirmOpen}
	paper
	tone="warning"
	title={confirmCopy.title}
	message={confirmCopy.message}
	confirmLabel={confirmCopy.label}
	pending={applyGenres.isPending}
	onconfirm={handleConfirmedWrite}
/>

<MixedUndoSheet
	bind:open={mixedUndoOpen}
	blockedBundles={mixedBlocked}
	cleanBundles={mixedClean}
	pending={undoOperation.isPending}
	onconfirm={confirmMixedUndo}
/>
