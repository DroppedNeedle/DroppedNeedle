<script lang="ts">
	import {
		Check,
		ChevronDown,
		Disc3,
		RefreshCw,
		RotateCcw,
		Scale,
		Search,
		Trash2
	} from 'lucide-svelte';
	import type { Component } from 'svelte';
	import { readonlyMap } from '$lib/utils/collections';

	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import {
		createDiscardHeldMutation,
		createImportHeldMutation,
		createRecheckHeldMutation
	} from '$lib/features/downloads/queries/HeldQueries.svelte';
	import { createRetryDownloadMutation } from '$lib/features/downloads/queries/DownloadMutations.svelte';
	import { fetchLocalAlbumTracksV3 } from '$lib/features/library/queries/LocalV3Queries.svelte';
	import type { ComparatorTrack } from '$lib/features/mastering/MasteringComparatorModal.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { safeErrorMessage, toastStore } from '$lib/stores/toast';
	import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';
	import type { components } from '$lib/api/v3/openapi';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';
	import { albumHref } from '$lib/utils/entityRoutes';
	import { withBasePath } from '$lib/utils/basePath';

	import HeldFileRow from './HeldFileRow.svelte';
	import HeldForensicSlip from './HeldForensicSlip.svelte';
	import HeldTrackMatchReceipt from './HeldTrackMatchReceipt.svelte';
	import { summarizeHeldFilesAudio } from './heldAudio';
	import { keptUntil, nextTry } from './heldExpiry';

	type HeldFileAction = components['schemas']['HeldFileAction'];
	type MatchModalComponent = typeof import('./DropImportMatchModal.svelte').default;

	const ORIGINS: Record<HeldEntry['origin'], string> = {
		download: 'Download',
		upload: 'Upload',
		import_folder: 'Import folder'
	};

	interface Props {
		entry: HeldEntry;
		/** The upload's name, where the card sits inside its job. */
		name?: string;
		/** Drop the cover and title where the job above already names the upload. */
		compact?: boolean;
		/** Render flat inside an already-bordered container without a second card border. */
		embedded?: boolean;
		/** A download that grabbed the wrong edition: its task, which can hunt again. */
		retryTaskId?: string | null;
		/** Picked for a bulk action; the checkbox shows only when this is set. */
		selected?: boolean;
		onselect?: (on: boolean) => void;
	}

	let {
		entry,
		name,
		compact = false,
		embedded = false,
		retryTaskId = null,
		selected,
		onselect
	}: Props = $props();

	const importMut = createImportHeldMutation();
	const recheckMut = createRecheckHeldMutation();
	const discardMut = createDiscardHeldMutation();
	const retryTask = createRetryDownloadMutation();
	const busy = $derived(
		importMut.isPending ||
			recheckMut.isPending ||
			discardMut.isPending ||
			retryTask.isPending ||
			entry.state !== 'held'
	);

	const files = $derived(
		[...entry.files].sort(
			(a, b) =>
				(a.disc_number ?? 1) - (b.disc_number ?? 1) ||
				(a.track_number ?? 0) - (b.track_number ?? 0) ||
				a.id - b.id
		)
	);
	const single = $derived(files.length === 1);

	// The first file's path: `Album/01.flac`, or a bare name for a loose file.
	const firstPath = $derived(files[0]?.original_name ?? '');
	const firstDisplay = $derived(files[0]?.display_name || firstPath);
	// An upload's files keep the folder they came in; its first part names it.
	const folder = $derived(firstPath.includes('/') ? firstPath.split('/')[0] : null);
	const fileName = $derived((firstDisplay.split('/').pop() ?? '').replace(/\.[^.]*$/, '').trim());
	// What the card and its Match search start from: the album the entry names,
	// else the upload folder (when not the loose-tracks unit), else the file's clean name.
	const guess = $derived(
		entry.album_title || (!entry.is_loose_unit && name ? name : folder) || fileName || ''
	);
	const title = $derived(guess || 'Held files');

	function isForensicFile(file: HeldFile): boolean {
		return (
			file.reason === 'suspect_transcode' ||
			file.reason === 'lower_dynamic_range' ||
			(file.reason === 'corrupt' && file.forensic_md5_mismatch === true)
		);
	}

	function fileHasDiffEvidence(file: HeldFile): boolean {
		if (
			file.reason === 'fingerprint_mismatch' ||
			file.reason === 'fingerprint_unconfirmed' ||
			file.reason === 'tag_mismatch' ||
			isForensicFile(file)
		) {
			return true;
		}
		if (file.duration_seconds != null && file.expected_duration_seconds != null) {
			return Math.abs(Math.round(file.duration_seconds - file.expected_duration_seconds)) > 3;
		}
		return false;
	}
	const forensicFiles = $derived(files.filter(isForensicFile));
	const summaryForensicFile = $derived.by((): HeldFile | null => {
		if (forensicFiles.length === 0) return null;
		const md5 = forensicFiles.find(
			(f) => f.reason === 'corrupt' && f.forensic_md5_mismatch === true
		);
		if (md5) return md5;
		const drFiles = forensicFiles.filter((f) => f.reason === 'lower_dynamic_range');
		if (drFiles.length > 0) {
			const drDrop = (f: HeldFile): number =>
				f.forensic_existing_dr_score != null && f.forensic_dr_score != null
					? f.forensic_existing_dr_score - f.forensic_dr_score
					: -Infinity;
			return drFiles.reduce((worst, cur) => (drDrop(cur) > drDrop(worst) ? cur : worst));
		}
		// Prefer the highest-confidence suspect transcode file with a spectral profile
		// rather than blindly picking forensicFiles[0] (which can be an Inconclusive intro).
		return forensicFiles.reduce((best, cur) => {
			const bestScore =
				(best.forensic_spectral_profile?.length ? 2 : 0) + (best.forensic_confidence ?? -1);
			const curScore =
				(cur.forensic_spectral_profile?.length ? 2 : 0) + (cur.forensic_confidence ?? -1);
			return curScore > bestScore ? cur : best;
		});
	});
	const canCompareAb = $derived(
		Boolean(
			entry.check_album_id &&
			files.some(
				(f) =>
					f.reason === 'lower_dynamic_range' ||
					f.actions.includes('use_this_file') ||
					f.actions.includes('use_this_version')
			)
		)
	);
	const mismatchCount = $derived(files.filter(fileHasDiffEvidence).length);
	const singleHasDiff = $derived(single && files[0] ? fileHasDiffEvidence(files[0]) : false);
	const audioSummary = $derived(single ? null : summarizeHeldFilesAudio(files));
	// An admin sees everyone's held entries: say whose request this is, by the
	// display name they chose (never their login name). Compact cards sit inside
	// a drop-import job header that already names the uploader.
	const owner = $derived(
		!compact && authStore.isAdmin && entry.user_id && entry.user_id !== authStore.user?.id
			? `For ${entry.user_name?.trim() || 'No display name'}`
			: null
	);
	const subtitle = $derived(
		[
			entry.artist_name,
			`${files.length} ${files.length === 1 ? 'file' : 'files'}`,
			audioSummary,
			ORIGINS[entry.origin],
			owner
		]
			.filter(Boolean)
			.join(' · ')
	);

	// Each distinct reason once, with how many files it holds when the entry has several.
	const reasons = $derived.by(() => {
		const counts = readonlyMap<string, number>();
		for (const file of files) counts.set(file.reason_text, (counts.get(file.reason_text) ?? 0) + 1);
		return [...counts].map(([text, count]) => ({ text, count }));
	});

	function idsOffering(action: HeldFileAction): number[] {
		return files.filter((file) => file.actions.includes(action)).map((file) => file.id);
	}
	const importIds = $derived(idsOffering('import'));
	const useThisFileIds = $derived(idsOffering('use_this_file'));
	const retryIds = $derived(idsOffering('retry'));
	const recheckIds = $derived(idsOffering('recheck'));
	const importIsForensic = $derived(
		importIds.length > 0 && files.some((f) => importIds.includes(f.id) && isForensicFile(f))
	);
	const canMatch = $derived(authStore.isTrusted);

	// A better copy waits until a curator checks the album it would go on:
	// its edition sheet, which runs the held files once the edition is
	// settled and comes back here.
	const checkIds = $derived(
		files.filter((file) => file.reason === 'album_needs_check').map((file) => file.id)
	);
	const checkHref = $derived.by(() => {
		if (!entry.check_album_id || !checkIds.length || !authStore.isTrusted) return null;
		const query = new URLSearchParams({
			edition: 'choose',
			from: 'downloads',
			held: String(entry.id),
			files: checkIds.join(',')
		});
		return withBasePath(`/album/${encodeURIComponent(entry.check_album_id)}?${query}`);
	});

	type PrimaryAction = 'check' | 'import' | 'use_this_file' | 'retry' | 'match' | null;
	const primaryAction = $derived<PrimaryAction>(
		checkHref
			? 'check'
			: importIds.length > 0
				? 'import'
				: useThisFileIds.length > 0
					? 'use_this_file'
					: retryIds.length > 0
						? 'retry'
						: canMatch
							? 'match'
							: null
	);
	const singleFileHasPrimary = $derived.by(() => {
		if (!single || !files[0]) return false;
		const f = files[0];
		const hasRecording = Boolean(f.recording_mbid ?? entry.recording_mbid);
		return f.actions.some(
			(action) =>
				action === 'import' ||
				action === 'retry' ||
				action === 'use_this_version' ||
				action === 'use_this_file' ||
				(action === 'get_from_album' && hasRecording)
		);
	});

	const expiry = $derived(keptUntil(entry.expires_at));
	const retrying = $derived(
		entry.files.some((file) => file.actions.includes('retry'))
			? entry.state === 'placing'
				? 'Retrying now'
				: nextTry(entry.next_retry_at)
			: null
	);

	const forFiles = (fileIds: number[]) => ({
		entryId: entry.id,
		fileIds,
		releaseGroupMbid: entry.release_group_mbid
	});

	let filesOpen = $state(false);
	let replaceOpen = $state(false);
	let forensicImportOpen = $state(false);
	let discardOpen = $state(false);
	let matching = $state(false);
	let MatchModal = $state.raw<MatchModalComponent | null>(null);
	let matchLoading = $state(false);
	let matchLoadError = $state<string | null>(null);

	type ComparatorModalComponent = Component<{
		open: boolean;
		sideA: ComparatorTrack;
		sideB: ComparatorTrack;
		chooseALabel?: string;
		chooseBLabel?: string;
		onchoose?: (winner: 'A' | 'B') => void;
		onclose: () => void;
	}>;
	let compareOpen = $state(false);
	let compareLoading = $state(false);
	let CompareModal = $state.raw<ComparatorModalComponent | null>(null);
	let compareSideA = $state.raw<ComparatorTrack | null>(null);
	let compareSideB = $state.raw<ComparatorTrack | null>(null);

	const forensicOverrideTitle = $derived.by(() => {
		if (summaryForensicFile?.reason === 'corrupt') {
			return importIds.length === 1
				? 'Import file with failed FLAC MD5 anyway?'
				: `Import ${importIds.length} files with failed FLAC MD5 anyway?`;
		}
		return importIds.length === 1
			? 'Import suspect transcode anyway?'
			: `Import ${importIds.length} suspect files anyway?`;
	});
	const forensicOverrideMessage = $derived(
		summaryForensicFile?.reason === 'corrupt'
			? 'FLAC checksum verification failed on this download. Importing places a potentially damaged file into your library.'
			: 'Spectral analysis flagged a sharp frequency cliff suggesting a lossy transcode. Importing overrides the check and places these files into your library.'
	);

	async function openAbComparator(): Promise<void> {
		if (!entry.check_album_id) return;
		const heldCandidate = summaryForensicFile ?? files[0];
		if (!heldCandidate) return;
		compareLoading = true;
		try {
			const [albumTracks, mod] = await Promise.all([
				fetchLocalAlbumTracksV3(entry.check_album_id),
				CompareModal
					? Promise.resolve({ default: CompareModal })
					: import('$lib/features/mastering/MasteringComparatorModal.svelte')
			]);
			const match =
				albumTracks.items.find(
					(t) =>
						(heldCandidate.recording_mbid && t.recording_mbid === heldCandidate.recording_mbid) ||
						(heldCandidate.track_number != null &&
							t.track_number === heldCandidate.track_number &&
							(heldCandidate.disc_number ?? 1) === t.disc_number)
				) ?? albumTracks.items[0];
			if (!match) {
				toastStore.show({
					message: 'Could not find a matching library track to compare against.',
					type: 'info'
				});
				return;
			}
			compareSideA = {
				label: 'Yours (Library)',
				title: match.title,
				subtitle: `${match.artist_name} · ${match.album_title}`,
				source: { kind: 'track', trackId: match.id },
				format: match.format,
				bitDepth: match.bit_depth,
				sampleRate: match.sample_rate,
				bitRate: match.bit_rate,
				drScore: match.dr_score ?? heldCandidate.forensic_existing_dr_score ?? null,
				lraLu: match.lra_lu,
				truePeakDbtp: match.true_peak_dbtp,
				plrDb: match.plr_db
			};
			compareSideB = {
				label: 'Incoming (Held)',
				title: heldCandidate.track_title || heldCandidate.display_name,
				subtitle: heldCandidate.original_name,
				source: { kind: 'held', fileId: heldCandidate.id },
				format: heldCandidate.file_format,
				bitDepth: heldCandidate.bit_depth,
				sampleRate: heldCandidate.sample_rate,
				bitRate: heldCandidate.bit_rate,
				drScore: heldCandidate.forensic_dr_score ?? null
			};
			CompareModal = mod.default;
			compareOpen = true;
		} catch (err) {
			toastStore.fromError(err, 'Could not open the A/B mastering comparator.');
		} finally {
			compareLoading = false;
		}
	}

	async function openMatchModal() {
		matching = true;
		if (MatchModal) {
			matchLoadError = null;
			return;
		}
		matchLoading = true;
		matchLoadError = null;
		try {
			const mod = await import('./DropImportMatchModal.svelte');
			MatchModal = mod.default;
		} catch (err) {
			matchLoadError = safeErrorMessage(err, 'Could not load the album picker.');
			toastStore.fromError(err, 'Could not load the album picker.');
		} finally {
			matchLoading = false;
		}
	}
</script>

{#snippet retryDownloadButton(size: 'xs' | 'sm')}
	<Button
		variant="ghost"
		{size}
		icon={RefreshCw}
		loading={retryTask.isPending}
		onclick={() => retryTaskId && retryTask.mutate(retryTaskId)}
		disabled={busy}
	>
		{retryTask.isPending ? 'Retrying…' : 'Retry download'}
	</Button>
{/snippet}

{#snippet cardBody()}
	<div class="flex items-start gap-3 sm:gap-4">
		{#if selected !== undefined}
			<!-- the label is the 44px target; the margins keep the box where it was -->
			<label
				class="-my-2 -mr-3 -ml-2.5 flex size-11 shrink-0 cursor-pointer items-center justify-center"
			>
				<input
					type="checkbox"
					class="checkbox checkbox-sm"
					checked={selected}
					aria-label={`Select ${title}`}
					onchange={(event) => onselect?.(event.currentTarget.checked)}
				/>
			</label>
		{/if}
		{#if !compact}
			<div class="relative size-16 shrink-0 overflow-hidden rounded-sm sm:size-22">
				{#if entry.release_group_mbid}
					<AlbumImage
						mbid={entry.release_group_mbid}
						alt={title}
						size="full"
						requestSize={250}
						rounded="none"
						className="h-full w-full"
					/>
				{:else}
					<CoverPlaceholder name={title} />
				{/if}
			</div>
		{/if}

		<div class="min-w-0 flex-1">
			{#if !compact}
				<h3 class="truncate text-lg font-bold sm:text-xl">
					{#if entry.release_group_mbid}
						<a
							href={albumHref(entry.release_group_mbid)}
							class="underline decoration-2 underline-offset-4 transition-colors hover:text-title motion-reduce:transition-none"
						>
							{title}
						</a>
					{:else}
						{title}
					{/if}
				</h3>
			{/if}
			<p class="mt-1 font-mono text-xs tracking-wide break-words text-muted uppercase tabular-nums">
				{subtitle}<span aria-hidden="true">&nbsp;·&nbsp;</span><span class="whitespace-nowrap">
					{expiry}
				</span>
			</p>
			{#if retrying}
				<p class="mt-0.5 flex items-center gap-1.5 text-xs text-muted">
					<RefreshCw
						class="size-3 shrink-0 {entry.state === 'placing' ? 'animate-spin motion-keep' : ''}"
						aria-hidden="true"
					/>
					<span>{retrying}</span>
				</p>
			{/if}
			{#if single && files[0]}
				<div class="mt-3 border-t border-line pt-3">
					<HeldFileRow {entry} file={files[0]} suppressPrimary={Boolean(checkHref)}>
						{#if checkHref}
							<Button variant="primary" size="xs" icon={Disc3} href={checkHref}>
								Check this album
							</Button>
						{/if}
						{#if retryTaskId}
							{@render retryDownloadButton('xs')}
						{/if}
						{#if canMatch}
							<Button
								variant={!checkHref && !singleFileHasPrimary ? 'primary' : 'ghost'}
								size="xs"
								icon={Search}
								loading={matchLoading}
								onclick={openMatchModal}
								disabled={busy}
							>
								Match…
							</Button>
						{/if}
						{#if singleHasDiff}
							<Button
								variant="ghost"
								size="xs"
								onclick={() => (filesOpen = !filesOpen)}
								aria-expanded={filesOpen}
							>
								{filesOpen ? 'Hide diff' : 'Track diff'}
							</Button>
						{/if}
					</HeldFileRow>
					{#if singleHasDiff && filesOpen}
						<HeldTrackMatchReceipt {entry} files={[files[0]]} showRowControls={false} />
					{/if}
				</div>
			{:else}
				<ul class="mt-2 space-y-0.5 text-sm text-base-content">
					{#each reasons as reason (reason.text)}
						<li>
							{reason.text}{#if reasons.length > 1}<span class="text-muted">
									{` (${reason.count})`}
								</span>{/if}
						</li>
					{/each}
				</ul>

				{#if summaryForensicFile}
					<div class="mt-2.5">
						<HeldForensicSlip
							file={summaryForensicFile}
							summary={entry.forensic_summary}
							onCompareAb={canCompareAb ? () => void openAbComparator() : undefined}
						/>
					</div>
				{/if}

				<div class="mt-3 flex flex-wrap items-center gap-2">
					{#if checkHref}
						<Button
							variant={primaryAction === 'check' ? 'primary' : 'outline'}
							size="sm"
							icon={Disc3}
							href={checkHref}
						>
							Check this album
						</Button>
					{/if}
					{#if importIds.length > 0}
						<Button
							variant={primaryAction === 'import' ? 'primary' : 'outline'}
							size="sm"
							icon={Check}
							onclick={() =>
								importIsForensic
									? (forensicImportOpen = true)
									: importMut.mutate(forFiles(importIds))}
							disabled={busy}
						>
							{#if importIsForensic}
								{importIds.length === files.length
									? 'Use anyway'
									: `Use ${importIds.length} anyway`}
							{:else}
								{importIds.length === files.length ? 'Import all' : `Import ${importIds.length}`}
							{/if}
						</Button>
					{/if}
					{#if useThisFileIds.length > 0}
						<Button
							variant={primaryAction === 'use_this_file' ? 'primary' : 'outline'}
							size="sm"
							icon={Check}
							onclick={() => (replaceOpen = true)}
							disabled={busy}
						>
							{#if importIds.length > 0}
								{`Replace ${useThisFileIds.length}`}
							{:else if useThisFileIds.length === files.length}
								Use anyway
							{:else}
								{`Use ${useThisFileIds.length} anyway`}
							{/if}
						</Button>
					{/if}
					{#if canCompareAb && !summaryForensicFile}
						<Button
							variant="outline"
							size="sm"
							icon={Scale}
							loading={compareLoading}
							onclick={() => void openAbComparator()}
							disabled={busy}
						>
							Compare A/B
						</Button>
					{/if}
					{#if retryIds.length > 0}
						<Button
							variant={primaryAction === 'retry' ? 'primary' : 'outline'}
							size="sm"
							icon={RotateCcw}
							onclick={() => importMut.mutate(forFiles(retryIds))}
							disabled={busy}
						>
							Retry
						</Button>
					{/if}
					{#if retryTaskId}
						{@render retryDownloadButton('sm')}
					{/if}
					{#if canMatch}
						<Button
							variant={primaryAction === 'match' ? 'primary' : 'outline'}
							size="sm"
							icon={Search}
							loading={matchLoading}
							onclick={openMatchModal}
							disabled={busy}
						>
							Match…
						</Button>
					{/if}
					{#if recheckIds.length > 0}
						<Button
							variant="ghost"
							size="sm"
							icon={RotateCcw}
							loading={recheckMut.isPending}
							onclick={() => recheckMut.mutate(forFiles(recheckIds))}
							disabled={busy}
						>
							Re-check
						</Button>
					{/if}
					<Button
						variant="ghost"
						size="sm"
						icon={Trash2}
						onclick={() => (discardOpen = true)}
						disabled={busy}
					>
						{retryTaskId ? 'Discard & try next' : 'Discard all'}
					</Button>
				</div>

				<div class="mt-3 border-t border-line pt-3">
					<button
						type="button"
						class="flex min-h-11 w-full items-center justify-between gap-3 py-2 text-left text-xs font-semibold text-muted hover:text-base-content sm:min-h-8 sm:py-1"
						onclick={() => (filesOpen = !filesOpen)}
						aria-expanded={filesOpen}
					>
						<span class="flex flex-wrap items-center gap-2">
							<span>
								{filesOpen ? 'Hide track receipt' : `Inspect match (${files.length} files)`}
							</span>
							{#if mismatchCount > 0}
								<span class="font-mono text-xs text-warning tabular-nums">
									{mismatchCount}
									{mismatchCount === 1 ? 'mismatch' : 'mismatches'}
								</span>
							{/if}
						</span>
						<ChevronDown
							class="size-4 shrink-0 transition-transform motion-reduce:transition-none {filesOpen
								? 'rotate-180'
								: ''}"
							aria-hidden="true"
						/>
					</button>
					{#if filesOpen}
						<HeldTrackMatchReceipt {entry} {files} suppressRowPrimary={primaryAction !== null} />
					{/if}
				</div>
			{/if}
			{#if matching && matchLoadError}
				<div
					class="mt-3 flex flex-wrap items-center justify-between gap-2 rounded-field border border-error p-2.5 text-xs text-error"
					role="alert"
				>
					<span>{matchLoadError}</span>
					<div class="flex items-center gap-1.5">
						<Button variant="outline" size="xs" onclick={openMatchModal}>Retry</Button>
						<Button
							variant="ghost"
							size="xs"
							onclick={() => {
								matching = false;
								matchLoadError = null;
							}}
						>
							Dismiss
						</Button>
					</div>
				</div>
			{/if}
		</div>
	</div>
{/snippet}

{#if embedded}
	<article class="rounded-field border border-line bg-base-100 p-3 sm:p-3.5">
		{@render cardBody()}
	</article>
{:else}
	<Card
		as="article"
		variant="bordered"
		padding="md"
		selected={selected === true}
		class="border-warning sm:p-5"
	>
		{@render cardBody()}
	</Card>
{/if}

<ConfirmDialog
	bind:open={replaceOpen}
	title={useThisFileIds.length === 1
		? 'Use this file anyway?'
		: `Use ${useThisFileIds.length} files anyway?`}
	message="Yours goes to the recycle bin."
	confirmLabel="Use anyway"
	tone="warning"
	paper
	focusTitle
	pending={importMut.isPending}
	onconfirm={() => importMut.mutateAsync(forFiles(useThisFileIds))}
/>

<ConfirmDialog
	bind:open={forensicImportOpen}
	title={forensicOverrideTitle}
	message={forensicOverrideMessage}
	confirmLabel="Use anyway"
	tone="warning"
	paper
	focusTitle
	pending={importMut.isPending}
	onconfirm={() => importMut.mutateAsync(forFiles(importIds))}
/>

<ConfirmDialog
	bind:open={discardOpen}
	title={retryTaskId
		? `Discard ${files.length} files and try next?`
		: `Discard ${files.length} files?`}
	message={entry.origin === 'import_folder'
		? 'They are deleted from the import folder. Nothing in your library changes.'
		: retryTaskId
			? 'These held files are deleted and DroppedNeedle will search for another release. Nothing in your library changes.'
			: 'They are deleted. Nothing in your library changes.'}
	confirmLabel={retryTaskId ? 'Discard & try next' : 'Discard'}
	tone="danger"
	paper={entry.origin === 'import_folder'}
	pending={discardMut.isPending || retryTask.isPending}
	onconfirm={async () => {
		await discardMut.mutateAsync(forFiles(files.map((file) => file.id)));
		if (retryTaskId) {
			await retryTask.mutateAsync(retryTaskId);
		}
	}}
/>

{#if compareOpen && CompareModal && compareSideA && compareSideB}
	<CompareModal
		bind:open={compareOpen}
		sideA={compareSideA}
		sideB={compareSideB}
		chooseALabel="Keep library copy & discard held"
		chooseBLabel="Use incoming copy"
		onchoose={(winner) => {
			compareOpen = false;
			if (winner === 'A') {
				discardOpen = true;
			} else if (useThisFileIds.length > 0) {
				replaceOpen = true;
			} else if (importIds.length > 0) {
				if (importIsForensic) forensicImportOpen = true;
				else importMut.mutate(forFiles(importIds));
			}
		}}
		onclose={() => (compareOpen = false)}
	/>
{/if}

{#if matching && MatchModal}
	<MatchModal
		entryId={entry.id}
		name={title}
		search={guess}
		artist={entry.artist_name}
		fileCount={files.length}
		releaseGroupMbid={entry.release_group_mbid}
		onclose={() => (matching = false)}
	/>
{/if}
