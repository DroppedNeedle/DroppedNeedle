<script lang="ts">
	import { Check, ChevronDown, Disc3, RefreshCw, RotateCcw, Search, Trash2 } from 'lucide-svelte';
	import { readonlyMap } from '$lib/utils/collections';

	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import DropImportMatchModal from '$lib/features/downloads/components/DropImportMatchModal.svelte';
	import {
		createDiscardHeldMutation,
		createImportHeldMutation,
		createRecheckHeldMutation
	} from '$lib/features/downloads/queries/HeldQueries.svelte';
	import { createRetryDownloadMutation } from '$lib/features/downloads/queries/DownloadMutations.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import type { HeldEntry } from '$lib/features/downloads/queries/types';
	import type { components } from '$lib/api/v3/openapi';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';
	import { albumHref } from '$lib/utils/entityRoutes';
	import { withBasePath } from '$lib/utils/basePath';

	import HeldFileRow from './HeldFileRow.svelte';
	import { summarizeHeldFilesAudio } from './heldAudio';
	import { keptUntil, nextTry } from './heldExpiry';

	type HeldFileAction = components['schemas']['HeldFileAction'];

	const ORIGINS: Record<HeldEntry['origin'], string> = {
		download: 'Download',
		upload: 'Upload',
		import_folder: 'Import folder'
	};
	// The unit the server names files dropped without a folder (`extract::LOOSE_UNIT_NAME`).
	// It names no album.
	const LOOSE_UNIT = 'Loose tracks';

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
	// An upload's files keep the folder they came in; its first part names it.
	const folder = $derived(firstPath.includes('/') ? firstPath.split('/')[0] : null);
	const fileName = $derived(
		(firstPath.split('/').pop() ?? '')
			// An upload is staged as `000_name`; the number is ours, not the file's.
			.replace(/^\d{3}_/, '')
			.replace(/\.[^.]*$/, '')
			.trim()
	);
	// What the card and its Match search start from: the album the entry names,
	// else the folder (never the loose unit), else the first file's name.
	const guess = $derived(
		entry.album_title || (name && name !== LOOSE_UNIT ? name : folder) || fileName || ''
	);
	const title = $derived(guess || 'Held files');
	const audioSummary = $derived(single ? null : summarizeHeldFilesAudio(files));
	const subtitle = $derived(
		[
			entry.artist_name,
			`${files.length} ${files.length === 1 ? 'file' : 'files'}`,
			audioSummary,
			ORIGINS[entry.origin]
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
	const retryIds = $derived(idsOffering('retry'));
	const recheckIds = $derived(idsOffering('recheck'));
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

	type PrimaryAction = 'check' | 'import' | 'retry' | 'match' | null;
	const primaryAction = $derived<PrimaryAction>(
		checkHref
			? 'check'
			: importIds.length > 0
				? 'import'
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
	let discardOpen = $state(false);
	let matching = $state(false);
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
			<p class="mt-1 font-mono text-xs tracking-wide text-muted uppercase tabular-nums">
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
					<HeldFileRow {entry} file={files[0]}>
						{#if checkHref}
							<Button
								variant={singleFileHasPrimary ? 'outline' : 'primary'}
								size="xs"
								icon={Disc3}
								href={checkHref}
							>
								Check this album
							</Button>
						{/if}
						{#if retryTaskId}
							{@render retryDownloadButton('xs')}
						{/if}
						{#if canMatch}
							<Button
								variant="ghost"
								size="xs"
								icon={Search}
								onclick={() => (matching = true)}
								disabled={busy}
							>
								Match…
							</Button>
						{/if}
					</HeldFileRow>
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
							onclick={() => importMut.mutate(forFiles(importIds))}
							disabled={busy}
						>
							{importIds.length === files.length ? 'Import all' : `Import ${importIds.length}`}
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
							onclick={() => (matching = true)}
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
						Discard all
					</Button>
				</div>

				<div class="mt-3 border-t border-line pt-3">
					<button
						type="button"
						class="flex w-full items-center justify-between gap-3 text-left text-xs font-semibold text-muted hover:text-base-content"
						onclick={() => (filesOpen = !filesOpen)}
						aria-expanded={filesOpen}
					>
						<span>{filesOpen ? 'Hide files' : `Show ${files.length} files`}</span>
						<ChevronDown
							class="size-4 transition-transform motion-reduce:transition-none {filesOpen
								? 'rotate-180'
								: ''}"
							aria-hidden="true"
						/>
					</button>
					{#if filesOpen}
						<ul class="mt-3 divide-y divide-line">
							{#each files as file (file.id)}
								<li class="py-3 first:pt-0 last:pb-0">
									<HeldFileRow {entry} {file} />
								</li>
							{/each}
						</ul>
					{/if}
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
		class="border-warning/60! sm:p-5"
	>
		{@render cardBody()}
	</Card>
{/if}

<ConfirmDialog
	bind:open={discardOpen}
	title="Discard {files.length} files?"
	message={entry.origin === 'import_folder'
		? 'They are deleted from the import folder. Nothing in your library changes.'
		: 'They are deleted. Nothing in your library changes.'}
	confirmLabel="Discard"
	tone="danger"
	paper={entry.origin === 'import_folder'}
	pending={discardMut.isPending}
	onconfirm={() => discardMut.mutateAsync(forFiles(files.map((file) => file.id)))}
/>

{#if matching}
	<DropImportMatchModal
		entryId={entry.id}
		name={title}
		search={guess}
		fileCount={files.length}
		releaseGroupMbid={entry.release_group_mbid}
		onclose={() => (matching = false)}
	/>
{/if}
