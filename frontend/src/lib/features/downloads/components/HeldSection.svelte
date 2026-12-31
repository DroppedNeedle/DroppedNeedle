<script lang="ts">
	import { browser } from '$app/environment';
	import { tick } from 'svelte';
	import { Check, CircleAlert, RotateCcw, Trash2, X } from 'lucide-svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import { readonlyMap } from '$lib/utils/collections';
	import {
		createBulkHeldMutation,
		createRecheckAllHeldMutation,
		getHeldBulkJobQuery,
		HELD_BULK_LIMIT
	} from '$lib/features/downloads/queries/HeldQueries.svelte';
	import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';
	import {
		applyEffects,
		downloadsChanged,
		dropImportsChanged,
		libraryChanged
	} from '$lib/queries/effects';
	import { serverEvents } from '$lib/queries/events/dispatcher';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import SelectionBar from '$lib/ui/SelectionBar.svelte';

	import HeldEntryCard from './HeldEntryCard.svelte';
	import QueueSectionHead from './QueueSectionHead.svelte';

	interface ActiveBulkJob {
		jobId: string;
		action: 'import' | 'discard';
		total: number;
		names: Record<number, string>;
		remainingIds?: number[];
	}

	function storageKeyFor(userId: string | undefined): string | null {
		return userId ? `dn:held-bulk:${userId}` : null;
	}

	function readStoredJob(userId: string | undefined): ActiveBulkJob | null {
		if (!browser) return null;
		const key = storageKeyFor(userId);
		if (!key) return null;
		try {
			const raw = sessionStorage.getItem(key);
			if (!raw) return null;
			const parsed = JSON.parse(raw) as Partial<ActiveBulkJob>;
			if (
				typeof parsed.jobId === 'string' &&
				(parsed.action === 'import' || parsed.action === 'discard') &&
				typeof parsed.total === 'number'
			) {
				return {
					jobId: parsed.jobId,
					action: parsed.action,
					total: parsed.total,
					names: parsed.names && typeof parsed.names === 'object' ? parsed.names : {},
					remainingIds: Array.isArray(parsed.remainingIds) ? parsed.remainingIds : []
				};
			}
		} catch {
			// sessionStorage may be blocked or corrupt; ignore safely
		}
		return null;
	}

	function writeStoredJob(userId: string | undefined, job: ActiveBulkJob | null): void {
		if (!browser) return;
		const key = storageKeyFor(userId);
		if (!key) return;
		try {
			if (job) {
				sessionStorage.setItem(key, JSON.stringify(job));
			} else {
				sessionStorage.removeItem(key);
			}
		} catch {
			// ignore storage quota / privacy mode errors
		}
	}

	interface Props {
		/** Files waiting for a decision, one entry per download or upload. */
		entries: HeldEntry[];
		/** Total held entries across pages (defaults to loaded count). */
		total?: number;
		/** Whether another cursor page of held entries is available. */
		hasMore?: boolean;
		/** Whether the next page is currently loading. */
		loadingMore?: boolean;
		/** Whether the last load-more request failed. */
		loadMoreError?: boolean;
		/** Fetch the next page of held entries. */
		onloadmore?: () => void;
		/** The download an entry can hunt again from, when it grabbed the wrong edition. */
		retryTaskOf?: (entry: HeldEntry) => string | null;
		/** Optional section anchor id for jump links. */
		id?: string;
		/** The `?held=<id>` deep-link filter, when one is active. */
		heldEntryId?: number | null;
		/** True while the first page of held entries is loading. */
		loading?: boolean;
		/** True when the held list read failed. */
		error?: boolean;
		/** Retries the failed held list read. */
		onretry?: () => void;
		/** Clears the `?held=<id>` filter and shows every held entry. */
		onshowall?: () => void;
	}

	let {
		entries,
		total,
		hasMore = false,
		loadingMore = false,
		loadMoreError = false,
		onloadmore,
		retryTaskOf = () => null,
		id,
		heldEntryId = null,
		loading = false,
		error = false,
		onretry,
		onshowall
	}: Props = $props();

	const filtered = $derived(heldEntryId != null);
	const failed = $derived(error && !loading);
	const missing = $derived(filtered && !loading && !error && entries.length === 0);

	let hashChecked = false;
	$effect(() => {
		if (hashChecked || loading || id !== 'queue-to-decide') return;
		if (typeof window === 'undefined') return;
		hashChecked = true;
		if (window.location.hash !== `#${id}`) return;
		void tick().then(() => {
			const target = document.getElementById(id);
			if (!target) return;
			const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
			target.scrollIntoView({ behavior: still ? 'auto' : 'smooth', block: 'start' });
		});
	});

	const recheckAll = createRecheckAllHeldMutation();
	const recheckEntryIds = $derived(
		entries
			.filter((entry) => entry.files.some((file) => file.actions.includes('recheck')))
			.map((entry) => entry.id)
	);

	// Each hold reason once, with how many entries hold a file for it.
	const ALL = 'all';
	let reason = $state<string>(ALL);
	const reasons = $derived.by(() => {
		const counts = readonlyMap<string, { text: string; count: number }>();
		for (const entry of entries) {
			for (const file of new Map(entry.files.map((f) => [f.reason, f])).values()) {
				const row = counts.get(file.reason) ?? { text: file.reason_text, count: 0 };
				row.count += 1;
				counts.set(file.reason, row);
			}
		}
		return [...counts].sort((a, b) => b[1].count - a[1].count);
	});
	const shown = $derived(
		reason === ALL ? entries : entries.filter((e) => e.files.some((f) => f.reason === reason))
	);

	const selected = new SvelteSet<number>();
	// Only ticked entries the filter shows are acted on, so nothing hidden goes.
	const picked = $derived(shown.filter((e) => selected.has(e.id)));
	const pickedFiles = $derived(picked.flatMap((e) => e.files));
	const allShownPicked = $derived(shown.length > 0 && shown.every((e) => selected.has(e.id)));
	function selectAllShown() {
		for (const entry of shown) selected.add(entry.id);
	}

	const bulk = createBulkHeldMutation();
	let run = $state<{ action: 'import' | 'discard'; done: number; total: number } | null>(null);
	let activeJob = $state<ActiveBulkJob | null>(null);
	let settledJobId = $state<string | null>(null);
	let loadedUserId = $state<string | undefined>(undefined);
	let queuedNote = $state<string | null>(null);
	let confirming = $state<'import' | 'discard' | null>(null);
	let failures = $state<{ name: string; error: string }[]>([]);
	let stopped = $state<{ error: string; unsure: number } | null>(null);
	const nameOf = (entry: HeldEntry | undefined) =>
		[entry?.artist_name, entry?.album_title].filter(Boolean).join(' - ') ||
		entry?.files[0]?.display_name ||
		entry?.files[0]?.original_name ||
		'Held files';

	// Restore any in-flight durable bulk job for the signed-in user across reload,
	// and clear immediately on sign-out or account switch.
	$effect(() => {
		const uid = authStore.user?.id;
		if (uid === loadedUserId) return;
		loadedUserId = uid;
		settledJobId = null;
		activeJob = uid ? readStoredJob(uid) : null;
	});

	const bulkJobQuery = getHeldBulkJobQuery(() => activeJob?.jobId ?? null);

	// SSE-driven live progress strictly while a durable bulk job is active (zero polling timers).
	$effect(() => {
		if (!activeJob) return;
		let debounceTimer: ReturnType<typeof setTimeout> | null = null;
		const unsub = serverEvents.on('downloads.changed', () => {
			if (debounceTimer !== null) clearTimeout(debounceTimer);
			debounceTimer = setTimeout(() => {
				debounceTimer = null;
				void bulkJobQuery.refetch();
			}, 150);
		});
		return () => {
			if (debounceTimer !== null) clearTimeout(debounceTimer);
			unsub();
		};
	});

	// Settle active durable bulk job when it finishes, fails, or disappears (404).
	$effect(() => {
		const job = activeJob;
		if (!job) return;
		if (bulkJobQuery.isError) {
			activeJob = null;
			writeStoredJob(authStore.user?.id, null);
			return;
		}
		const data = bulkJobQuery.data;
		if (!data || data.job_id !== job.jobId) return;
		if (data.state !== 'done' && data.state !== 'failed') return;
		if (settledJobId === job.jobId) return;
		settledJobId = job.jobId;

		const failedItems = data.results.filter((r) => r.status === 'failed');
		const doneCount = data.results.filter((r) => r.status === 'done').length;
		const remaining = job.remainingIds ?? [];
		const retryIds = [...failedItems.map((r) => r.entry_id), ...remaining];
		selected.clear();
		for (const id of retryIds) selected.add(id);

		failures = failedItems.map((r) => ({
			name: job.names[r.entry_id] ?? 'Held files',
			error: r.message ?? 'This entry could not be handled.'
		}));
		stopped =
			data.state === 'failed'
				? {
						error:
							data.message ??
							'The bulk import stopped before finishing. Review any remaining held entries and try again.',
						unsure: Math.max(0, data.total - data.processed)
					}
				: null;

		const verb = job.action === 'import' ? 'Imported' : 'Discarded';
		if (data.state === 'failed') {
			toastStore.show({
				message:
					data.message ??
					'The bulk import stopped before finishing. Review any remaining held entries and try again.',
				type: 'error'
			});
		} else {
			const countDone = data.results.length > 0 ? doneCount : data.processed;
			const summary =
				failedItems.length > 0
					? `${verb} ${countDone}, ${failedItems.length} not handled`
					: `${verb} ${countDone}`;
			toastStore.show({ message: summary, type: failedItems.length > 0 ? 'info' : 'success' });
		}

		const uid = authStore.user?.id;
		void applyEffects(downloadsChanged(uid), dropImportsChanged(uid), libraryChanged());
		activeJob = null;
		writeStoredJob(uid, null);
	});

	const working = $derived(run !== null || activeJob !== null);
	const workingAction = $derived(activeJob?.action ?? run?.action ?? null);
	const workingProgress = $derived.by(() => {
		if (activeJob) {
			return {
				done: bulkJobQuery.data?.processed ?? 0,
				total: bulkJobQuery.data?.total ?? activeJob.total
			};
		}
		return run;
	});

	// Match backend `bulk_importable` (`imports_in_bulk`): forensic/DR holds
	// and files AcoustID could not confirm require explicit per-entry review
	// and are never eligible for bulk Import.
	const isForensicHold = (file: HeldFile) =>
		file.reason === 'suspect_transcode' ||
		file.reason === 'lower_dynamic_range' ||
		(file.reason === 'corrupt' && file.forensic_md5_mismatch === true);
	// The files bulk Import takes, as the server picks them: those offering
	// Import or Retry, and those no better than yours. A lower-quality version,
	// a file AcoustID could not confirm, a single found only on its album and a
	// file with no track wait for their own button.
	const takes = (file: HeldFile) =>
		!isForensicHold(file) &&
		file.reason !== 'fingerprint_unconfirmed' &&
		file.actions.some(
			(action) => action === 'import' || action === 'retry' || action === 'use_this_file'
		);
	const isEntryBulkImportable = (entry: HeldEntry) =>
		entry.bulk_importable !== false && entry.files.some(takes);
	const importing = $derived(picked.filter(isEntryBulkImportable));
	const importFiles = $derived(importing.flatMap((e) => e.files.filter(takes)));
	const replaces = $derived(importFiles.filter((f) => f.actions.includes('use_this_file')).length);
	const skipped = $derived(picked.filter((e) => !isEntryBulkImportable(e)));
	const skippedForensicCount = $derived(skipped.filter((e) => e.files.some(isForensicHold)).length);
	const leftOver = $derived(
		importing.reduce((n, e) => n + e.files.filter((f) => !takes(f)).length, 0)
	);
	const importFolderFiles = $derived(
		picked.filter((e) => e.origin === 'import_folder').reduce((n, e) => n + e.files.length, 0)
	);

	const files = (n: number) => `${n} ${n === 1 ? 'file' : 'files'}`;
	const sentence = (text: string) => (/[.!?]$/.test(text.trim()) ? text.trim() : `${text.trim()}.`);
	const entriesText = (n: number) => `${n} ${n === 1 ? 'entry' : 'entries'}`;
	const importLines = $derived(
		importFiles.length === 0
			? [
					skippedForensicCount > 0
						? 'Audio verification holds require individual review and cannot be imported in bulk. Open each entry to inspect or override.'
						: "Nothing ticked can be imported in bulk. Use each entry's own buttons."
				]
			: [
					(importFiles.length === 1
						? '1 file goes into your library.'
						: `${importFiles.length} files go into your library.`) +
						(replaces === 0
							? ''
							: replaces === 1 && importFiles.length === 1
								? ' It replaces your copy, which goes to the recycle bin.'
								: replaces === 1
									? ' 1 replaces your copy, which goes to the recycle bin.'
									: replaces === importFiles.length
										? ` All ${replaces} replace your copies, which go to the recycle bin.`
										: ` ${replaces} replace your copies, which go to the recycle bin.`),
					skipped.length === 1
						? skippedForensicCount === 1
							? `${nameOf(skipped[0])} was flagged by audio verification and stays held for individual review.`
							: `${nameOf(skipped[0])} has nothing to import and stays held.`
						: skipped.length > 1
							? skippedForensicCount === skipped.length
								? `${entriesText(skipped.length)} were flagged by audio verification and stay held for individual review.`
								: `${entriesText(skipped.length)} cannot be imported in bulk and stay held.`
							: '',
					leftOver === 1
						? '1 file needs its own button and stays held.'
						: leftOver > 1
							? `${leftOver} files need their own button and stay held.`
							: ''
				].filter(Boolean)
	);
	const discardLines = $derived([
		importFolderFiles === 0
			? `Deletes ${files(pickedFiles.length)}. Nothing in your library changes.`
			: importFolderFiles === pickedFiles.length
				? `Deletes ${files(pickedFiles.length)} from the import folder. Nothing in your library changes.`
				: `Deletes ${files(pickedFiles.length)}, ${importFolderFiles} of them from the import folder. Nothing in your library changes.`
	]);

	function start(action: 'import' | 'discard') {
		const targets = (action === 'import' ? importing : picked).map((e) => ({
			id: e.id,
			release_group_mbid: e.release_group_mbid
		}));
		const namesRecord: Record<number, string> = {};
		for (const target of targets) {
			namesRecord[target.id] = nameOf(entries.find((e) => e.id === target.id));
		}
		run = {
			action,
			done: 0,
			total: Math.min(targets.length, action === 'import' ? HELD_BULK_LIMIT : targets.length)
		};
		failures = [];
		stopped = null;
		queuedNote = null;
		confirming = null;
		bulk.mutate(
			{
				entries: targets,
				action,
				onProgress: (done) => {
					if (run) run.done = done;
				}
			},
			{
				onSuccess: (result) => {
					if (result.jobId) {
						const queuedCount = result.queued ?? Math.min(targets.length, HELD_BULK_LIMIT);
						const nextJob: ActiveBulkJob = {
							jobId: result.jobId,
							action,
							total: queuedCount,
							names: namesRecord,
							remainingIds: result.remainingIds
						};
						settledJobId = null;
						activeJob = nextJob;
						writeStoredJob(authStore.user?.id, nextJob);
						selected.clear();
						for (const id of result.remainingIds) selected.add(id);
						if (result.remainingIds.length > 0) {
							queuedNote = `${queuedCount} of ${targets.length} queued; remaining entries stay selected for the next batch.`;
						}
						return;
					}
					const handled = new Set(result.results.map((r) => r.entry_id));
					const retryIds = [
						...result.results.filter((r) => r.status === 'failed').map((r) => r.entry_id),
						...targets.filter((t) => !handled.has(t.id)).map((t) => t.id)
					];
					selected.clear();
					for (const id of retryIds) selected.add(id);
					failures = result.results
						.filter((r) => r.status === 'failed')
						.map((r) => ({
							name: namesRecord[r.entry_id] ?? 'Held files',
							error: r.message ?? 'This entry could not be handled.'
						}));
					stopped = result.stopped
						? { error: result.stopped, unsure: targets.length - result.results.length }
						: null;
				},
				onSettled: () => (run = null)
			}
		);
	}
</script>

{#snippet loadError()}
	<div class="alert alert-error flex flex-wrap items-center justify-between gap-3" role="alert">
		<span>Couldn't load the held files.</span>
		<div class="flex flex-wrap items-center gap-2">
			{#if onretry}
				<Button variant="outline" size="xs" class="max-sm:min-h-11" onclick={onretry}>Retry</Button>
			{/if}
			{#if filtered && onshowall}
				<Button variant="ghost" size="xs" class="max-sm:min-h-11" onclick={onshowall}>
					Show all held files
				</Button>
			{/if}
		</div>
	</div>
{/snippet}

<section {id} class="scroll-mt-24">
	{#if failed && entries.length === 0}
		{@render loadError()}
	{:else}
		{#if failed}
			<div class="mb-4">{@render loadError()}</div>
		{/if}
		{#if missing}
			<div class="rounded-box border border-edge bg-base-200 p-4">
				<div class="flex flex-wrap items-center justify-between gap-3" role="status">
					<p class="min-w-0 text-sm text-muted">
						That held copy is no longer waiting for review. It may have been imported, discarded, or
						expired.
					</p>
					{#if onshowall}
						<Button variant="outline" size="sm" class="max-sm:min-h-11" onclick={onshowall}>
							Show all held files
						</Button>
					{/if}
				</div>
			</div>
		{:else}
			{#if filtered}
				<div class="mb-4 rounded-box border border-edge bg-base-200 p-3">
					<div class="flex flex-wrap items-center justify-between gap-3" role="status">
						<p class="font-mono text-xs font-semibold tracking-[0.12em] text-muted uppercase">
							Showing one held copy
						</p>
						{#if onshowall}
							<Button variant="outline" size="sm" class="max-sm:min-h-11" onclick={onshowall}>
								Show all held files
							</Button>
						{/if}
					</div>
				</div>
			{/if}

			{#if loading}
				<div
					class="skeleton h-32 w-full rounded-box"
					role="status"
					aria-busy="true"
					aria-label="Loading held copy"
				></div>
			{:else}
				<QueueSectionHead title="To decide" aside="files kept" count={total ?? entries.length}>
					{#snippet actions()}
						{#if recheckEntryIds.length > 0}
							<Button
								variant="outline"
								size="sm"
								icon={RotateCcw}
								loading={recheckAll.isPending}
								onclick={() => recheckAll.mutate(recheckEntryIds)}
								title="Ask AcoustID again. Files it now confirms are imported"
							>
								{recheckAll.isPending ? 'Checking...' : 'Re-check all'}
							</Button>
						{/if}
					{/snippet}
				</QueueSectionHead>

				{#if entries.length > 1}
					<div class="mb-3 flex flex-wrap items-center gap-2">
						<SelectField
							label="Show"
							bare
							size="sm"
							class="max-w-full"
							bind:value={reason}
							options={[
								{ value: ALL, label: `Every reason (${entries.length})` },
								...reasons.map(([code, row]) => ({
									value: code,
									label: `${row.text} (${row.count})`
								}))
							]}
						/>
						<Button
							variant="ghost"
							size="sm"
							disabled={allShownPicked || shown.length === 0}
							onclick={selectAllShown}
						>
							Select all shown ({shown.length})
						</Button>
					</div>
				{/if}

				{#if entries.length > 1 || working}
					<SelectionBar
						count={picked.length}
						label="Selected held entries"
						{working}
						workingLabel={workingAction === 'import' ? 'Importing' : 'Discarding'}
						progress={workingProgress}
						onclear={() => selected.clear()}
					>
						{#snippet actions()}
							<Button
								variant="warning"
								size="sm"
								icon={Check}
								loading={workingAction === 'import'}
								disabled={importing.length === 0 || working}
								title={picked.length > 0 && importing.length === 0
									? 'Selected entries need individual review before importing'
									: undefined}
								onclick={() => (confirming = 'import')}
							>
								Import
							</Button>
							<Button
								variant="danger-outline"
								size="sm"
								icon={Trash2}
								loading={workingAction === 'discard'}
								disabled={picked.length === 0 || working}
								onclick={() => (confirming = 'discard')}
							>
								Discard
							</Button>
						{/snippet}
					</SelectionBar>
				{/if}

				{#if queuedNote}
					<div class="mb-3 rounded-box border border-edge bg-base-200 p-3">
						<div
							class="flex items-center justify-between gap-2 text-sm text-base-content"
							role="status"
						>
							<span>{queuedNote}</span>
							<IconButton
								icon={X}
								label="Dismiss note"
								size="sm"
								onclick={() => (queuedNote = null)}
							/>
						</div>
					</div>
				{/if}

				{#if failures.length > 0 || stopped}
					<Card variant="bordered" padding="sm" class="mb-3">
						<div class="flex items-start gap-2">
							<CircleAlert class="mt-0.5 size-4 shrink-0 text-error" aria-hidden="true" />
							<div class="min-w-0 flex-1 text-sm" role="status">
								<p class="font-semibold">
									{failures.length > 0
										? `Couldn't handle ${entriesText(failures.length)}`
										: 'Stopped early'}
								</p>
								{#if failures.length > 0}
									<ul class="mt-1 space-y-0.5">
										{#each failures as failure, i (i)}
											<li><span class="font-medium">{failure.name}</span>: {failure.error}</li>
										{/each}
									</ul>
								{/if}
								{#if stopped}
									<p class="mt-1">
										Stopped: {sentence(stopped.error)}
										{entriesText(stopped.unsure)} may not have been handled.
									</p>
								{/if}
							</div>
							<IconButton
								icon={X}
								label="Dismiss"
								size="sm"
								onclick={() => {
									failures = [];
									stopped = null;
								}}
							/>
						</div>
					</Card>
				{/if}

				<div class="space-y-3">
					{#each shown as entry (entry.id)}
						<HeldEntryCard
							{entry}
							retryTaskId={retryTaskOf(entry)}
							selected={entries.length > 1 ? selected.has(entry.id) : undefined}
							onselect={(on) => (on ? selected.add(entry.id) : selected.delete(entry.id))}
						/>
					{/each}
				</div>

				{#if (hasMore || loadMoreError) && onloadmore}
					<div class="mt-4 flex flex-col items-center gap-2">
						{#if total != null && total > entries.length}
							<p class="font-mono text-xs text-muted">
								{entries.length} of {total} loaded
							</p>
						{/if}
						{#if loadMoreError}
							<p role="alert" class="text-sm text-error">
								Couldn't load more held files - try again.
							</p>
						{/if}
						<Button
							variant="outline"
							size="sm"
							class="max-sm:min-h-11"
							loading={loadingMore}
							loadingLabel="Loading..."
							onclick={onloadmore}
						>
							Load more held files
						</Button>
					</div>
				{/if}
			{/if}
		{/if}
	{/if}
</section>

<ConfirmDialog
	bind:open={
		() => confirming !== null,
		(open) => {
			if (!open) confirming = null;
		}
	}
	paper
	title={confirming === 'import'
		? `Import ${files(importFiles.length)}?`
		: `Discard ${files(pickedFiles.length)}?`}
	icon={confirming === 'import' ? Check : Trash2}
	confirmLabel={confirming === 'import' ? 'Import' : 'Discard'}
	canConfirm={confirming === 'discard' || importFiles.length > 0}
	tone={confirming === 'import' ? 'warning' : 'danger'}
	onconfirm={() => confirming && start(confirming)}
	oncancel={() => (confirming = null)}
	onclose={() => (confirming = null)}
>
	{#each confirming === 'import' ? importLines : discardLines as line, i (i)}
		<p class={i === 0 ? '' : 'mt-2'}>{line}</p>
	{/each}
</ConfirmDialog>
