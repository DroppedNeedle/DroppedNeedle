<script lang="ts">
	import { ArrowRight, ChevronDown, TriangleAlert } from 'lucide-svelte';

	import type {
		AlbumBucket,
		LibraryManagementPlanAlbum,
		LibraryManagementPlanItem,
		ReplanAction
	} from '$lib/features/library-management/queries/types';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import PreviewAlbumTrackTable from './PreviewAlbumTrackTable.svelte';
	import {
		albumBlockerInfo,
		albumDiffSummary,
		albumFormats,
		itemArtworkSummary
	} from './previewRowHelpers';

	interface Props {
		album: LibraryManagementPlanAlbum;
		bucket: AlbumBucket;
		checked?: boolean;
		expanded?: boolean;
		/** Compact selectable mode paired with the >= 1280px sticky PreviewDiffSlip. */
		splitMode?: boolean;
		/** True when this album is active in the split diff slip. */
		active?: boolean;
		replanning?: boolean;
		/** Warnings the list already says once above every album, left out here. */
		hiddenWarnings?: string[];
		ontogglecheck?: () => void;
		ontoggleexpand: () => void;
		onactivate?: () => void;
		onselecttrack: (item: LibraryManagementPlanItem) => void;
		onresolveedition?: (album: LibraryManagementPlanAlbum) => void;
		onreplan?: (album: LibraryManagementPlanAlbum, action: ReplanAction) => Promise<void> | void;
	}

	let {
		album,
		bucket,
		checked = true,
		expanded = false,
		splitMode = false,
		active = false,
		replanning = false,
		hiddenWarnings = [],
		ontogglecheck,
		ontoggleexpand,
		onactivate,
		onselecttrack,
		onresolveedition,
		onreplan
	}: Props = $props();

	const formats = $derived(albumFormats(album));
	const summary = $derived(albumDiffSummary(album, hiddenWarnings));
	const blocker = $derived(albumBlockerInfo(album));
</script>

<div class="border-b border-line last:border-b-0" data-album-ordinal={album.bundle_ordinal}>
	{#if splitMode}
		<div
			class="mx-1.5 my-1 flex items-center gap-3 rounded-field border px-3 py-2.5 transition-colors {active
				? 'border-action-edge bg-selected'
				: 'border-transparent hover:border-edge hover:bg-base-200/40'}"
		>
			{#if bucket === 'ready' && ontogglecheck}
				<input
					type="checkbox"
					class="checkbox checkbox-sm shrink-0"
					{checked}
					aria-label="Select {album.title}"
					onchange={ontogglecheck}
				/>
			{/if}

			<button
				type="button"
				class="flex min-w-0 flex-1 items-center gap-3 text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus"
				aria-current={active ? 'true' : undefined}
				data-preview-row-trigger
				onclick={() => onactivate?.()}
			>
				<div class="size-9 shrink-0 overflow-hidden rounded-md">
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
					<p class="truncate text-sm font-medium text-title">{album.title}</p>
					<p class="truncate text-xs text-muted">
						{[
							album.album_artist_name,
							`${album.items.length} ${album.items.length === 1 ? 'track' : 'tracks'}`,
							formats || null
						]
							.filter(Boolean)
							.join(' · ')}
					</p>
				</div>

				<div class="flex min-w-0 max-w-[16rem] shrink-0 flex-col items-end gap-1 text-right">
					{#if bucket === 'needs_call' && blocker.message}
						<span class="max-w-full truncate text-xs font-medium text-warning">
							{blocker.message}
						</span>
					{:else if summary.ops}
						<span class="max-w-full truncate font-mono text-[0.7rem] tracking-wide text-muted">
							{summary.ops}
						</span>
					{/if}
					{#if summary.replacesCover || summary.warnings.length > 0}
						<div class="flex flex-wrap justify-end gap-1">
							{#if summary.replacesCover}
								<StatusChip size="xs" tone="warning">
									<TriangleAlert class="size-3" aria-hidden="true" />
									Replaces cover
								</StatusChip>
							{/if}
							{#if summary.warnings.length > 0}
								<StatusChip size="xs" tone="warning">
									<TriangleAlert class="size-3" aria-hidden="true" />
									{summary.warnings.length}
									{summary.warnings.length === 1 ? 'warning' : 'warnings'}
								</StatusChip>
							{/if}
						</div>
					{/if}
				</div>
			</button>
		</div>
	{:else}
		<div
			class="flex flex-wrap items-center gap-3 px-4 py-3 transition-colors {expanded
				? 'bg-base-200/45'
				: 'hover:bg-base-200/25'}"
		>
			{#if bucket === 'ready' && ontogglecheck}
				<input
					type="checkbox"
					class="checkbox checkbox-sm shrink-0"
					{checked}
					aria-label="Select {album.title}"
					onchange={ontogglecheck}
				/>
			{/if}

			<div class="size-10 shrink-0 overflow-hidden rounded-md">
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

			<div class="min-w-0 flex-1 sm:max-w-[16rem]">
				<p class="truncate font-medium text-title">{album.title}</p>
				<p class="truncate text-xs text-muted">
					{[
						album.album_artist_name,
						`${album.items.length} ${album.items.length === 1 ? 'track' : 'tracks'}`,
						formats || null
					]
						.filter(Boolean)
						.join(' · ')}
				</p>
			</div>

			<div class="min-w-0 flex-1 space-y-1">
				{#if bucket === 'needs_call' && blocker.message}
					<p class="text-xs font-medium break-words text-warning [overflow-wrap:anywhere]">
						{blocker.message}
					</p>
				{:else if summary.sourceFolder || summary.destFolder}
					<p class="truncate font-mono text-xs">
						<span class="text-muted">{summary.sourceFolder || '/'}</span>
						{#if summary.folderChanged}
							<ArrowRight class="mx-1 inline size-3 text-muted" aria-hidden="true" />
							<strong class="font-semibold text-title">{summary.destFolder}</strong>
						{/if}
					</p>
				{/if}

				<div class="flex flex-wrap items-center gap-2">
					{#if bucket !== 'needs_call' && summary.ops}
						<span class="font-mono text-[0.7rem] tracking-wide text-muted">
							{summary.ops}
						</span>
					{/if}
					{#if summary.replacesCover}
						<StatusChip size="xs" tone="warning">
							<TriangleAlert class="size-3" aria-hidden="true" />
							Replaces cover
						</StatusChip>
					{/if}
					{#if summary.warnings.length > 0}
						<StatusChip size="xs" tone="warning">
							<TriangleAlert class="size-3" aria-hidden="true" />
							{summary.warnings.length}
							{summary.warnings.length === 1 ? 'warning' : 'warnings'}
						</StatusChip>
					{/if}
				</div>

				{#if bucket === 'needs_call' && album.local_album_id && onreplan}
					<div class="flex flex-wrap items-center gap-1.5 pt-1">
						{#if blocker.kind === 'edition'}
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
								variant="outline"
								size="xs"
								pending={replanning}
								onclick={() => onreplan(album, { kind: 'use_local_tags' })}
							>
								Keep my tags, just file it
							</AsyncButton>
						{:else if blocker.kind === 'external_edit'}
							<AsyncButton
								variant="outline"
								size="xs"
								pending={replanning}
								onclick={() => onreplan(album, { kind: 'override_external_edit' })}
							>
								Manage again
							</AsyncButton>
						{:else if blocker.kind === 'tags'}
							<AsyncButton
								variant="outline"
								size="xs"
								pending={replanning}
								onclick={() => onreplan(album, { kind: 'normalize_tags' })}
							>
								Fix tags &amp; retry
							</AsyncButton>
						{:else if blocker.kind === 'collision'}
							<AsyncButton
								variant="outline"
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
								variant="outline"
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
						{:else if blocker.kind !== 'folder_case' && onresolveedition}
							<Button
								variant="outline"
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
			</div>

			<button
				type="button"
				class="grid size-8 shrink-0 place-items-center rounded-md border border-line text-muted transition-colors hover:border-edge hover:text-title focus-visible:outline-2 focus-visible:outline-focus"
				aria-expanded={expanded}
				aria-label="Toggle {album.title} tracks"
				onclick={ontoggleexpand}
			>
				<ChevronDown
					class="size-4 transition-transform {expanded ? 'rotate-180' : ''}"
					aria-hidden="true"
				/>
			</button>
		</div>

		{#if expanded}
			<PreviewAlbumTrackTable
				albumTitle={album.title}
				items={album.items}
				artworkLabel={(item) => itemArtworkSummary(item, album.has_cover).label}
				{onselecttrack}
			/>
		{/if}
	{/if}
</div>
