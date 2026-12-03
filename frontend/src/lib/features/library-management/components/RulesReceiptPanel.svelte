<!--
	Sticky live 9-aspect receipt preview on paper stock: shows what the current
	draft profile would change on a real album from the user's library (or the
	server's synthetic example when the library has none). Debounced and purely
	read-only: nothing is written from this panel. When the receipt for a
	changed rule arrives, the rows that rule reads tint for a moment (still
	under reduced motion) and a screen reader hears that it updated.
	`highlightGroup` outlines the group a pointer or focus is on beside it.
-->
<script lang="ts">
	import { Search, Shuffle, TriangleAlert } from 'lucide-svelte';

	import {
		getLocalAlbumsV3Query,
		type AlbumCardV3
	} from '$lib/features/library/queries/LocalV3Queries.svelte';
	import { getLibraryManagementSampleReceiptQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		LibraryManagementProfile,
		ManagementSampleReceiptResponse,
		ManagementScriptSettings,
		SamplePreviewRequest
	} from '$lib/features/library-management/queries/types';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';
	import Input from '$lib/ui/Input.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { profileAcoustIdEnabled, profileTagWriteMode } from './managementSettingsDraft.svelte';

	type ReceiptGroup = 'paths' | 'inside' | 'artwork';

	interface Props {
		profile: LibraryManagementProfile;
		namingScripts: ManagementScriptSettings[];
		taggingScripts: ManagementScriptSettings[];
		selectedAlbumId?: string | null;
		receipt?: ManagementSampleReceiptResponse | null;
		sticky?: boolean;
		/** The height cap while pinned, set beside the pinned offset. */
		pinnedMaxHeight?: string;
		hideEyebrow?: boolean;
		/** The rule group being pointed at or focused beside the receipt. */
		highlightGroup?: ReceiptGroup | null;
	}

	let {
		profile,
		namingScripts,
		taggingScripts,
		selectedAlbumId = $bindable(null),
		receipt = $bindable(null),
		sticky = false,
		pinnedMaxHeight = '',
		hideEyebrow = false,
		highlightGroup = null
	}: Props = $props();

	let bodyEl = $state<HTMLElement | null>(null);

	/** What each receipt row reads from the rule set's switches and modes. */
	function aspectSwitches(rules: LibraryManagementProfile): Record<string, string> {
		return {
			naming_and_paths: `${rules.organization.rename_enabled}/${rules.organization.move_enabled}`,
			sidecars: `${rules.organization.move_sidecars}`,
			tags: `${rules.metadata.enabled}/${rules.metadata.normalize_tags}/${profileTagWriteMode(rules)}`,
			genres: `${rules.genres.enabled}/${rules.genres.mode}`,
			identity_and_credits: `${rules.metadata.enabled}/${rules.metadata.relationships.enabled}/${profileAcoustIdEnabled(rules)}`,
			lyrics: `${rules.enrichment.lyrics.enabled}`,
			replaygain: `${rules.enrichment.replaygain.enabled}/${rules.enrichment.replaygain.mode}`,
			embedded_artwork: `${rules.artwork.embedded_enabled}/${rules.artwork.use_edition_cover}`,
			external_cover: `${rules.artwork.external_enabled}/${rules.artwork.use_edition_cover}`
		};
	}

	function flashRow(aspect: string): void {
		const row = bodyEl?.querySelector<HTMLElement>(`[data-aspect="${aspect}"]`);
		if (!row) return;
		row.removeAttribute('data-flash');
		void row.offsetWidth;
		row.setAttribute('data-flash', '');
		row.addEventListener('animationend', () => row.removeAttribute('data-flash'), { once: true });
	}

	// Rows whose rule changed, waiting for the receipt that shows the change.
	let pendingFlash: string[] = [];
	let lastSwitches: { id: string; switches: Record<string, string> } | null = null;
	$effect(() => {
		const switches = aspectSwitches(profile);
		const previous = lastSwitches;
		lastSwitches = { id: profile.id, switches };
		if (!previous || previous.id !== profile.id) {
			pendingFlash = [];
			return;
		}
		for (const [aspect, value] of Object.entries(switches)) {
			if (previous.switches[aspect] !== value && !pendingFlash.includes(aspect)) {
				pendingFlash.push(aspect);
			}
		}
	});

	let pickerOpen = $state(false);
	let albumSearch = $state('');

	const albumsQuery = getLocalAlbumsV3Query(
		() => ({ limit: 24, search: albumSearch.trim() || undefined }),
		() => authStore.isAdmin
	);
	const availableAlbums = $derived<AlbumCardV3[]>(albumsQuery.data?.items ?? []);

	const sampleRequest = $derived.by((): SamplePreviewRequest => ({
		profile: $state.snapshot(profile) as LibraryManagementProfile,
		naming_scripts: $state.snapshot(namingScripts) as ManagementScriptSettings[],
		tagging_scripts: $state.snapshot(taggingScripts) as ManagementScriptSettings[],
		local_album_id: selectedAlbumId
	}));

	const receiptQuery = getLibraryManagementSampleReceiptQuery(
		() => authStore.user?.id,
		() => sampleRequest,
		() => authStore.isAdmin
	);

	$effect(() => {
		receipt = receiptQuery.data ?? null;
	});

	let announcement = $state('');
	let announceTimer: ReturnType<typeof setTimeout> | undefined;
	$effect(() => {
		if (!receiptQuery.data || receiptQuery.isFetching || pendingFlash.length === 0) return;
		const aspects = pendingFlash;
		pendingFlash = [];
		for (const aspect of aspects) flashRow(aspect);
		// Cleared first, so the same words are read again on the next change.
		announcement = '';
		clearTimeout(announceTimer);
		announceTimer = setTimeout(() => (announcement = 'Receipt updated.'), 50);
	});
	$effect(() => () => clearTimeout(announceTimer));

	const matchedAlbumCard = $derived.by((): AlbumCardV3 | null => {
		const id = receiptQuery.data?.local_album_id ?? selectedAlbumId;
		if (!id) return null;
		return availableAlbums.find((album) => album.id === id) ?? null;
	});

	function pickAlbum(albumId: string | null): void {
		selectedAlbumId = albumId;
		pickerOpen = false;
		albumSearch = '';
	}

	function togglePicker(): void {
		pickerOpen = !pickerOpen;
		if (!pickerOpen) albumSearch = '';
	}

	function shuffleAlbum(): void {
		if (availableAlbums.length === 0) return;
		const currentId = receiptQuery.data?.local_album_id ?? selectedAlbumId;
		if (availableAlbums.length === 1) {
			selectedAlbumId = availableAlbums[0].id;
			return;
		}
		const currentIdx = availableAlbums.findIndex((album) => album.id === currentId);
		const nextIdx = currentIdx < 0 ? 0 : (currentIdx + 1) % availableAlbums.length;
		selectedAlbumId = availableAlbums[nextIdx].id;
	}

	const SOURCE_NAMES: Record<string, string> = {
		musicbrainz: 'MusicBrainz',
		listenbrainz: 'ListenBrainz',
		lastfm: 'Last.fm',
		spotify: 'Spotify',
		discogs: 'Discogs'
	};

	const TAG_FIELD_LABELS: Record<string, string> = {
		acoustid_fingerprint: 'AcoustID fingerprint',
		acoustid_id: 'AcoustID',
		album_artist: 'Album artist',
		track_number: 'Track number',
		disc_number: 'Disc number',
		total_tracks: 'Total tracks',
		total_discs: 'Total discs',
		original_date: 'Original date',
		catalog_number: 'Catalog number'
	};

	function formatSourceName(source: string): string {
		const key = source.trim().toLowerCase();
		return (
			SOURCE_NAMES[key] ?? (source ? source.charAt(0).toUpperCase() + source.slice(1) : source)
		);
	}

	function formatSourceList(sources: string[]): string {
		const names = sources.map(formatSourceName).filter(Boolean);
		if (names.length <= 1) return names[0] ?? '';
		if (names.length === 2) return `${names[0]} and ${names[1]}`;
		return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;
	}

	function formatTagFieldLabel(field: string): string {
		const mapped = TAG_FIELD_LABELS[field];
		if (mapped) return mapped;
		const cleaned = field.replaceAll('_', ' ').trim();
		if (!cleaned) return 'Tag';
		return (cleaned.charAt(0).toUpperCase() + cleaned.slice(1))
			.replace(/\bMusicbrainz\b/gi, 'MusicBrainz')
			.replace(/\bAcoustid\b/gi, 'AcoustID')
			.replace(/\bIsrc\b/gi, 'ISRC')
			.replace(/\bId\b/g, 'ID');
	}

	function isOpaqueTagField(field: string, values: string[]): boolean {
		if (
			field === 'acoustid_fingerprint' ||
			field === 'acoustid_id' ||
			field.startsWith('musicbrainz_')
		) {
			return true;
		}
		return values.some((value) => value.length > 48 && !value.includes(' '));
	}

	function formatTagChangeSummary(change: {
		field: string;
		before: string[];
		after: string[];
	}): string {
		const label = formatTagFieldLabel(change.field);
		if (isOpaqueTagField(change.field, [...change.before, ...change.after])) {
			const action =
				change.before.length === 0 ? 'added' : change.after.length === 0 ? 'removed' : 'updated';
			return `${label} · ${action}`;
		}
		return `${label}: ${formatTagSample(change.before)} -> ${formatTagSample(change.after)}`;
	}

	function formatDeferredCredits(data: ManagementSampleReceiptResponse): string {
		const { credits_enabled, acoustid_enabled } = data.identity_and_credits;
		if (credits_enabled && acoustid_enabled) return 'Artist credits and fingerprints';
		if (credits_enabled) return 'Artist credits';
		if (acoustid_enabled) return 'AcoustID fingerprints';
		return 'Credits and fingerprints';
	}

	function formatTagSample(values: string[]): string {
		return values.length > 0 ? values.join('; ') : '(empty)';
	}

	function countEnabledAspects(data: ManagementSampleReceiptResponse): number {
		return (
			(data.naming_and_paths.rename_enabled || data.naming_and_paths.move_enabled ? 1 : 0) +
			(data.sidecars.enabled ? 1 : 0) +
			(data.tags.enabled ? 1 : 0) +
			(data.genres.enabled ? 1 : 0) +
			(data.identity_and_credits.credits_enabled || data.identity_and_credits.acoustid_enabled
				? 1
				: 0) +
			(data.lyrics.enabled ? 1 : 0) +
			(data.replaygain.enabled ? 1 : 0) +
			(data.embedded_artwork.enabled ? 1 : 0) +
			(data.external_cover.enabled ? 1 : 0)
		);
	}
</script>

<PaperPanel scrollBody={sticky} class={sticky ? pinnedMaxHeight : ''}>
	{#snippet head()}
		{@const current = receiptQuery.data}
		{@const hasLocalCover = Boolean(
			current && !current.is_synthetic && current.local_album_id && current.album_has_cover
		)}
		{@const hasCardFallbackCover = Boolean(
			current &&
			!current.is_synthetic &&
			current.local_album_id &&
			matchedAlbumCard &&
			(matchedAlbumCard.cover_available ||
				(matchedAlbumCard.release_group_mbid && !matchedAlbumCard.art_missing))
		)}
		<div class="space-y-2.5 px-3.5 py-3">
			<div class="flex items-start gap-2.5">
				<div class="relative size-10 shrink-0 overflow-hidden rounded-field border border-line">
					{#if current && !current.is_synthetic && current.local_album_id && (hasLocalCover || hasCardFallbackCover)}
						<AlbumImage
							albumId={current.local_album_id}
							mbid={matchedAlbumCard?.release_group_mbid ?? ''}
							alt={current.album_title}
							size="sm"
							rounded="none"
							available={hasLocalCover || Boolean(matchedAlbumCard?.cover_available)}
							artMissing={false}
						/>
					{:else}
						<CoverPlaceholder
							id={current?.local_album_id ?? null}
							name={current?.album_title ?? 'Sample album'}
						/>
					{/if}
				</div>
				<div class="min-w-0 flex-1">
					{#if !hideEyebrow || current?.is_synthetic}
						<div class="flex flex-wrap items-center gap-1.5">
							{#if !hideEyebrow}
								<p class="font-mono text-[11px] font-semibold tracking-wider text-muted uppercase">
									Live receipt
								</p>
							{/if}
							{#if current?.is_synthetic}
								<StatusChip size="xs">Example album</StatusChip>
							{/if}
						</div>
					{/if}
					<h3 class="truncate text-sm font-semibold text-title">
						{current?.album_title ?? 'Loading sample...'}
					</h3>
					<p class="truncate text-xs text-muted">
						{#if current}
							{[
								current.artist_name ?? 'Unknown artist',
								current.year ? String(current.year) : null,
								`${current.track_count} ${current.track_count === 1 ? 'track' : 'tracks'}`
							]
								.filter(Boolean)
								.join(' · ')}
						{:else}
							Checking your draft rules
						{/if}
					</p>
				</div>
			</div>

			<div class="flex flex-wrap items-center gap-2">
				<Button
					variant="paper"
					size="xs"
					icon={Search}
					active={pickerOpen}
					disabled={availableAlbums.length === 0 && !albumSearch}
					onclick={togglePicker}
				>
					Change
				</Button>
				<Button
					variant="paper"
					size="xs"
					icon={Shuffle}
					disabled={availableAlbums.length <= 1}
					onclick={shuffleAlbum}
				>
					Shuffle
				</Button>
				{#if receiptQuery.isFetching && receiptQuery.data}
					<span class="ml-auto font-mono text-[11px] text-muted">Updating...</span>
				{/if}
			</div>

			{#if pickerOpen}
				<div class="space-y-2 rounded-field border border-line bg-base-100 p-2.5">
					<Input
						type="search"
						size="sm"
						paper
						label="Search library albums"
						placeholder="Search library albums..."
						bind:value={albumSearch}
					/>
					<div class="max-h-44 space-y-1 overflow-y-auto" role="listbox" aria-label="Sample album">
						{#each availableAlbums as album (album.id)}
							{@const active = (receiptQuery.data?.local_album_id ?? selectedAlbumId) === album.id}
							<Button
								variant={active ? 'primary' : 'ghost'}
								size="xs"
								role="option"
								aria-selected={active}
								class="w-full justify-between font-normal"
								onclick={() => pickAlbum(album.id)}
							>
								<span class="min-w-0 truncate text-left">{album.title}</span>
								<span class="shrink-0 truncate text-right {active ? '' : 'text-muted'}">
									{album.artist_name}
								</span>
							</Button>
						{:else}
							<p class="px-2 py-1 text-xs text-muted">No matching albums found.</p>
						{/each}
					</div>
				</div>
			{/if}
		</div>
	{/snippet}

	<p class="sr-only" role="status">{announcement}</p>
	<div class="dn-receipt-body space-y-2.5 px-3.5 py-3 pb-4" bind:this={bodyEl}>
		<QueryBoundary query={receiptQuery} what="the live receipt">
			{#snippet loading()}
				<div class="space-y-2.5">
					<div class="skeleton h-10 w-full rounded-field"></div>
					<div class="skeleton h-10 w-full rounded-field"></div>
					<div class="skeleton h-10 w-full rounded-field"></div>
					<div class="skeleton h-10 w-full rounded-field"></div>
				</div>
			{/snippet}
			{#snippet children(data)}
				{@const enabledCount = countEnabledAspects(data)}
				{@const namingOn =
					data.naming_and_paths.rename_enabled || data.naming_and_paths.move_enabled}
				{@const firstPath =
					data.naming_and_paths.samples.find((s) => s.changed) ?? data.naming_and_paths.samples[0]}
				{@const sidecarsOn = data.sidecars.enabled}
				{@const tagsOn = data.tags.enabled}
				{@const genresOn = data.genres.enabled}
				{@const creditsOn =
					data.identity_and_credits.credits_enabled || data.identity_and_credits.acoustid_enabled}
				{@const lyricsOn = data.lyrics.enabled}
				{@const rgOn = data.replaygain.enabled}
				{@const embOn = data.embedded_artwork.enabled}
				{@const extOn = data.external_cover.enabled}

				<!-- Fixed-height status slot so toggling aspects never shifts the 9 receipt lines -->
				<div
					class="flex h-7 items-center rounded-field border border-line bg-base-200/60 px-2.5 text-xs text-muted"
					role="status"
				>
					<span class="truncate">
						{#if enabledCount === 0}
							No files, folders, or tags will change
						{:else}
							{enabledCount} of 9 rules active on this sample
						{/if}
					</span>
				</div>

				<!-- Group 1: Where files live -->
				<div
					class="dn-receipt-group -mx-2 space-y-1 px-2 py-1"
					data-group="paths"
					data-highlight={highlightGroup === 'paths' || undefined}
				>
					<p class="font-mono text-[11px] font-semibold tracking-wider text-muted uppercase">
						Where files live
					</p>
					<div class="divide-y divide-base-content/10 border-t border-base-content/10">
						<!-- 1. naming_and_paths -->
						<div class="py-1.5 text-xs" data-aspect="naming_and_paths">
							<div class="flex items-center justify-between gap-2">
								<span
									class={namingOn ? 'font-medium text-base-content' : 'text-muted line-through'}
								>
									Names &amp; folders
								</span>
								<span class="font-mono text-[11px] {namingOn ? 'text-base-content' : 'text-muted'}">
									{#if !namingOn}
										OFF
									{:else if data.naming_and_paths.changed_track_count > 0}
										{data.naming_and_paths.changed_track_count} changed
									{:else}
										Already matches
									{/if}
								</span>
							</div>
							<div class="mt-0.5 space-y-0.5 font-mono text-[11px] text-muted">
								{#if !namingOn}
									<p class="truncate">Left where they are</p>
									<p class="truncate">Paths stay unchanged</p>
								{:else if firstPath}
									{#if firstPath.changed}
										<p class="truncate">was {firstPath.before_relative_path}</p>
										<p class="truncate text-base-content">now {firstPath.after_relative_path}</p>
									{:else}
										<p class="truncate">{firstPath.after_relative_path}</p>
										<p class="truncate">Already matches naming rules</p>
									{/if}
								{:else}
									<p class="truncate">No tracks to rename or move</p>
									<p class="truncate">Paths stay unchanged</p>
								{/if}
							</div>
						</div>

						<!-- 2. sidecars -->
						<div class="py-1.5 text-xs" data-aspect="sidecars">
							<div class="flex items-center justify-between gap-2">
								<span
									class={sidecarsOn ? 'font-medium text-base-content' : 'text-muted line-through'}
								>
									Sidecar files
								</span>
								<span
									class="font-mono text-[11px] {sidecarsOn ? 'text-base-content' : 'text-muted'}"
								>
									{#if !sidecarsOn}
										OFF
									{:else if data.sidecars.moves.length > 0}
										{data.sidecars.moves.length} moved
									{:else}
										None to move
									{/if}
								</span>
							</div>
							<p class="mt-0.5 truncate text-[11px] text-muted">
								{#if !sidecarsOn}
									Left in original folder
								{:else if data.sidecars.moves[0]}
									{data.sidecars.moves[0].destination_relative_path}
								{:else}
									No matching sidecar files in this album
								{/if}
							</p>
						</div>
					</div>
				</div>

				<!-- Group 2: What is inside files -->
				<div
					class="dn-receipt-group -mx-2 space-y-1 px-2 py-1"
					data-group="inside"
					data-highlight={highlightGroup === 'inside' || undefined}
				>
					<p class="font-mono text-[11px] font-semibold tracking-wider text-muted uppercase">
						What is inside files
					</p>
					<div class="divide-y divide-base-content/10 border-t border-base-content/10">
						<!-- 3. tags -->
						<div class="py-1.5 text-xs" data-aspect="tags">
							<div class="flex items-center justify-between gap-2">
								<span class={tagsOn ? 'font-medium text-base-content' : 'text-muted line-through'}>
									Write tags
								</span>
								<span class="font-mono text-[11px] {tagsOn ? 'text-base-content' : 'text-muted'}">
									{#if !tagsOn}
										OFF
									{:else if data.tags.changed_track_count > 0}
										{data.tags.changed_track_count}
										{data.tags.changed_track_count === 1 ? 'track' : 'tracks'}
									{:else}
										Up to date
									{/if}
								</span>
							</div>
							<div class="mt-0.5 space-y-0.5 text-[11px] text-muted">
								{#if !tagsOn}
									<p>Existing tags kept untouched</p>
								{:else if data.tags.sample_changes.length > 0}
									{@const change = data.tags.sample_changes[0]}
									<p class="truncate">
										{formatTagChangeSummary(change)}
									</p>
									{#if data.tags.normalize_tags || data.tags.scrubbed_tag_count > 0}
										<p>
											{[
												data.tags.normalize_tags ? 'Normalize tags on' : null,
												data.tags.scrubbed_tag_count > 0
													? `${data.tags.scrubbed_tag_count} scrubbed`
													: null
											]
												.filter(Boolean)
												.join(' · ')}
										</p>
									{/if}
								{:else}
									<p>
										No tag edits needed{data.tags.normalize_tags ? ' · Normalize tags on' : ''}
									</p>
								{/if}
							</div>
						</div>

						<!-- 4. genres -->
						<div class="py-1.5 text-xs" data-aspect="genres">
							<div class="flex items-center justify-between gap-2">
								<span
									class={genresOn ? 'font-medium text-base-content' : 'text-muted line-through'}
								>
									Genres
								</span>
								<span class="font-mono text-[11px] {genresOn ? 'text-base-content' : 'text-muted'}">
									{#if !genresOn}
										OFF
									{:else if data.genres.deferred}
										When organizing
									{:else if data.genres.sample_values.length > 0}
										{data.genres.sample_values.length} genres
									{:else}
										No change
									{/if}
								</span>
							</div>
							<p class="mt-0.5 truncate text-[11px] text-muted">
								{#if !genresOn}
									Genre tags left untouched
								{:else if data.genres.deferred}
									{data.genres.sources.length > 0
										? `${formatSourceList(data.genres.sources)} genres`
										: 'Genres from online sources'}
								{:else if data.genres.sample_values.length > 0}
									{data.genres.sample_values.join(', ')}
								{:else}
									No cached genres for this album
								{/if}
							</p>
						</div>

						<!-- 5. identity_and_credits -->
						<div class="py-1.5 text-xs" data-aspect="identity_and_credits">
							<div class="flex items-center justify-between gap-2">
								<span
									class={creditsOn ? 'font-medium text-base-content' : 'text-muted line-through'}
								>
									Credits &amp; AcoustID
								</span>
								<span
									class="font-mono text-[11px] {creditsOn ? 'text-base-content' : 'text-muted'}"
								>
									{#if !creditsOn}
										OFF
									{:else if data.identity_and_credits.deferred}
										When organizing
									{:else if data.identity_and_credits.changed_fields.length > 0}
										{data.identity_and_credits.changed_fields.length} fields
									{:else}
										Ready
									{/if}
								</span>
							</div>
							<p class="mt-0.5 truncate text-[11px] text-muted">
								{#if !creditsOn}
									Credits and AcoustID skipped
								{:else if data.identity_and_credits.deferred}
									{formatDeferredCredits(data)}
								{:else if data.identity_and_credits.changed_fields.length > 0}
									{data.identity_and_credits.changed_fields
										.slice(0, 4)
										.map(formatTagFieldLabel)
										.join(', ')}
								{:else}
									{[
										data.identity_and_credits.credits_enabled ? 'Credits' : null,
										data.identity_and_credits.acoustid_enabled ? 'AcoustID' : null
									]
										.filter(Boolean)
										.join(' · ')}
								{/if}
							</p>
						</div>

						<!-- 6. lyrics -->
						<div class="py-1.5 text-xs" data-aspect="lyrics">
							<div class="flex items-center justify-between gap-2">
								<span
									class={lyricsOn ? 'font-medium text-base-content' : 'text-muted line-through'}
								>
									Lyrics
								</span>
								<span class="font-mono text-[11px] {lyricsOn ? 'text-base-content' : 'text-muted'}">
									{#if !lyricsOn}
										OFF
									{:else if data.lyrics.deferred}
										When organizing
									{:else if data.lyrics.changed_track_count > 0 || data.lyrics.generated_paths.length > 0}
										{Math.max(data.lyrics.changed_track_count, data.lyrics.generated_paths.length)}
										tracks
									{:else}
										No change
									{/if}
								</span>
							</div>
							<p class="mt-0.5 truncate text-[11px] text-muted">
								{#if !lyricsOn}
									Lyrics untouched
								{:else if data.lyrics.deferred}
									Plain and synced lyrics
								{:else if data.lyrics.generated_paths[0]}
									{data.lyrics.generated_paths[0]}
								{:else}
									Plain and synced lyrics checked on apply
								{/if}
							</p>
						</div>

						<!-- 7. replaygain -->
						<div class="py-1.5 text-xs" data-aspect="replaygain">
							<div class="flex items-center justify-between gap-2">
								<span class={rgOn ? 'font-medium text-base-content' : 'text-muted line-through'}>
									ReplayGain
								</span>
								<span class="font-mono text-[11px] {rgOn ? 'text-base-content' : 'text-muted'}">
									{#if !rgOn}
										OFF
									{:else if data.replaygain.deferred}
										When organizing
									{:else if data.replaygain.changed_track_count > 0}
										{data.replaygain.changed_track_count} tracks
									{:else}
										Measured
									{/if}
								</span>
							</div>
							<p class="mt-0.5 truncate text-[11px] text-muted">
								{#if !rgOn}
									Loudness tags left untouched
								{:else if data.replaygain.deferred}
									Track and album loudness tags
								{:else}
									Track and album loudness tags
								{/if}
							</p>
						</div>
					</div>
				</div>

				<!-- Group 3: Artwork -->
				<div
					class="dn-receipt-group -mx-2 space-y-1 px-2 py-1"
					data-group="artwork"
					data-highlight={highlightGroup === 'artwork' || undefined}
				>
					<p class="font-mono text-[11px] font-semibold tracking-wider text-muted uppercase">
						Artwork
					</p>
					<div class="divide-y divide-base-content/10 border-t border-base-content/10">
						<!-- 8. embedded_artwork -->
						<div class="py-1.5 text-xs" data-aspect="embedded_artwork">
							<div class="flex items-center justify-between gap-2">
								<span class={embOn ? 'font-medium text-base-content' : 'text-muted line-through'}>
									Embed cover art
								</span>
								<span class="font-mono text-[11px] {embOn ? 'text-base-content' : 'text-muted'}">
									{#if !embOn}
										OFF
									{:else if data.embedded_artwork.deferred}
										When organizing
									{:else if data.embedded_artwork.changed_track_count > 0}
										{data.embedded_artwork.changed_track_count} tracks
									{:else}
										Keep existing
									{/if}
								</span>
							</div>
							<p class="mt-0.5 truncate text-[11px] text-muted">
								{#if !embOn}
									Embedded pictures left untouched
								{:else if profile.artwork.use_edition_cover}
									Uses edition's Cover Art Archive front cover
								{:else}
									Embeds front cover in audio files
								{/if}
							</p>
						</div>

						<!-- 9. external_cover -->
						<div class="py-1.5 text-xs" data-aspect="external_cover">
							<div class="flex items-center justify-between gap-2">
								<span class={extOn ? 'font-medium text-base-content' : 'text-muted line-through'}>
									Save cover image
								</span>
								<span class="font-mono text-[11px] {extOn ? 'text-base-content' : 'text-muted'}">
									{#if !extOn}
										OFF
									{:else if data.external_cover.deferred}
										When organizing
									{:else if data.external_cover.generated_paths.length > 0}
										Write file
									{:else}
										Keep existing
									{/if}
								</span>
							</div>
							<p class="mt-0.5 truncate text-[11px] text-muted">
								{#if !extOn}
									No cover image written beside tracks
								{:else if data.external_cover.deferred}
									Cover image written beside tracks
								{:else if data.external_cover.generated_paths[0]}
									{data.external_cover.generated_paths[0]}
								{:else}
									Keeps existing album cover file
								{/if}
							</p>
						</div>
					</div>
				</div>

				{#if data.blockers.length > 0}
					<div class="space-y-1 rounded-field border border-error/45 bg-error/10 p-2.5 text-xs">
						<p class="flex items-center gap-1.5 font-semibold text-error">
							<TriangleAlert class="size-3.5 shrink-0" aria-hidden="true" />
							Blocked on this sample
						</p>
						{#each data.blockers as blocker (blocker)}
							<p class="text-error">{blocker}</p>
						{/each}
					</div>
				{/if}

				{#if data.warnings.length > 0}
					<div class="space-y-1 rounded-field border border-warning/45 bg-warning/10 p-2.5 text-xs">
						<p class="flex items-center gap-1.5 font-semibold text-warning">
							<TriangleAlert class="size-3.5 shrink-0" aria-hidden="true" />
							Warnings
						</p>
						{#each data.warnings as warning (warning)}
							<p class="text-base-content">{warning}</p>
						{/each}
					</div>
				{/if}
			{/snippet}
		</QueryBoundary>
	</div>

	{#snippet foot()}
		<p class="px-3.5 py-2 text-center font-mono text-[11px] text-muted">
			Nothing is written from this page
		</p>
	{/snippet}
</PaperPanel>

<style>
	.dn-receipt-group {
		border-radius: var(--radius-field);
		outline: 1px solid transparent;
		transition: outline-color 150ms;
	}
	.dn-receipt-group[data-highlight] {
		outline-color: currentColor;
	}
	.dn-receipt-body :global([data-aspect][data-flash]) {
		animation: dn-receipt-flash 600ms ease-out;
	}
	@keyframes -global-dn-receipt-flash {
		from {
			background-color: color-mix(in oklab, var(--color-action) 45%, transparent);
		}
		to {
			background-color: transparent;
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.dn-receipt-body :global([data-aspect][data-flash]) {
			animation: none;
		}
	}
</style>
