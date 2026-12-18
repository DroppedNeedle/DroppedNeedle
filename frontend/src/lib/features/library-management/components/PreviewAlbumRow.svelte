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
	import {
		albumWarnings,
		isRecord,
		isTagLayoutOnlyChange,
		managementAudioFormat,
		managementPlanTitle,
		managementReasonLabel,
		managementSidecars
	} from './LibraryManagementDisplay';

	interface Props {
		album: LibraryManagementPlanAlbum;
		bucket: AlbumBucket;
		checked?: boolean;
		expanded?: boolean;
		replanning?: boolean;
		/** Warnings the list already says once above every album, left out here. */
		hiddenWarnings?: string[];
		ontogglecheck?: () => void;
		ontoggleexpand: () => void;
		onselecttrack: (item: LibraryManagementPlanItem) => void;
		onresolveedition?: (album: LibraryManagementPlanAlbum) => void;
		onreplan?: (album: LibraryManagementPlanAlbum, action: ReplanAction) => Promise<void> | void;
	}

	let {
		album,
		bucket,
		checked = true,
		expanded = false,
		replanning = false,
		hiddenWarnings = [],
		ontogglecheck,
		ontoggleexpand,
		onselecttrack,
		onresolveedition,
		onreplan
	}: Props = $props();

	let showAllTracks = $state(false);

	$effect(() => {
		if (!expanded) showAllTracks = false;
	});

	function folderOf(path: string | null | undefined): string {
		if (!path) return '';
		const idx = path.lastIndexOf('/');
		return idx >= 0 ? path.slice(0, idx + 1) : '';
	}

	function basenameOf(path: string | null | undefined): string {
		if (!path) return '';
		const idx = path.lastIndexOf('/');
		return idx >= 0 ? path.slice(idx + 1) : path;
	}

	const firstItem = $derived(album.items[0] ?? null);
	const sourceFolder = $derived(folderOf(firstItem?.source_relative_path));
	const destFolder = $derived(folderOf(firstItem?.destination_relative_path));
	const folderChanged = $derived(Boolean(destFolder && destFolder !== sourceFolder));

	const formats = $derived.by(() => {
		const list: string[] = [];
		for (const item of album.items) {
			const fmt = managementAudioFormat(item)?.toUpperCase();
			if (fmt && !list.includes(fmt)) list.push(fmt);
		}
		return list.join('/');
	});

	function itemArtworkSummary(item: LibraryManagementPlanItem): {
		hasEmbed: boolean;
		hasExternal: boolean;
		replacesCover: boolean;
		label: string;
	} {
		const choices = item.artwork_choices ?? [];
		const hasEmbed =
			choices.some((choice) => choice.output_kind === 'embedded_art') ||
			Boolean(item.diff?.artwork_changed);
		const generated = Array.isArray(item.diff?.generated)
			? (item.diff.generated as Array<{ kind?: string }>)
			: [];
		const removedGenerated = Array.isArray(item.diff?.removed_generated)
			? (item.diff.removed_generated as Array<{ kind?: string }>)
			: [];
		const hasExternal =
			choices.some((choice) => choice.output_kind === 'external_art') ||
			generated.some((entry) => entry.kind === 'artwork');
		const replacesCover =
			removedGenerated.some((entry) => entry.kind === 'artwork') ||
			(hasExternal && album.has_cover);

		let label = album.has_cover ? 'Keep existing' : '-';
		if (replacesCover) label = hasEmbed ? 'Embed + replace' : 'Replace';
		else if (hasEmbed && hasExternal) label = 'Embed + cover';
		else if (hasEmbed) label = 'Embed';
		else if (hasExternal) label = 'Cover';

		return { hasEmbed, hasExternal, replacesCover, label };
	}

	const summaryStats = $derived.by(() => {
		let renames = 0;
		let tagMutations = 0;
		let tagLayouts = 0;
		let lyricsFiles = 0;
		let sidecarFiles = 0;
		let embeddedArtCount = 0;
		let hasExternalArt = false;
		let replacesCover = false;
		for (const item of album.items) {
			if (item.diff?.path_changed) renames += 1;
			const muts = Array.isArray(item.diff?.field_mutations) ? item.diff.field_mutations.length : 0;
			tagMutations += muts;
			if (isTagLayoutOnlyChange(item)) tagLayouts += 1;
			if (
				[item.diff?.generated, item.diff?.removed_generated]
					.flat()
					.some((file) => isRecord(file) && file.kind === 'lyrics')
			) {
				lyricsFiles += 1;
			}
			sidecarFiles += managementSidecars(item).length;
			const art = itemArtworkSummary(item);
			if (art.hasEmbed) embeddedArtCount += 1;
			if (art.hasExternal) hasExternalArt = true;
			if (art.replacesCover) replacesCover = true;
		}
		const warnings = albumWarnings(album.items).filter(
			(warning) => !hiddenWarnings.includes(warning)
		).length;
		const ops: string[] = [];
		if (folderChanged) ops.push('MOVE');
		if (renames > 0) ops.push(`RENAME ${renames}`);
		if (tagMutations > 0) ops.push(`TAGS ${tagMutations}`);
		if (tagLayouts > 0) ops.push(`TAG LAYOUT ${tagLayouts}`);
		if (embeddedArtCount > 0) ops.push(`ART ${embeddedArtCount}`);
		else if (hasExternalArt && !replacesCover) ops.push('COVER');
		if (lyricsFiles > 0) ops.push(`LYRICS ${lyricsFiles}`);
		if (sidecarFiles > 0) ops.push(`SIDECARS ${sidecarFiles}`);
		// Only an album the server filed under Organized has nothing to write. Under
		// Ready the row may be missing a change it cannot name, so it stays silent.
		return {
			ops:
				ops.join(' · ') ||
				(album.bucket === 'organized' && !replacesCover ? 'NO FILE CHANGES' : ''),
			warnings,
			replacesCover
		};
	});

	const blockedItem = $derived(
		album.items.find(
			(item) =>
				(item.eligibility === 'blocked' || item.eligibility === 'stale') &&
				item.reason_code &&
				item.reason_code !== 'BUNDLE_BLOCKED'
		) ??
			album.items.find((item) => item.eligibility === 'blocked' || item.eligibility === 'stale') ??
			album.items.find((item) =>
				Boolean(item.reason_code && item.reason_code !== 'BUNDLE_BLOCKED')
			) ??
			album.items.find((item) => Boolean(item.reason_code)) ??
			null
	);
	const blockedCode = $derived(blockedItem?.reason_code ?? null);
	const blockedMessage = $derived(
		blockedItem?.reason?.message ?? (blockedCode ? managementReasonLabel(blockedCode) : null)
	);

	const blockerKind = $derived.by(
		(): 'edition' | 'external_edit' | 'collision' | 'tags' | 'folder_case' | 'other' => {
			if (!blockedCode) return 'other';
			if (blockedCode === 'FOLDER_CASE_COLLISION') return 'folder_case';
			if (
				blockedCode === 'TAKEN_OVER' ||
				blockedCode === 'CHANGED_OUTSIDE' ||
				blockedCode === 'FILES_CHANGED_OUTSIDE' ||
				blockedCode.includes('EXTERNAL_EDIT') ||
				blockedCode.includes('TAKEOVER') ||
				blockedCode.includes('TAKEN_OVER') ||
				blockedCode.includes('CHANGED_OUTSIDE') ||
				blockedCode.includes('MODIFIED_OUTSIDE')
			) {
				return 'external_edit';
			}
			if (blockedCode.includes('COLLISION') || blockedCode.includes('OCCUPIED')) {
				return 'collision';
			}
			if (
				blockedCode.includes('TAG') ||
				blockedCode.includes('FORMAT') ||
				blockedCode.includes('MALFORMED')
			) {
				return 'tags';
			}
			if (
				blockedCode === 'TRACK_NOT_MAPPED' ||
				blockedCode.includes('IDENTITY') ||
				blockedCode.includes('EDITION') ||
				blockedCode.includes('UNCONFIRMED') ||
				blockedCode.includes('UNMATCHED') ||
				blockedCode.includes('RELEASE') ||
				blockedCode.includes('TRACK_MAP') ||
				blockedCode.includes('NOT_MAPPED')
			) {
				return 'edition';
			}
			return 'other';
		}
	);

	const visibleItems = $derived(showAllTracks ? album.items : album.items.slice(0, 4));

	function tagPills(
		item: LibraryManagementPlanItem
	): Array<{ label: string; kind: 'clear' | 'add' | 'set' }> {
		const raw = item.diff?.field_mutations;
		if (!Array.isArray(raw)) return [];
		return raw.slice(0, 4).map((entry) => {
			const rec = entry as { name?: string; operation?: string; before?: unknown };
			const rawName = String(rec.name ?? 'tag').replaceAll('_', ' ');
			const label = rawName.charAt(0).toUpperCase() + rawName.slice(1);
			const op = String(rec.operation ?? 'set');
			const kind =
				op === 'clear' || op === 'remove'
					? 'clear'
					: op === 'add' || rec.before === null || rec.before === undefined
						? 'add'
						: 'set';
			return { label, kind };
		});
	}
</script>

<div class="border-b border-line last:border-b-0">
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
			{#if bucket === 'needs_call' && blockedMessage}
				<p class="text-xs font-medium break-words text-warning [overflow-wrap:anywhere]">
					{blockedMessage}
				</p>
			{:else if sourceFolder || destFolder}
				<p class="truncate font-mono text-xs">
					<span class="text-muted">{sourceFolder || '/'}</span>
					{#if folderChanged}
						<ArrowRight class="mx-1 inline size-3 text-muted" aria-hidden="true" />
						<strong class="font-semibold text-title">{destFolder}</strong>
					{/if}
				</p>
			{/if}

			<div class="flex flex-wrap items-center gap-2">
				{#if bucket !== 'needs_call' && summaryStats.ops}
					<span class="font-mono text-[0.7rem] tracking-wide text-muted">
						{summaryStats.ops}
					</span>
				{/if}
				{#if summaryStats.replacesCover}
					<StatusChip size="xs" tone="warning">
						<TriangleAlert class="size-3" aria-hidden="true" />
						Replaces cover
					</StatusChip>
				{/if}
				{#if summaryStats.warnings > 0}
					<StatusChip size="xs" tone="warning">
						<TriangleAlert class="size-3" aria-hidden="true" />
						{summaryStats.warnings}
						{summaryStats.warnings === 1 ? 'warning' : 'warnings'}
					</StatusChip>
				{/if}
			</div>

			{#if bucket === 'needs_call' && album.local_album_id && onreplan}
				<div class="flex flex-wrap items-center gap-1.5 pt-1">
					{#if blockerKind === 'edition'}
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
					{:else if blockerKind === 'external_edit'}
						<AsyncButton
							variant="outline"
							size="xs"
							pending={replanning}
							onclick={() => onreplan(album, { kind: 'override_external_edit' })}
						>
							Manage again
						</AsyncButton>
					{:else if blockerKind === 'tags'}
						<AsyncButton
							variant="outline"
							size="xs"
							pending={replanning}
							onclick={() => onreplan(album, { kind: 'normalize_tags' })}
						>
							Fix tags &amp; retry
						</AsyncButton>
					{:else if blockerKind === 'collision'}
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
					{:else if blockerKind !== 'folder_case' && onresolveedition}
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
			class="grid size-8 shrink-0 place-items-center rounded-md border border-line text-muted transition-colors hover:border-base-content/25 hover:text-title focus-visible:outline-2 focus-visible:outline-focus"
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
		<div class="border-t border-line bg-base-200/30 px-4 py-3">
			<div class="overflow-x-auto rounded-box border border-line bg-base-100">
				<table class="w-full text-left text-xs" aria-label="{album.title} file changes">
					<thead class="border-b border-line font-mono text-[0.68rem] text-muted uppercase">
						<tr>
							<th class="px-3 py-2">Was</th>
							<th class="px-3 py-2">Now</th>
							<th class="px-3 py-2">Tags</th>
							<th class="px-3 py-2">Art</th>
						</tr>
					</thead>
					<tbody class="divide-y divide-base-content/5">
						{#each visibleItems as item (item.ordinal)}
							{@const pills = tagPills(item)}
							{@const art = itemArtworkSummary(item)}
							{@const trackLabel =
								basenameOf(item.source_relative_path) || managementPlanTitle(item)}
							<tr
								class="cursor-pointer transition-colors hover:bg-base-200/50 focus-visible:outline-2 focus-visible:outline-focus"
								role="button"
								tabindex="0"
								aria-label="Inspect file changes for {trackLabel}"
								onclick={() => onselecttrack(item)}
								onkeydown={(event) => {
									if (event.key === 'Enter' || event.key === ' ') {
										event.preventDefault();
										onselecttrack(item);
									}
								}}
							>
								<td class="max-w-[14rem] truncate px-3 py-2 font-mono text-muted">
									{trackLabel}
								</td>
								<td class="max-w-[14rem] truncate px-3 py-2 font-mono text-title">
									{basenameOf(item.destination_relative_path) ||
										basenameOf(item.source_relative_path) ||
										'Unchanged'}
								</td>
								<td class="px-3 py-2">
									{#if pills.length > 0}
										<div class="flex flex-wrap gap-1">
											{#each pills as pill, idx (`${pill.label}-${idx}`)}
												<span
													class="rounded border px-1.5 py-0.5 font-mono text-[0.65rem] {pill.kind ===
													'clear'
														? 'border-warning/35 bg-warning/10 text-warning'
														: pill.kind === 'add'
															? 'border-success/35 bg-success/10 text-success'
															: 'border-info/35 bg-info/10 text-info'}"
												>
													{pill.kind === 'clear'
														? '-'
														: pill.kind === 'add'
															? '+'
															: '~'}{pill.label}
												</span>
											{/each}
										</div>
									{:else}
										<span class="text-muted">{isTagLayoutOnlyChange(item) ? 'Layout' : '-'}</span>
									{/if}
								</td>
								<td class="whitespace-nowrap px-3 py-2 text-muted">
									{art.label}
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			<div class="mt-2 flex flex-wrap items-center justify-between gap-2 text-xs text-muted">
				<div>
					{#if album.items.length > 4}
						<button
							type="button"
							class="font-medium text-primary hover:underline"
							aria-expanded={showAllTracks}
							onclick={() => (showAllTracks = !showAllTracks)}
						>
							{showAllTracks
								? 'Show fewer tracks'
								: `Showing 4 of ${album.items.length} tracks (Show all ${album.items.length})`}
						</button>
					{:else}
						<span>{album.items.length} {album.items.length === 1 ? 'track' : 'tracks'}</span>
					{/if}
				</div>
				<span>Select a track to see every change</span>
			</div>
		</div>
	{/if}
</div>
