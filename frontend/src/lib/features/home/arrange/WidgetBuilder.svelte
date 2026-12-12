<!--
	Making or editing one custom widget, inside the Add widgets sheet: the
	form on the left (its title, its source, its width and rows) and the real
	widget with real data on a four-track ruler beside it, below it on a
	phone, redrawn on every change. The sheet holds the draft and the action
	bar; this draws the form and the preview. On the house layout only
	public playlists can be picked.
-->
<script lang="ts" module>
	import type { BoardWidth } from '$lib/ui/board/layout';
	import type { CustomWidgetConfig } from '../queries/layouts.svelte';

	export interface BuilderDraft {
		config: CustomWidgetConfig;
		width: BoardWidth;
		rows: number;
	}
</script>

<script lang="ts">
	import { Search } from 'lucide-svelte';
	import {
		getLibraryAlbumFormatsQuery,
		getLibraryArtistDetailQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import { getPlaylistListV3Query } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import { getSmartPlaylistsQuery } from '$lib/features/playlists/queries/smart.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { coversAcross, perRowFor, resolveLook, spanFor } from '$lib/ui/board/layout';
	import CustomWidget from '../components/CustomWidget.svelte';
	import { getLibraryGenresQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { getArtistChoicesQuery } from '../queries/widgetData.svelte';
	import { SHORTCUT_TARGETS, shortcutFor } from '../state/shortcuts';
	import { STAT_METRICS } from '../state/stats';
	import { CUSTOM_RULES } from '../state/widgets';
	import { WIDTH_SHORT } from './catalog';

	interface Props {
		draft: BuilderDraft;
		/** Making it for the house layout: everyone sees it. */
		house: boolean;
		/** Why it cannot be saved yet, shown beside the preview. */
		why: string;
	}

	let { draft = $bindable(), house, why }: Props = $props();

	const config = $derived(draft.config);
	const rule = $derived(CUSTOM_RULES[config.widget]);
	const kind = $derived(config.widget);

	const playlists = getPlaylistListV3Query(() => kind === 'playlist_shelf');
	const smartLists = getSmartPlaylistsQuery(() => kind === 'smart_playlist_shelf');
	// Artists by name, narrowed by what the person types; the chosen one stays
	// in the list whatever the search, so an edit always shows it.
	let artistSearch = $state('');
	let artistQ = $state('');
	$effect(() => {
		const typed = artistSearch;
		const timer = setTimeout(() => (artistQ = typed), 250);
		return () => clearTimeout(timer);
	});
	const artists = getArtistChoicesQuery(
		() => artistQ,
		() => kind === 'artist_spotlight'
	);
	const chosenArtist = getLibraryArtistDetailQuery(() =>
		config.widget === 'artist_spotlight' ? config.artist_id : ''
	);
	const artistOptions = $derived.by(() => {
		const listed = (artists.data ?? []).map((artist) => ({ value: artist.id, label: artist.name }));
		const chosen = chosenArtist.data;
		const saved = config.widget === 'artist_spotlight' ? config.artist_id : '';
		if (!chosen || !saved) return listed;
		// the saved id may now name a merged artist by an old id: it stays the
		// value, under the artist's name, and the artist is listed once
		const rest = listed.filter((option) => option.value !== saved && option.value !== chosen.id);
		return [{ value: saved, label: chosen.name }, ...rest];
	});

	// Quick links the viewer may open; one they may not never counts toward the six.
	const viewer = $derived({ isAdmin: authStore.isAdmin, isCurator: authStore.isTrusted });
	const ownTargets = $derived(
		config.widget === 'shortcuts'
			? config.targets.filter((target) => shortcutFor(target, viewer) !== null)
			: []
	);
	const genres = getLibraryGenresQuery(
		() => kind === 'genre_spotlight' || kind === 'library_shelf'
	);
	const formats = getLibraryAlbumFormatsQuery(() => kind === 'library_shelf');

	// keeps the draft's config one of its kind's, as the form edits it
	function patch(fields: Partial<Record<string, unknown>>) {
		draft = { ...draft, config: { ...draft.config, ...fields } as CustomWidgetConfig };
	}

	function toggle<T>(list: readonly T[], value: T, max: number): T[] {
		if (list.includes(value)) return list.filter((each) => each !== value);
		return list.length >= max ? [...list] : [...list, value];
	}

	const hasTitle = $derived(kind !== 'artist_spotlight' && kind !== 'genre_spotlight');
	const titleValue = $derived('title' in config ? (config.title ?? '') : '');

	const pickable = $derived(
		(playlists.data ?? []).flatMap((playlist) =>
			!playlist.is_redacted && 'name' in playlist && (!house || playlist.is_public)
				? [playlist]
				: []
		)
	);

	// Library shelf: the orders each kind of row takes, as the server allows them.
	const SORTS = {
		albums: [
			{ value: 'recently_added', label: 'Recently added' },
			{ value: 'release_year_desc', label: 'Newest release first' },
			{ value: 'name_asc', label: 'A to Z' },
			{ value: 'random', label: 'Shuffled' },
			{ value: 'rediscover', label: 'Not played in a while' }
		],
		artists: [
			{ value: 'name_asc', label: 'A to Z' },
			{ value: 'most_played', label: 'Most played by you' },
			{ value: 'recently_added', label: 'Recently added' }
		],
		tracks: [
			{ value: 'recently_added', label: 'Recently added' },
			{ value: 'name_asc', label: 'A to Z' },
			{ value: 'random', label: 'Shuffled' }
		]
	} as const;

	const thisYear = new Date().getFullYear();
	const RELEASED: { value: string; label: string; from?: number; to?: number }[] = [
		{ value: 'any', label: 'Any time' },
		{ value: 'this-year', label: 'This year', from: thisYear, to: thisYear },
		{ value: 'recent', label: 'The last 5 years', from: thisYear - 4, to: thisYear },
		...[2020, 2010, 2000, 1990, 1980, 1970, 1960].map((decade) => ({
			value: `${decade}s`,
			label: `${decade}s`,
			from: decade,
			to: decade + 9
		})),
		{ value: 'older', label: 'Before 1960', from: 1800, to: 1959 }
	];

	const released = $derived.by(() => {
		if (config.widget !== 'library_shelf') return 'any';
		const { year_from: from, year_to: to } = config;
		if (from == null && to == null) return 'any';
		return (
			RELEASED.find((option) => option.from === from && option.to === to)?.value ??
			`${from ?? ''}-${to ?? ''}`
		);
	});
	const releasedOptions = $derived(
		RELEASED.some((option) => option.value === released)
			? RELEASED
			: [...RELEASED, { value: released, label: released.replace('-', ' to ') }]
	);

	function setEntity(entity: 'albums' | 'artists' | 'tracks') {
		if (config.widget !== 'library_shelf') return;
		const sorts = SORTS[entity] as readonly { value: string }[];
		const sort = sorts.some((option) => option.value === config.sort)
			? config.sort
			: sorts[0].value;
		patch({
			entity,
			sort,
			...(entity === 'artists'
				? { format: null, lossless: null, genre: null, year_from: null, year_to: null }
				: entity === 'tracks'
					? { year_from: null, year_to: null }
					: {})
		});
	}

	function setReleased(value: string) {
		const option = RELEASED.find((each) => each.value === value);
		patch({ year_from: option?.from ?? null, year_to: option?.to ?? null });
	}

	const quality = $derived(
		config.widget === 'library_shelf'
			? config.format
				? `format:${config.format}`
				: config.lossless === true
					? 'lossless'
					: config.lossless === false
						? 'lossy'
						: 'any'
			: 'any'
	);
	function setQuality(value: string) {
		if (value.startsWith('format:')) patch({ format: value.slice(7), lossless: null });
		else
			patch({
				format: null,
				lossless: value === 'lossless' ? true : value === 'lossy' ? false : null
			});
	}

	// The preview: the widget at its width on a ruler of four tracks.
	let rulerWidth = $state(0);
	const span = $derived(spanFor(draft.width, 'desktop'));
	const across = $derived(coversAcross(rulerWidth, 16));
	const look = $derived(resolveLook(span, 'desktop', false));
	const ready = $derived(why === '');
</script>

<div class="dn-builder">
	<div class="dn-builder__form">
		{#if hasTitle}
			<TextField
				label="Title"
				bind:value={
					() => titleValue, (value: string) => patch({ title: value.trim() ? value : null })
				}
				placeholder={rule.title}
				maxlength={60}
			/>
		{/if}

		{#if config.widget === 'playlist_shelf'}
			<fieldset class="dn-builder__checks">
				<legend>Playlists, up to 12</legend>
				{#if house}<p class="text-xs text-muted">
						Only public playlists can go on the house layout.
					</p>{/if}
				{#each pickable as playlist (playlist.id)}
					<label class="dn-builder__check">
						<input
							type="checkbox"
							class="checkbox checkbox-sm"
							checked={config.playlist_ids.includes(playlist.id)}
							disabled={!config.playlist_ids.includes(playlist.id) &&
								config.playlist_ids.length >= 12}
							onchange={() => patch({ playlist_ids: toggle(config.playlist_ids, playlist.id, 12) })}
						/>
						<span class="min-w-0 flex-1 truncate">{playlist.name}</span>
						<span class="dn-builder__count">{playlist.track_count}</span>
					</label>
				{:else}
					<p class="text-sm text-muted">
						{playlists.isPending ? 'Loading playlists' : 'No playlists to pick yet.'}
					</p>
				{/each}
			</fieldset>
		{:else if config.widget === 'smart_playlist_shelf'}
			<fieldset class="dn-builder__checks">
				<legend>Smart playlists, up to 12</legend>
				{#each smartLists.data ?? [] as list (list.id)}
					<label class="dn-builder__check">
						<input
							type="checkbox"
							class="checkbox checkbox-sm"
							checked={config.smart_playlist_ids.includes(list.id)}
							disabled={!config.smart_playlist_ids.includes(list.id) &&
								config.smart_playlist_ids.length >= 12}
							onchange={() =>
								patch({ smart_playlist_ids: toggle(config.smart_playlist_ids, list.id, 12) })}
						/>
						<span class="min-w-0 flex-1 truncate">{list.name}</span>
						{#if list.track_count != null}<span class="dn-builder__count">
								{list.track_count}
							</span>{/if}
					</label>
				{:else}
					<p class="text-sm text-muted">
						{smartLists.isPending ? 'Loading smart playlists' : 'No smart playlists yet.'}
					</p>
				{/each}
			</fieldset>
		{:else if config.widget === 'library_shelf'}
			<SelectField
				label="Show"
				bind:value={() => config.entity, setEntity}
				options={[
					{ value: 'albums', label: 'Albums' },
					{ value: 'artists', label: 'Artists' },
					{ value: 'tracks', label: 'Tracks' }
				]}
			/>
			<SelectField
				label="Order"
				bind:value={() => config.sort, (sort) => patch({ sort })}
				options={[...SORTS[config.entity]]}
			/>
			{#if config.entity !== 'artists'}
				<SelectField
					label="Format"
					bind:value={() => quality, setQuality}
					options={[
						{ value: 'any', label: 'Any format' },
						{ value: 'lossless', label: 'Lossless' },
						{ value: 'lossy', label: 'Lossy' },
						...(formats.data ?? []).map((entry) => ({
							value: `format:${entry.format.toLowerCase()}`,
							label: entry.format.toUpperCase(),
							group: 'Format'
						}))
					]}
				/>
				<SelectField
					label="Genre"
					bind:value={() => config.genre ?? '', (genre: string) => patch({ genre: genre || null })}
					options={[
						{ value: '', label: 'Any genre' },
						...(genres.data ?? []).map((genre) => ({ value: genre.name, label: genre.name }))
					]}
				/>
			{/if}
			{#if config.entity === 'albums'}
				<SelectField
					label="Released"
					bind:value={() => released, setReleased}
					options={releasedOptions}
				/>
			{/if}
		{:else if config.widget === 'artist_spotlight'}
			<Input
				label="Find an artist"
				type="search"
				icon={Search}
				placeholder="Find an artist"
				bind:value={artistSearch}
			/>
			<SelectField
				label="Artist"
				bind:value={() => config.artist_id, (artist_id: string) => patch({ artist_id })}
				options={[
					{
						value: '',
						label: artists.isPending
							? 'Loading artists'
							: artistOptions.length === 0
								? 'No artists match'
								: 'Pick an artist'
					},
					...artistOptions
				]}
			/>
			<ToggleRow
				label="Show what's missing"
				description="Their albums the library lacks, from what DroppedNeedle already knows."
				bind:checked={() => config.show_gap ?? true, (show_gap: boolean) => patch({ show_gap })}
			/>
		{:else if config.widget === 'genre_spotlight'}
			<SelectField
				label="Genre"
				bind:value={() => config.genre, (genre: string) => patch({ genre })}
				options={[
					{ value: '', label: genres.isPending ? 'Loading genres' : 'Pick a genre' },
					...(genres.data ?? []).map((genre) => ({
						value: genre.name,
						label: `${genre.name} (${genre.track_count.toLocaleString()} tracks)`
					}))
				]}
			/>
		{:else if config.widget === 'shortcuts'}
			<fieldset class="dn-builder__checks">
				<legend>Links, up to 6</legend>
				{#each SHORTCUT_TARGETS as target (target)}
					{@const link = shortcutFor(target, viewer)}
					{#if link}
						<label class="dn-builder__check">
							<input
								type="checkbox"
								class="checkbox checkbox-sm"
								checked={ownTargets.includes(target)}
								disabled={!ownTargets.includes(target) && ownTargets.length >= 6}
								onchange={() => patch({ targets: toggle(ownTargets, target, 6) })}
							/>
							<span>{link.label}</span>
						</label>
					{/if}
				{/each}
				{#if house}<p class="text-xs text-muted">Links for admins show only to admins.</p>{/if}
			</fieldset>
		{:else if config.widget === 'stat_ticket'}
			<fieldset class="dn-builder__checks">
				<legend>Figures, up to 4</legend>
				{#each STAT_METRICS as entry (entry.metric)}
					<label class="dn-builder__check">
						<input
							type="checkbox"
							class="checkbox checkbox-sm"
							checked={config.metrics.includes(entry.metric)}
							disabled={!config.metrics.includes(entry.metric) && config.metrics.length >= 4}
							onchange={() => patch({ metrics: toggle(config.metrics, entry.metric, 4) })}
						/>
						<span>{entry.label}</span>
					</label>
				{/each}
			</fieldset>
		{:else if config.widget === 'my_requests'}
			<p class="text-sm text-muted">Shows your own requests and where each one is.</p>
		{:else if config.widget === 'admin_downloads'}
			<p class="text-sm text-muted">Admins only. The queue, held items and failures.</p>
		{/if}

		{#if rule.allowedWidths.length > 1}
			<div class="dn-builder__choice">
				<span>Width</span>
				<SegmentedChoice
					label="Width"
					options={rule.allowedWidths.map((width) => ({ value: width, label: WIDTH_SHORT[width] }))}
					bind:value={() => draft.width, (width: BoardWidth) => (draft = { ...draft, width })}
				/>
			</div>
		{/if}
		{#if rule.maxRows > 1}
			<div class="dn-builder__choice">
				<span>Rows</span>
				<SegmentedChoice
					label="Rows"
					options={Array.from({ length: rule.maxRows }, (_, i) => ({
						value: String(i + 1),
						label: String(i + 1)
					}))}
					bind:value={
						() => String(draft.rows), (rows: string) => (draft = { ...draft, rows: Number(rows) })
					}
				/>
			</div>
		{/if}
	</div>

	<div class="dn-builder__preview">
		<p class="dn-builder__label">
			Preview<span aria-hidden="true">&nbsp;·&nbsp;</span>{WIDTH_SHORT[
				draft.width
			]}{#if rule.maxRows > 1}<span aria-hidden="true">
					&nbsp;·&nbsp;
				</span>{draft.rows}&nbsp;{draft.rows === 1 ? 'row' : 'rows'}{/if}
		</p>
		<div class="dn-builder__ruler" bind:clientWidth={rulerWidth}>
			<div class="dn-builder__widget" style:grid-column="span {span}" inert>
				{#if ready && rulerWidth > 0}
					<CustomWidget
						config={draft.config}
						{look}
						rows={draft.rows}
						perRow={perRowFor(across, span, 4)}
					/>
				{:else}
					<p class="text-sm text-muted">{why}</p>
				{/if}
			</div>
			{#if span < 4}
				<div
					class="dn-builder__neighbour dn-decor"
					style:grid-column="span {4 - span}"
					aria-hidden="true"
				>
					Neighbour
				</div>
			{/if}
		</div>
	</div>
</div>

<style>
	.dn-builder {
		display: grid;
		gap: 1.5rem;
	}
	@media (min-width: 768px) {
		.dn-builder {
			grid-template-columns: minmax(0, 22rem) minmax(0, 1fr);
			align-items: start;
		}
		.dn-builder__preview {
			position: sticky;
			top: 0;
		}
	}
	.dn-builder__form {
		display: grid;
		gap: 1rem;
	}
	.dn-builder__checks {
		display: grid;
		gap: 0.25rem;
	}
	.dn-builder__checks legend,
	.dn-builder__choice > span {
		margin-bottom: 0.375rem;
		font-size: 0.875rem;
		font-weight: 600;
	}
	.dn-builder__check {
		display: flex;
		align-items: center;
		gap: 0.625rem;
		min-height: 2.25rem;
		font-size: 0.9375rem;
		cursor: pointer;
	}
	.dn-builder__count {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}
	.dn-builder__choice {
		display: grid;
		justify-items: start;
	}
	.dn-builder__label {
		margin-bottom: 0.5rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-builder__ruler {
		display: grid;
		grid-template-columns: repeat(4, minmax(0, 1fr));
		gap: 0.875rem;
		padding: 0.875rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background: var(--dn-mat);
	}
	.dn-builder__widget {
		min-width: 0;
		container: widget / inline-size;
	}
	.dn-builder__neighbour {
		display: grid;
		place-items: center;
		min-height: 6rem;
		border: 1px dashed var(--dn-line);
		border-radius: 0.5rem;
		background: repeating-linear-gradient(
			-45deg,
			transparent 0 6px,
			color-mix(in oklab, var(--dn-line) 30%, transparent) 6px 7px
		);
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
