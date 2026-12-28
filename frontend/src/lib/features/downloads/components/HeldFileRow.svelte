<script module lang="ts">
	import { v3 } from '$lib/api/v3/endpoint';
	// Only one preview plays at a time - starting one pauses whatever was playing, so two
	// files never overlap. Separate from the main player: listening never touches the queue.
	let activePreview: HTMLAudioElement | null = null;
	function claimPreview(el: HTMLAudioElement): void {
		if (activePreview && activePreview !== el) activePreview.pause();
		activePreview = el;
	}
</script>

<script lang="ts">
	import type { Snippet } from 'svelte';
	import { Check, Disc3, Pause, Play, RotateCcw, Trash2 } from 'lucide-svelte';

	import { getApiUrl } from '$lib/api/api-utils';
	import {
		createDiscardHeldMutation,
		createImportHeldMutation,
		createRecheckHeldMutation
	} from '$lib/features/downloads/queries/HeldQueries.svelte';
	import { formatCountdown } from '$lib/features/downloads/queries/downloadStatus';
	import LibraryFormatBadge from '$lib/features/library/components/LibraryFormatBadge.svelte';
	import { createFromAlbumMutation } from '$lib/features/requests/queries/RequestMutations.svelte';
	import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { formatAudioSpecs } from '$lib/utils/formatting';

	import HeldForensicSlip from './HeldForensicSlip.svelte';
	import { keptUntil } from './heldExpiry';

	interface Props {
		entry: HeldEntry;
		file: HeldFile;
		/** False where the row sits under its own track, which already names it. */
		showTitle?: boolean;
		/** True where no entry card above says how long the file is kept. */
		showExpiry?: boolean;
		/** Demote this row's primary CTA to outline when a parent card already holds the primary CTA. */
		suppressPrimary?: boolean;
		/** True when rendered inside a paper receipt so forensic evidence stays unnested. */
		embeddedInPaper?: boolean;
		/** More actions, placed before Discard. */
		children?: Snippet;
	}

	let {
		entry,
		file,
		showTitle = true,
		showExpiry = false,
		suppressPrimary = false,
		embeddedInPaper = false,
		children
	}: Props = $props();

	const importMut = createImportHeldMutation();
	const recheckMut = createRecheckHeldMutation();
	const discardMut = createDiscardHeldMutation();
	const fromAlbum = createFromAlbumMutation();

	// Latched once the file has gone: the row stays mounted until the list refetches,
	// so without this a fast second click would act on a file that is no longer held.
	let done = $state(false);
	const busy = $derived(
		importMut.isPending ||
			recheckMut.isPending ||
			discardMut.isPending ||
			fromAlbum.isPending ||
			done ||
			entry.state !== 'held'
	);

	const input = $derived({
		entryId: entry.id,
		fileIds: [file.id],
		releaseGroupMbid: entry.release_group_mbid
	});
	const recording = $derived(file.recording_mbid ?? entry.recording_mbid ?? null);
	const offers = $derived(new Set(file.actions));

	const displayName = $derived(file.display_name || file.original_name);
	const title = $derived(
		file.track_title
			? `${file.track_number ? `${file.track_number}. ` : ''}${file.track_title}`
			: displayName
	);
	const audioSpecs = $derived(
		formatAudioSpecs({
			format: file.file_format,
			bit_depth: file.bit_depth,
			sample_rate: file.sample_rate,
			bit_rate: file.bit_rate
		})
	);
	const hasAudioMeta = $derived(Boolean(file.file_format || audioSpecs));

	// What the check that held it saw, so the person decides informed.
	const evidence = $derived.by(() => {
		const heard = file.evidence_title?.trim();
		const artist = file.evidence_artist?.trim();
		if (file.reason === 'target_occupied') {
			const detail = file.reason_detail?.trim().replace(/\.+$/, '');
			return detail ? `The file in the way: ${detail}` : null;
		}
		if (file.reason === 'tags_unsupported') {
			const detail = file.reason_detail?.trim().replace(/\.+$/, '');
			return detail || null;
		}
		if (
			(file.reason === 'fingerprint_mismatch' || file.reason === 'fingerprint_unconfirmed') &&
			file.evidence_score != null
		) {
			const by = artist ? ` by ${artist}` : '';
			const pct = Math.round(file.evidence_score * 100);
			return heard
				? `AcoustID heard “${heard}”${by} (${pct}%)`
				: `AcoustID heard a different recording${by} (${pct}%)`;
		}
		if (!heard && !artist) return null;
		const by = artist ? ` by ${artist}` : '';
		if (file.reason === 'tag_mismatch') return `Its tags say “${heard ?? 'unknown'}”${by}`;
		return `Tagged “${heard ?? 'unknown'}”${by}`;
	});

	// -- listen: hear whether it is really the right song --
	let audioEl = $state<HTMLAudioElement | null>(null);
	let sourced = $state(false); // src attached on first play or seek, never eagerly
	let playing = $state(false);
	let currentTime = $state(0);
	let mediaDuration = $state(0);
	const total = $derived(mediaDuration || file.duration_seconds || 0);
	const progressPercent = $derived(
		total > 0 ? Math.min(100, Math.max(0, (currentTime / total) * 100)) : 0
	);
	let failed = $state(false);

	function ensureSource(): void {
		if (audioEl && !sourced) {
			audioEl.src = getApiUrl(
				v3('/api/v3/held/files/{file_id}/audio', { path: { file_id: file.id } })
			);
			sourced = true;
		}
	}

	function togglePlay(): void {
		if (!audioEl) return;
		ensureSource();
		if (playing) {
			audioEl.pause();
		} else {
			claimPreview(audioEl);
			void audioEl.play().catch(() => (failed = true));
		}
	}

	function seek(e: Event): void {
		const value = Number((e.currentTarget as HTMLInputElement).value);
		if (!audioEl || !Number.isFinite(value)) return;
		ensureSource();
		audioEl.currentTime = value;
		currentTime = value;
	}

	const fmt = (s: number) => formatCountdown(Number.isFinite(s) ? s : 0);

	const meta = $derived(
		[
			file.expected_duration_seconds != null && total > 0
				? `Length ${fmt(total)} · expected ${fmt(file.expected_duration_seconds)}`
				: null,
			showExpiry ? keptUntil(entry.expires_at) : null
		]
			.filter(Boolean)
			.join(' · ')
	);

	const settle = { onSuccess: () => (done = true) };
	const settleIfGone = {
		onSuccess: (result: { still_held: number }) => {
			if (result.still_held === 0) done = true;
		}
	};

	// "Use this version" and "Use this file" put this file in place of a better one
	// you already have, so they ask first.
	let replaceOpen = $state(false);
	let discardOpen = $state(false);
	const isForensicReason = $derived(
		file.reason === 'suspect_transcode' ||
			file.reason === 'lower_dynamic_range' ||
			(file.reason === 'corrupt' && file.forensic_md5_mismatch === true)
	);
	const replaceLabel = $derived(
		offers.has('use_this_version')
			? 'Use this version'
			: isForensicReason
				? 'Use anyway'
				: 'Use this file'
	);
	const importLabel = $derived(isForensicReason ? 'Use anyway' : 'Import');
	const primaryAction = $derived<'import' | 'retry' | 'replace' | 'from_album' | null>(
		offers.has('import')
			? 'import'
			: offers.has('retry')
				? 'retry'
				: offers.has('use_this_version') || offers.has('use_this_file')
					? 'replace'
					: offers.has('get_from_album') && recording
						? 'from_album'
						: null
	);

	async function replaceYours(): Promise<void> {
		const result = await importMut.mutateAsync(input);
		if (result.still_held === 0) done = true;
	}
</script>

{#snippet audioQuality()}
	{#if hasAudioMeta}
		<span class="inline-flex flex-wrap items-center gap-1.5">
			{#if file.file_format}
				<LibraryFormatBadge format={file.file_format} size="badge-xs" />
			{/if}
			{#if audioSpecs}
				<span class="font-mono text-xs whitespace-nowrap text-muted tabular-nums">
					{audioSpecs}
				</span>
			{/if}
		</span>
	{/if}
{/snippet}

<div class="space-y-2">
	{#if showTitle}
		<div class="flex flex-wrap items-center gap-x-2 gap-y-1">
			<p class="min-w-0 max-w-full truncate text-sm font-semibold" title={file.original_name}>
				{title}
			</p>
			{@render audioQuality()}
		</div>
	{:else if hasAudioMeta}
		<div>{@render audioQuality()}</div>
	{/if}
	<p class="text-xs text-muted">
		{file.reason_text}{#if evidence}{` ${evidence}.`}{/if}
	</p>
	{#if file.reason_action}
		<p class="text-xs text-muted">{file.reason_action}</p>
	{/if}
	{#if meta}
		<p class="text-xs tabular-nums text-muted">{meta}</p>
	{/if}
	<HeldForensicSlip {file} embedded={embeddedInPaper} />

	<div class="flex items-center gap-2">
		<IconButton
			size="sm"
			icon={playing ? Pause : Play}
			label={playing ? 'Pause' : 'Listen'}
			class="relative z-10 shrink-0"
			onclick={togglePlay}
			disabled={failed}
		/>
		<input
			type="range"
			class="dn-range dn-range-seek min-w-0 flex-1"
			style:--fill="{progressPercent}%"
			min="0"
			max={total || 1}
			step="0.1"
			value={currentTime}
			oninput={seek}
			disabled={failed}
			aria-label="Scrub {title}"
		/>
		<span class="shrink-0 text-xs tabular-nums text-muted">
			{fmt(currentTime)} / {fmt(total)}
		</span>
		<audio
			bind:this={audioEl}
			preload="none"
			onplay={() => (playing = true)}
			onpause={() => (playing = false)}
			onended={() => {
				playing = false;
				currentTime = 0;
			}}
			ontimeupdate={() => (currentTime = audioEl?.currentTime ?? 0)}
			onloadedmetadata={() => {
				const d = audioEl?.duration;
				if (d && Number.isFinite(d)) mediaDuration = d;
			}}
			onerror={() => (failed = true)}
		></audio>
	</div>
	{#if failed}
		<p class="text-xs text-muted">Can't play this one here.</p>
	{/if}

	<div class="flex flex-wrap items-center gap-1.5">
		{#if offers.has('import')}
			<Button
				variant={!suppressPrimary && primaryAction === 'import' ? 'primary' : 'outline'}
				size="xs"
				icon={Check}
				onclick={() => importMut.mutate(input, settleIfGone)}
				disabled={busy}
			>
				{importLabel}
			</Button>
		{/if}
		{#if offers.has('retry')}
			<Button
				variant={!suppressPrimary && primaryAction === 'retry' ? 'primary' : 'outline'}
				size="xs"
				icon={RotateCcw}
				onclick={() => importMut.mutate(input, settleIfGone)}
				disabled={busy}
			>
				Retry
			</Button>
		{/if}
		{#if offers.has('use_this_version') || offers.has('use_this_file')}
			<Button
				variant={!suppressPrimary && primaryAction === 'replace' ? 'primary' : 'outline'}
				size="xs"
				icon={Check}
				onclick={() => (replaceOpen = true)}
				disabled={busy}
			>
				{replaceLabel}
			</Button>
		{/if}
		{#if offers.has('get_from_album') && recording}
			<Button
				variant={!suppressPrimary && primaryAction === 'from_album' ? 'primary' : 'outline'}
				size="xs"
				icon={Disc3}
				onclick={() => fromAlbum.mutate(recording)}
				disabled={busy}
			>
				Get it from the album
			</Button>
		{/if}
		{#if offers.has('recheck')}
			<Button
				variant="ghost"
				size="xs"
				icon={RotateCcw}
				loading={recheckMut.isPending}
				onclick={() => recheckMut.mutate(input, settleIfGone)}
				disabled={busy}
			>
				Re-check
			</Button>
		{/if}
		{@render children?.()}
		<Button
			variant="ghost"
			size="xs"
			icon={Trash2}
			onclick={() =>
				entry.origin === 'import_folder' ? (discardOpen = true) : discardMut.mutate(input, settle)}
			disabled={busy}
			aria-label="Discard {title}"
		>
			Discard
		</Button>
	</div>
</div>

<!-- A file left in the import folder is the person's own copy: deleting it asks first. -->
<ConfirmDialog
	bind:open={discardOpen}
	title="Discard 1 file?"
	message="It is deleted from the import folder. Nothing in your library changes."
	confirmLabel="Discard"
	tone="danger"
	paper
	pending={discardMut.isPending}
	onconfirm={() => discardMut.mutateAsync(input).then(() => (done = true))}
/>

<ConfirmDialog
	bind:open={replaceOpen}
	title="{replaceLabel}?"
	message="Yours goes to the recycle bin."
	confirmLabel={replaceLabel}
	tone="warning"
	paper
	focusTitle
	pending={importMut.isPending}
	onconfirm={replaceYours}
/>
