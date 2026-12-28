<!--
	Sticky paper diff slip for the >= 1280px Library Management preview split
	workbench. Displays the active album's exact old -> new folder path, tag
	mutation summary pills, artwork/lyrics/sidecars, per-album warnings,
	clickable track rows opening PreviewTrackDrawer, and Needs-a-check inline
	actions. Styled inside PaperPanel + flat ReceiptStrip using paper-safe
	tokens so contrast holds across Dark, Light, and Midnight.
-->
<script lang="ts">
	import { ArrowRight, ChevronRight, TriangleAlert } from 'lucide-svelte';

	import type {
		AlbumBucket,
		LibraryManagementPlanAlbum,
		LibraryManagementPlanItem,
		ReplanAction
	} from '$lib/features/library-management/queries/types';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import ReceiptStrip, { type ReceiptCell } from '$lib/ui/ReceiptStrip.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import {
		isTagLayoutOnlyChange,
		managementPlanTitle,
		TAG_LAYOUT_ONLY_NOTE
	} from './LibraryManagementDisplay';
	import {
		albumBlockerInfo,
		albumDiffSummary,
		albumFormats,
		albumTagMutationSummary,
		basenameOf,
		itemArtworkSummary,
		itemTagPills
	} from './previewRowHelpers';

	interface Props {
		album: LibraryManagementPlanAlbum | null;
		bucket: AlbumBucket;
		checked?: boolean;
		settledRun?: boolean;
		replanning?: boolean;
		hiddenWarnings?: string[];
		pinnedMaxHeight?: string;
		onselecttrack: (item: LibraryManagementPlanItem) => void;
		onresolveedition?: (album: LibraryManagementPlanAlbum) => void;
		onreplan?: (album: LibraryManagementPlanAlbum, action: ReplanAction) => Promise<void> | void;
	}

	let {
		album,
		bucket,
		checked = true,
		settledRun = false,
		replanning = false,
		hiddenWarnings = [],
		pinnedMaxHeight = '',
		onselecttrack,
		onresolveedition,
		onreplan
	}: Props = $props();

	let expandedAlbumKey = $state<string | null>(null);

	const summary = $derived(album ? albumDiffSummary(album, hiddenWarnings) : null);
	const formats = $derived(album ? albumFormats(album) : '');
	const tagSummary = $derived(album ? albumTagMutationSummary(album) : []);
	const blocker = $derived(album ? albumBlockerInfo(album) : null);
	const firstItem = $derived(album?.items[0] ?? null);

	const albumExpandKey = $derived(
		album ? `${bucket}:${album.local_album_id ?? ''}:${album.bundle_ordinal}` : null
	);
	const showAllTracks = $derived(albumExpandKey !== null && expandedAlbumKey === albumExpandKey);
	const visibleItems = $derived(
		album ? (showAllTracks ? album.items : album.items.slice(0, 8)) : []
	);

	const receiptCells = $derived.by((): ReceiptCell[] => {
		if (!album || !summary) return [];
		const pathCount =
			summary.renames > 0 ? summary.renames : summary.folderChanged ? album.items.length : 0;
		return [
			{
				figure: String(album.items.length),
				label: album.items.length === 1 ? 'Track' : 'Tracks'
			},
			{
				figure: String(pathCount),
				label: pathCount === 1 ? 'Path move' : 'Path moves'
			},
			{
				figure: String(summary.tagMutations),
				label: summary.tagMutations === 1 ? 'Tag edit' : 'Tag edits'
			}
		];
	});

	const pathSource = $derived(
		summary?.folderChanged
			? summary.sourceFolder || '/'
			: summary?.sourceFolder || firstItem?.source_relative_path || ''
	);
	const pathDest = $derived(
		summary?.folderChanged
			? summary.destFolder
			: summary?.destFolder || firstItem?.destination_relative_path || ''
	);
	const pathDiffers = $derived(
		Boolean(
			summary?.folderChanged ||
			(firstItem?.source_relative_path &&
				firstItem?.destination_relative_path &&
				!summary?.sourceFolder &&
				firstItem.source_relative_path !== firstItem.destination_relative_path)
		)
	);

	const artworkLines = $derived.by((): string[] => {
		if (!summary) return [];
		const lines: string[] = [];
		if (summary.replacesCover) lines.push('Replaces existing folder cover image');
		else if (summary.hasExternalArt) lines.push('Saves folder cover image beside tracks');
		if (summary.embeddedArtCount > 0) {
			lines.push(
				`Embeds cover art in ${summary.embeddedArtCount} ${summary.embeddedArtCount === 1 ? 'track' : 'tracks'}`
			);
		}
		return lines;
	});

	const shortcutHint = $derived(
		bucket === 'ready' && !settledRun
			? 'j / k navigate · Space include or skip · Enter inspect track'
			: 'j / k navigate · Enter inspect track'
	);
</script>

<PaperPanel scrollBody class={pinnedMaxHeight}>
	{#snippet head()}
		{#if album && summary}
			<div class="space-y-2.5 px-3.5 py-3">
				<div class="flex items-start gap-3">
					<div class="size-12 shrink-0 overflow-hidden rounded-field border border-paper-border">
						<AlbumImage
							albumId={album.local_album_id ?? undefined}
							available={album.has_cover}
							alt={album.title}
							size="full"
							requestSize={250}
							rounded="none"
							className="h-full w-full"
						/>
					</div>
					<div class="min-w-0 flex-1">
						<div class="flex flex-wrap items-center gap-1.5">
							<span class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
								Diff slip
							</span>
							{#if bucket === 'ready' && !settledRun}
								<StatusChip size="xs" tone={checked ? 'success' : 'neutral'}>
									{checked ? 'Included' : 'Skipped'}
								</StatusChip>
							{:else if bucket === 'needs_call'}
								<StatusChip size="xs" tone="warning">Needs a check</StatusChip>
							{:else if bucket === 'organized'}
								<StatusChip size="xs" tone="neutral">No changes</StatusChip>
							{/if}
						</div>
						<h3 class="mt-0.5 text-base font-semibold break-words text-paper-content">
							{album.title}
						</h3>
						<p class="truncate text-xs text-muted">
							{[album.album_artist_name, album.year ? String(album.year) : null, formats || null]
								.filter(Boolean)
								.join(' · ')}
						</p>
					</div>
				</div>

				<div class="border-t border-paper-border pt-1.5">
					<ReceiptStrip flat label="Album change summary" cells={receiptCells} />
				</div>
			</div>
		{:else}
			<div class="px-3.5 py-3">
				<p class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">Diff slip</p>
				<h3 class="mt-0.5 text-base font-semibold text-paper-content">No album selected</h3>
			</div>
		{/if}
	{/snippet}

	<div class="space-y-4 px-3.5 py-3 text-xs" tabindex="-1" data-diff-slip-body>
		{#if !album || !summary}
			<p class="py-6 text-center text-sm text-muted">
				{#if bucket === 'organized'}
					No unchanged albums are listed in this view.
				{:else}
					Select an album on the left to inspect its folder path, tag changes, artwork, and tracks.
				{/if}
			</p>
		{:else}
			{#if bucket === 'needs_call' && (blocker?.message || (album.local_album_id && onreplan))}
				<section
					class="space-y-2 rounded-field border border-paper-border bg-warning/10 p-3"
					aria-label="Album blocker"
				>
					{#if blocker?.message}
						<div class="flex items-start gap-2">
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-paper-warning" aria-hidden="true" />
							<div class="min-w-0 space-y-1">
								<p class="font-medium break-words text-paper-warning [overflow-wrap:anywhere]">
									{blocker.message}
								</p>
								{#if blocker.actionHint}
									<p class="break-words text-paper-content [overflow-wrap:anywhere]">
										{blocker.actionHint}
									</p>
								{/if}
							</div>
						</div>
					{/if}

					{#if album.local_album_id && onreplan}
						<div class="flex flex-wrap items-center gap-1.5 pt-1">
							{#if blocker?.kind === 'edition'}
								{#if onresolveedition}
									<Button
										variant="primary"
										size="xs"
										disabled={replanning}
										onclick={() => onresolveedition(album)}
									>
										Resolve edition
									</Button>
								{/if}
								<AsyncButton
									variant="paper"
									size="xs"
									pending={replanning}
									onclick={() => onreplan(album, { kind: 'use_local_tags' })}
								>
									Keep my tags, just file it
								</AsyncButton>
							{:else if blocker?.kind === 'external_edit'}
								<AsyncButton
									variant="paper"
									size="xs"
									pending={replanning}
									onclick={() => onreplan(album, { kind: 'override_external_edit' })}
								>
									Manage again
								</AsyncButton>
							{:else if blocker?.kind === 'tags'}
								<AsyncButton
									variant="paper"
									size="xs"
									pending={replanning}
									onclick={() => onreplan(album, { kind: 'normalize_tags' })}
								>
									Fix tags &amp; retry
								</AsyncButton>
							{:else if blocker?.kind === 'collision'}
								<AsyncButton
									variant="paper"
									size="xs"
									pending={replanning}
									onclick={() =>
										onreplan(album, {
											kind: 'collision_resolution',
											action: 'keep_existing'
										})}
								>
									Keep both
								</AsyncButton>
								<AsyncButton
									variant="paper"
									size="xs"
									pending={replanning}
									onclick={() =>
										onreplan(album, {
											kind: 'collision_resolution',
											action: 'recycle_existing_keep_incoming'
										})}
								>
									Replace existing
								</AsyncButton>
							{:else if blocker?.kind !== 'folder_case' && onresolveedition}
								<Button
									variant="paper"
									size="xs"
									disabled={replanning}
									onclick={() => onresolveedition(album)}
								>
									Resolve edition
								</Button>
							{/if}
							<AsyncButton
								variant="ghost"
								size="xs"
								pending={replanning}
								onclick={() => onreplan(album, { kind: 'skip_album' })}
							>
								Skip
							</AsyncButton>
						</div>
					{/if}
				</section>
			{/if}

			{#if summary.warnings.length > 0}
				<section
					class="space-y-1.5 rounded-field border border-paper-border bg-warning/10 p-2.5"
					aria-label="Album warnings"
				>
					<p class="flex items-center gap-1.5 font-mono font-semibold text-paper-warning uppercase">
						<TriangleAlert class="size-3.5 shrink-0" aria-hidden="true" />
						Album warnings
					</p>
					<ul class="list-disc space-y-1 pl-4 text-paper-content">
						{#each summary.warnings as warning (warning)}
							<li class="break-words">{warning}</li>
						{/each}
					</ul>
				</section>
			{/if}

			<section class="space-y-1.5">
				<h4 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
					Folder path
				</h4>
				<div
					class="space-y-1 rounded-field border border-paper-border p-2.5 font-mono tabular-nums"
				>
					{#if pathSource || pathDest}
						{#if pathDiffers}
							<p class="break-words text-muted [overflow-wrap:anywhere]">
								<span class="mr-1.5 font-semibold uppercase">Was</span>{pathSource || '/'}
							</p>
							<p
								class="flex items-start gap-1.5 break-words font-semibold text-paper-content [overflow-wrap:anywhere]"
							>
								<ArrowRight class="mt-0.5 size-3.5 shrink-0 text-muted" aria-hidden="true" />
								<span>{pathDest}</span>
							</p>
						{:else}
							<p class="break-words text-paper-content [overflow-wrap:anywhere]">
								{pathSource}
							</p>
							<p class="font-sans text-xs text-muted">Folder unchanged</p>
						{/if}
					{:else}
						<p class="font-sans text-xs text-muted">No folder path changes.</p>
					{/if}
				</div>
			</section>

			<section class="space-y-1.5">
				<h4 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
					Tag changes
				</h4>
				{#if tagSummary.length > 0}
					<div class="flex flex-wrap gap-1.5">
						{#each tagSummary as pill (`${pill.kind}:${pill.name}`)}
							<span
								class="inline-flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-xs tabular-nums {pill.kind ===
								'clear'
									? 'border-paper-border bg-warning/10 text-paper-warning'
									: pill.kind === 'add'
										? 'border-paper-border bg-success/10 text-success'
										: 'border-paper-border bg-info/10 text-info'}"
							>
								<span>
									{pill.kind === 'clear' ? '-' : pill.kind === 'add' ? '+' : '~'}{pill.label}
								</span>
								{#if pill.trackCount > 1}
									<span class="text-muted">x{pill.trackCount}</span>
								{/if}
							</span>
						{/each}
					</div>
				{:else if summary.tagLayouts > 0}
					<p class="text-muted">{TAG_LAYOUT_ONLY_NOTE}</p>
				{:else}
					<p class="text-muted">No tag changes planned.</p>
				{/if}
			</section>

			{#if artworkLines.length > 0 || summary.lyricsFiles > 0 || summary.sidecarMoves.length > 0}
				<section class="space-y-2 border-t border-paper-border pt-3">
					<h4 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
						Artwork, lyrics &amp; sidecars
					</h4>
					<div class="space-y-1.5 text-paper-content">
						{#each artworkLines as line (line)}
							<p
								class={summary.replacesCover && line.startsWith('Replaces')
									? 'font-medium text-paper-warning'
									: ''}
							>
								{line}
							</p>
						{/each}
						{#if summary.lyricsFiles > 0}
							<p>
								Lyrics files: <span class="font-mono tabular-nums">{summary.lyricsFiles}</span>
								{#if summary.generatedLyricsPaths[0]}
									<span class="block break-words font-mono text-muted [overflow-wrap:anywhere]">
										{summary.generatedLyricsPaths[0]}
									</span>
								{/if}
							</p>
						{/if}
						{#if summary.sidecarMoves.length > 0}
							<div class="space-y-1">
								<p class="text-muted">
									Sidecars (<span class="font-mono tabular-nums">
										{summary.sidecarMoves.length}
									</span>)
								</p>
								<ul class="space-y-1 font-mono text-xs tabular-nums">
									{#each summary.sidecarMoves as sidecar (`${sidecar.source}->${sidecar.destination ?? ''}`)}
										<li class="break-words [overflow-wrap:anywhere]">
											<span class="text-muted">{sidecar.source}</span>
											{#if sidecar.destination}
												<ArrowRight class="mx-1 inline size-3 text-muted" aria-hidden="true" />
												<span class="text-paper-content">{sidecar.destination}</span>
											{/if}
										</li>
									{/each}
								</ul>
							</div>
						{/if}
					</div>
				</section>
			{/if}

			{#if !summary.hasAnyFileChange && bucket !== 'needs_call'}
				<p class="rounded-field border border-paper-border p-2.5 text-muted">
					No file, tag, or artwork changes planned for this album.
				</p>
			{/if}

			<section class="space-y-1.5 border-t border-paper-border pt-3">
				<div class="flex items-center justify-between gap-2">
					<h4 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
						Tracks (<span class="tabular-nums">{album.items.length}</span>)
					</h4>
					<span class="text-muted">Select to inspect</span>
				</div>
				<div
					class="divide-y divide-paper-border overflow-hidden rounded-field border border-paper-border"
				>
					{#each visibleItems as item (item.ordinal)}
						{@const srcName = basenameOf(item.source_relative_path) || managementPlanTitle(item)}
						{@const dstName = basenameOf(item.destination_relative_path)}
						{@const renamed = Boolean(dstName && dstName !== srcName)}
						{@const pills = itemTagPills(item, 3)}
						{@const artLabel = itemArtworkSummary(item, album.has_cover).label}
						<button
							type="button"
							class="flex w-full items-center justify-between gap-2 px-2.5 py-2 text-left transition-colors hover:bg-base-300/60 focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-focus"
							aria-label="Inspect file changes for {srcName}"
							onclick={() => onselecttrack(item)}
						>
							<div class="min-w-0 flex-1 space-y-0.5">
								<p class="truncate font-mono text-xs text-paper-content">
									{srcName}
								</p>
								{#if renamed}
									<p class="flex items-center gap-1 truncate font-mono text-xs text-muted">
										<ArrowRight class="size-3 shrink-0" aria-hidden="true" />
										<span class="truncate text-paper-content">{dstName}</span>
									</p>
								{/if}
								<div class="flex flex-wrap items-center gap-1.5 text-xs text-muted">
									{#if pills.length > 0}
										<span class="font-mono tabular-nums">
											{pills
												.map(
													(p) =>
														`${p.kind === 'clear' ? '-' : p.kind === 'add' ? '+' : '~'}${p.label}`
												)
												.join(' ')}
										</span>
									{:else if isTagLayoutOnlyChange(item)}
										<span class="font-mono">Layout</span>
									{/if}
									{#if artLabel !== '-' && artLabel !== 'Keep existing'}
										<span class="font-mono">{artLabel}</span>
									{/if}
								</div>
							</div>
							<ChevronRight class="size-3.5 shrink-0 text-muted" aria-hidden="true" />
						</button>
					{/each}
				</div>
				{#if album.items.length > 8}
					<Button
						variant="ghost"
						size="xs"
						onclick={() => (expandedAlbumKey = showAllTracks ? null : albumExpandKey)}
					>
						{showAllTracks ? 'Show fewer tracks' : `Show all ${album.items.length} tracks`}
					</Button>
				{/if}
			</section>
		{/if}
	</div>

	{#snippet foot()}
		<p class="px-3.5 py-2 text-center font-mono text-xs text-muted">
			{shortcutHint}
		</p>
	{/snippet}
</PaperPanel>
