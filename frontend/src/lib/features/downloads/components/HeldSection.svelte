<script lang="ts">
	import { Check, RotateCcw, Trash2 } from 'lucide-svelte';
	import { SvelteMap, SvelteSet } from 'svelte/reactivity';
	import {
		createBulkHeldMutation,
		createRecheckAllHeldMutation
	} from '$lib/features/downloads/queries/HeldQueries.svelte';
	import type { HeldEntry } from '$lib/features/downloads/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';

	import HeldEntryCard from './HeldEntryCard.svelte';
	import QueueSectionHead from './QueueSectionHead.svelte';

	interface Props {
		/** Files waiting for a decision, one entry per download or upload. */
		entries: HeldEntry[];
		/** The download an entry can hunt again from, when it grabbed the wrong edition. */
		retryTaskOf?: (entry: HeldEntry) => string | null;
	}

	let { entries, retryTaskOf = () => null }: Props = $props();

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
		const counts = new SvelteMap<string, { text: string; count: number }>();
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
	function toggleShown() {
		const on = !allShownPicked;
		for (const entry of shown) {
			if (on) selected.add(entry.id);
			else selected.delete(entry.id);
		}
	}

	const bulk = createBulkHeldMutation();
	let progress = $state(0);
	let confirming = $state<'import' | 'discard' | null>(null);
	let failures = $state<{ name: string; error: string }[]>([]);
	const nameOf = (entry: HeldEntry | undefined) =>
		[entry?.artist_name, entry?.album_title].filter(Boolean).join(' - ') ||
		entry?.files[0]?.original_name ||
		'Held files';

	const replaces = $derived(
		pickedFiles.filter(
			(f) => f.actions.includes('use_this_file') || f.actions.includes('use_this_version')
		).length
	);
	const fromImportFolder = $derived(picked.some((e) => e.origin === 'import_folder'));
	const files = (n: number) => `${n} ${n === 1 ? 'file' : 'files'}`;
	const entriesText = (n: number) => `${n} ${n === 1 ? 'entry' : 'entries'}`;
	const confirmText = $derived(
		confirming === 'import'
			? `Import ${files(pickedFiles.length)} of ${entriesText(picked.length)}, as each entry's own Import, Retry or "Use this file" would.` +
					(replaces > 0
						? ` ${files(replaces)} would replace copies in your library; yours go to the recycle bin.`
						: '')
			: `Delete ${files(pickedFiles.length)} of ${entriesText(picked.length)}.` +
					(fromImportFolder
						? ' Files in the import folder are deleted for good, not sent to the recycle bin.'
						: '')
	);

	function run(action: 'import' | 'discard') {
		const entryIds = picked.map((e) => e.id);
		progress = 0;
		failures = [];
		bulk.mutate(
			{ entryIds, action, onProgress: (done) => (progress = done) },
			{
				onSuccess: (results) => {
					selected.clear();
					failures = results
						.filter((r) => r.error)
						.map((r) => ({
							name: nameOf(entries.find((e) => e.id === r.entry_id)),
							error: r.error ?? ''
						}));
				}
			}
		);
		confirming = null;
	}
</script>

<section>
	<QueueSectionHead title="To decide" aside="files kept" count={entries.length}>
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
					...reasons.map(([code, row]) => ({ value: code, label: `${row.text} (${row.count})` }))
				]}
			/>
			<Button variant="ghost" size="sm" onclick={toggleShown}>
				{allShownPicked ? 'Clear shown' : `Select all shown (${shown.length})`}
			</Button>
		</div>
	{/if}

	{#if picked.length > 0 || bulk.isPending}
		<div
			class="sticky top-2 z-10 mb-3 flex flex-wrap items-center gap-2 rounded-box border border-base-content/15 bg-base-100 p-2 shadow"
			aria-live="polite"
		>
			<span class="text-sm font-semibold">
				{bulk.isPending
					? `Working... ${progress} of ${picked.length}`
					: `${picked.length} selected`}
			</span>
			<Button
				variant="primary"
				size="sm"
				icon={Check}
				loading={bulk.isPending}
				onclick={() => (confirming = 'import')}
			>
				Import
			</Button>
			<Button
				variant="danger-outline"
				size="sm"
				icon={Trash2}
				disabled={bulk.isPending}
				onclick={() => (confirming = 'discard')}
			>
				Discard
			</Button>
			<Button variant="ghost" size="sm" disabled={bulk.isPending} onclick={() => selected.clear()}>
				Clear
			</Button>
		</div>
	{/if}

	{#if failures.length > 0}
		<div class="mb-3 rounded-box border border-warning/60 p-3 text-sm" role="status">
			<p class="font-semibold">{entriesText(failures.length)} not handled</p>
			<ul class="mt-1 space-y-0.5">
				{#each failures as failure, i (i)}
					<li><span class="font-medium">{failure.name}</span>: {failure.error}</li>
				{/each}
			</ul>
		</div>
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
</section>

<ConfirmDialog
	open={confirming !== null}
	title={confirming === 'import' ? 'Import selected?' : 'Discard selected?'}
	message={confirmText}
	confirmLabel={confirming === 'import' ? 'Import' : 'Discard'}
	tone={confirming === 'import' ? 'primary' : 'danger'}
	onconfirm={() => confirming && run(confirming)}
	oncancel={() => (confirming = null)}
	onclose={() => (confirming = null)}
/>
