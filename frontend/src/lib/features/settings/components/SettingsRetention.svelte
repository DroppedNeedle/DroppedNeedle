<!--
	How long finished requests, ignored albums and unheld songs are kept: the
	Retention row on Settings > Storage and cache. Its fields are part of the
	advanced record, whose artist image fields are on Metadata: a save sends
	only what changed here over the record read again. Enabling auto-recycling
	or shortening the grace period widens automatic file moves, so SaveBar turns
	amber and asks for confirmation on paper with live dry-run counts.
-->
<script lang="ts">
	import { Info, TriangleAlert } from 'lucide-svelte';
	import {
		createSaveAdvancedSettingsMutation,
		fetchUnheldSongsPreview,
		getAdvancedSettingsQuery,
		getUnheldSongsPreviewQuery,
		type UnheldSongsPreview
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection, readAgain } from '$lib/ui/settingsSection.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { formatBytes } from '$lib/utils/formatting';
	import type { AdvancedSettings } from './advanced-settings-types';

	const RETENTION_FIELDS: readonly (keyof AdvancedSettings)[] = [
		'request_history_retention_days',
		'ignored_releases_retention_days',
		'store_prune_interval_hours',
		'unheld_songs_auto_recycle_enabled',
		'unheld_songs_retention_days'
	];

	function validDays(value: number | undefined): number | null {
		if (typeof value !== 'number' || !Number.isInteger(value)) return null;
		return value >= 1 && value <= 3650 ? value : null;
	}

	function widensAutoRecycle(draft: AdvancedSettings, saved: AdvancedSettings): boolean {
		if (!draft.unheld_songs_auto_recycle_enabled) return false;
		if (!saved.unheld_songs_auto_recycle_enabled) return true;
		return draft.unheld_songs_retention_days < saved.unheld_songs_retention_days;
	}

	function plural(count: number, singular: string, many = `${singular}s`): string {
		return `${count} ${count === 1 ? singular : many}`;
	}

	function recycleBinSentence(days: number | null | undefined): { before: string; after: string } {
		if (days != null) {
			return {
				before: 'Recycled files stay in the ',
				after: ` for ${plural(days, 'day')} and can be put back.`
			};
		}
		return {
			before: 'Recycled files go to the ',
			after: ' and can be put back.'
		};
	}

	function wholeLibraryNote(count: number): string {
		return `${count === 1 ? '1 account uses the whole library' : `${count} accounts use the whole library`}; songs they have not removed stay protected.`;
	}

	function portal(node: HTMLElement) {
		document.body.appendChild(node);
		return {
			destroy() {
				node.remove();
			}
		};
	}

	let confirmOpen = $state(false);
	let confirmPreview = $state<UnheldSongsPreview | null>(null);
	let confirmShortening = $state(false);
	let resolveConfirm: ((proceed: boolean) => void) | null = null;

	function settleConfirm(proceed: boolean) {
		const resolve = resolveConfirm;
		resolveConfirm = null;
		resolve?.(proceed);
	}

	$effect(() => () => settleConfirm(false));

	const query = getAdvancedSettingsQuery();
	const section = createSettingsSection(query, createSaveAdvancedSettingsMutation(), {
		split: {
			owns: (field) => RETENTION_FIELDS.includes(field as keyof AdvancedSettings),
			read: () => readAgain(() => query.refetch())
		},
		blocked: (draft) => {
			if (
				draft.unheld_songs_auto_recycle_enabled &&
				validDays(draft.unheld_songs_retention_days) === null
			) {
				return {
					field: 'unheld_songs_retention_days',
					reason: 'Enter a whole number between 1 and 3650 days.'
				};
			}
			return null;
		},
		widensWrites: widensAutoRecycle,
		beforeSave: async (effectiveDraft, freshSaved) => {
			if (!effectiveDraft.unheld_songs_auto_recycle_enabled) return true;
			const days = validDays(effectiveDraft.unheld_songs_retention_days);
			if (days === null) return false;
			if (!widensAutoRecycle(effectiveDraft, freshSaved)) return true;
			let fresh: UnheldSongsPreview;
			try {
				fresh = await fetchUnheldSongsPreview(days);
			} catch {
				throw new Error(
					'Could not load the unheld songs preview. Try again before saving so you can review which files would be affected.'
				);
			}
			confirmPreview = fresh;
			confirmShortening = Boolean(
				freshSaved.unheld_songs_auto_recycle_enabled &&
				effectiveDraft.unheld_songs_retention_days < freshSaved.unheld_songs_retention_days
			);
			confirmOpen = true;
			return await new Promise<boolean>((resolve) => {
				resolveConfirm = resolve;
			});
		}
	});

	let debouncedDays = $state<number | null>(null);

	$effect(() => {
		const enabled = Boolean(section.draft?.unheld_songs_auto_recycle_enabled);
		const raw = validDays(section.draft?.unheld_songs_retention_days);
		if (!enabled || raw === null) {
			debouncedDays = null;
			return;
		}
		if (debouncedDays === null) {
			debouncedDays = raw;
			return;
		}
		if (debouncedDays === raw) return;
		const timer = setTimeout(() => {
			debouncedDays = raw;
		}, 250);
		return () => clearTimeout(timer);
	});

	const previewQuery = getUnheldSongsPreviewQuery(
		() => debouncedDays ?? 30,
		() => Boolean(section.draft?.unheld_songs_auto_recycle_enabled && debouncedDays !== null)
	);

	const preview = $derived(previewQuery.data);
	const unheldDaysError = $derived(
		section.fieldError('unheld_songs_retention_days') ??
			(section.draft?.unheld_songs_auto_recycle_enabled &&
			validDays(section.draft.unheld_songs_retention_days) === null
				? 'Must be a whole number between 1 and 3650 days.'
				: undefined)
	);
	const widening = $derived(
		Boolean(section.draft && section.saved && widensAutoRecycle(section.draft, section.saved))
	);
	const shortening = $derived(
		Boolean(
			section.draft &&
			section.saved &&
			section.saved.unheld_songs_auto_recycle_enabled &&
			section.draft.unheld_songs_auto_recycle_enabled &&
			section.draft.unheld_songs_retention_days < section.saved.unheld_songs_retention_days
		)
	);
	const recycleBinHref = $derived(withBasePath('/library/recycle-bin'));
</script>

<QueryBoundary query={section} what="the retention settings">
	{#snippet children(draft)}
		<div class="grid grid-cols-1 gap-x-6 gap-y-4 sm:grid-cols-2">
			<NumberField
				label="Request History (days)"
				help="Finished requests older than this are removed (default: 180)"
				bind:value={draft.request_history_retention_days}
				min={30}
				max={3650}
				error={section.fieldError('request_history_retention_days')}
			/>
			<NumberField
				label="Ignored Albums (days)"
				help="Ignored albums stay out of Discover this long (default: 365)"
				bind:value={draft.ignored_releases_retention_days}
				min={30}
				max={3650}
				error={section.fieldError('ignored_releases_retention_days')}
			/>
			<NumberField
				label="Clean-up Interval (hours)"
				help="How often old requests and ignored albums are cleared (default: 6)"
				bind:value={draft.store_prune_interval_hours}
				min={1}
				max={168}
				error={section.fieldError('store_prune_interval_hours')}
			/>
		</div>

		<div class="mt-4 border-t border-line pt-4">
			<p class="mb-2.5 font-mono text-xs font-semibold tracking-wider text-muted uppercase">
				Songs nobody has
			</p>
			<ToggleRow
				label="Auto-recycle songs nobody has"
				description="Moves songs everyone removed from their libraries to the recycle bin. Songs still held or requested by any account, songs nobody ever removed, or songs in playlists, active shares, Jams, watches or open requests stay."
				bind:checked={draft.unheld_songs_auto_recycle_enabled}
			/>

			{#if draft.unheld_songs_auto_recycle_enabled}
				<div class="mt-3 space-y-3">
					<div class="max-w-xs">
						<NumberField
							label="Wait before recycling (days)"
							help="Counted from when the last person removed the song (default: 30)"
							bind:value={draft.unheld_songs_retention_days}
							min={1}
							max={3650}
							error={unheldDaysError}
						/>
					</div>

					{#if validDays(draft.unheld_songs_retention_days) !== null}
						<div role="status" class="min-h-[5.5rem]">
							{#if previewQuery.isError}
								<div
									class="flex items-start gap-2.5 rounded-field border border-error bg-error/10 px-3.5 py-2.5 text-sm"
								>
									<TriangleAlert class="mt-0.5 size-4 shrink-0 text-error" aria-hidden="true" />
									<div class="min-w-0 space-y-1">
										<p class="font-medium">Could not load the unheld songs preview.</p>
										<p class="text-xs text-muted">
											Try again before saving so you can review which files would be affected.
										</p>
									</div>
								</div>
							{:else if !preview}
								<div
									class="rounded-field border border-line bg-base-100 px-3.5 py-2.5 text-sm text-muted"
								>
									Checking unheld songs...
								</div>
							{:else if widening}
								{@const bin = recycleBinSentence(preview.recycle_bin_retention_days)}
								<Card variant="note" tone="warning" padding="sm">
									<div class="flex items-start gap-2.5 text-sm">
										<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
										<div class="min-w-0 space-y-1.5">
											{#if shortening}
												<p>
													<span class="font-mono font-semibold tabular-nums">
														{plural(preview.due_now_tracks, 'song')} ({formatBytes(
															preview.due_now_bytes
														)})
													</span>
													{preview.due_now_tracks === 1 ? 'is' : 'are'} already past
													<span class="font-mono font-semibold tabular-nums">
														{plural(preview.days, 'day')}
													</span> and will move to the recycle bin on the next clean-up pass.
												</p>
											{:else if preview.unheld_tracks === 0}
												<p>
													No songs are unheld right now. Turning this on starts a
													<span class="font-mono font-semibold tabular-nums">
														{preview.days}-day
													</span> countdown whenever everyone removes a song from their library.
												</p>
											{:else}
												<p>
													Right now,
													<span class="font-mono font-semibold tabular-nums">
														{plural(preview.unheld_tracks, 'song')} ({formatBytes(
															preview.unheld_bytes
														)})
													</span>
													across
													<span class="font-mono font-semibold tabular-nums">
														{plural(preview.unheld_albums, 'album')}
													</span>
													{preview.unheld_tracks === 1 ? 'is' : 'are'} unheld. Turning this on starts
													a
													<span class="font-mono font-semibold tabular-nums">
														{preview.days}-day
													</span> countdown before they move to the recycle bin.
												</p>
											{/if}
											<p class="text-xs text-muted">
												{bin.before}<a
													href={recycleBinHref}
													class="font-medium text-primary underline underline-offset-2"
												>
													Recycle Bin
												</a>{bin.after}
											</p>
											{#if shortening}
												<p class="font-mono text-xs text-muted tabular-nums">
													{plural(preview.unheld_tracks, 'song')} ({formatBytes(
														preview.unheld_bytes
													)}) unheld total{#if preview.whole_library_users > 0}<span
															aria-hidden="true"
														>
															&nbsp;·&nbsp;
														</span>{wholeLibraryNote(preview.whole_library_users)}{/if}
												</p>
											{:else if preview.whole_library_users > 0}
												<p class="font-mono text-xs text-muted tabular-nums">
													{wholeLibraryNote(preview.whole_library_users)}
												</p>
											{/if}
										</div>
									</div>
								</Card>
							{:else}
								{@const bin = recycleBinSentence(preview.recycle_bin_retention_days)}
								<div
									class="flex items-start gap-2.5 rounded-field border border-line bg-base-100 px-3.5 py-2.5 text-sm"
								>
									<Info class="mt-0.5 size-4 shrink-0 text-primary" aria-hidden="true" />
									<div class="min-w-0 space-y-1.5">
										<p>
											Tracking
											<span class="font-mono font-semibold tabular-nums">
												{plural(preview.unheld_tracks, 'unheld song')} ({formatBytes(
													preview.unheld_bytes
												)})
											</span>
											across
											<span class="font-mono font-semibold tabular-nums">
												{plural(preview.unheld_albums, 'album')}
											</span><span aria-hidden="true">&nbsp;·&nbsp;</span><span
												class="font-mono font-semibold tabular-nums"
											>
												{preview.due_now_tracks} due
											</span> on the next clean-up pass.
										</p>
										<p class="text-xs text-muted">
											{bin.before}<a
												href={recycleBinHref}
												class="font-medium text-primary underline underline-offset-2"
											>
												Recycle Bin
											</a>{bin.after}
										</p>
										{#if preview.whole_library_users > 0}
											<p class="font-mono text-xs text-muted tabular-nums">
												{wholeLibraryNote(preview.whole_library_users)}
											</p>
										{/if}
									</div>
								</div>
							{/if}
						</div>
					{/if}
				</div>
			{/if}
		</div>

		<SaveBar {...section.bar} />
	{/snippet}
</QueryBoundary>

<div use:portal>
	<ConfirmDialog
		bind:open={confirmOpen}
		paper
		tone="warning"
		focusTitle
		icon={TriangleAlert}
		title={confirmShortening ? 'Shorten wait before recycling?' : 'Turn on auto-recycle?'}
		confirmLabel={confirmShortening ? 'Save shorter wait' : 'Turn on auto-recycle'}
		onconfirm={() => settleConfirm(true)}
		oncancel={() => settleConfirm(false)}
	>
		{#if confirmPreview}
			{@const bin = recycleBinSentence(confirmPreview.recycle_bin_retention_days)}
			<div class="space-y-3 text-sm">
				<div class="rounded-field border border-paper-border bg-warning/10 p-3">
					{#if confirmShortening}
						<span class="font-mono font-semibold tabular-nums">
							{plural(confirmPreview.due_now_tracks, 'song')} ({formatBytes(
								confirmPreview.due_now_bytes
							)})
						</span>
						{confirmPreview.due_now_tracks === 1 ? 'is' : 'are'} already past
						<span class="font-mono font-semibold tabular-nums">
							{plural(confirmPreview.days, 'day')}
						</span> and will move to the recycle bin on the next clean-up pass.
					{:else if confirmPreview.unheld_tracks === 0}
						No songs are unheld right now. Turning this on starts a
						<span class="font-mono font-semibold tabular-nums">{confirmPreview.days}-day</span>
						countdown whenever everyone removes a song from their library.
					{:else}
						<span class="font-mono font-semibold tabular-nums">
							{plural(confirmPreview.unheld_tracks, 'song')} ({formatBytes(
								confirmPreview.unheld_bytes
							)})
						</span>
						across
						<span class="font-mono font-semibold tabular-nums">
							{plural(confirmPreview.unheld_albums, 'album')}
						</span>
						{confirmPreview.unheld_tracks === 1 ? 'is' : 'are'} unheld right now and will start a
						<span class="font-mono font-semibold tabular-nums">{confirmPreview.days}-day</span>
						countdown before moving to the recycle bin.
					{/if}
				</div>
				<p>
					Songs still held or requested by any account, songs nobody ever removed, or songs in
					playlists, active shares, live Jams, active watches, or open requests stay untouched.
				</p>
				<p class="text-xs text-muted">
					{bin.before}Recycle Bin{bin.after}
				</p>
				{#if confirmPreview.whole_library_users > 0}
					<p class="font-mono text-xs text-muted tabular-nums">
						{wholeLibraryNote(confirmPreview.whole_library_users)}
					</p>
				{/if}
			</div>
		{/if}
	</ConfirmDialog>
</div>
