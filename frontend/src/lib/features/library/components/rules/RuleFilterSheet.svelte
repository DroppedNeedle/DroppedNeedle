<script lang="ts">
	import { LoaderCircle } from 'lucide-svelte';
	import { untrack } from 'svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import RuleGroupEditor from './RuleGroupEditor.svelte';
	import {
		getLibraryAlbumMatchCountQuery,
		getLibraryArtistMatchCountQuery,
		getLibraryTrackMatchCountQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import type {
		LibraryV3AlbumsParams,
		LibraryV3ArtistsParams,
		LibraryV3TracksParams
	} from '$lib/features/library/queries/LibraryQueryKeyFactory';
	import {
		defaultRuleForField,
		normalizeRule,
		serializeRuleGroup,
		validateRule,
		type AnyRuleGroup,
		type ArtistOption,
		type RuleDraftRow,
		type RuleEntity,
		type RuleMatch,
		type TrackRuleGroup
	} from '$lib/features/library/state/rules/types';

	interface Props {
		open: boolean;
		entity?: RuleEntity;
		activeGroup: AnyRuleGroup | null;
		artistCache?: Readonly<Record<string, ArtistOption>>;
		baseTrackParams?: LibraryV3TracksParams;
		baseAlbumParams?: LibraryV3AlbumsParams;
		baseArtistParams?: LibraryV3ArtistsParams;
		onapply: (next: AnyRuleGroup | null, artists: Record<string, ArtistOption>) => void;
		onSaveSmartPlaylist?: (group: TrackRuleGroup, artists: Record<string, ArtistOption>) => void;
	}

	let {
		open = $bindable(false),
		entity = 'tracks',
		activeGroup,
		artistCache = {},
		baseTrackParams = { limit: 1 },
		baseAlbumParams = { limit: 1 },
		baseArtistParams = { limit: 1 },
		onapply,
		onSaveSmartPlaylist
	}: Props = $props();

	const COUNT_DEBOUNCE_MS = 250;

	let match = $state<RuleMatch>('all');
	let rows = $state<RuleDraftRow[]>([]);
	let localArtists = $state<Record<string, ArtistOption>>({});
	let showErrors = $state(false);
	let openedSnapshot = $state('');
	let confirmDiscardOpen = $state(false);
	let debouncedRuleGroup = $state<string | null>(null);
	let wasOpen = false;
	let rowSeq = 0;

	const mergedArtists = $derived<Record<string, ArtistOption>>({
		...artistCache,
		...localArtists
	});

	function snapshot(currentMatch: RuleMatch, currentRows: RuleDraftRow[]): string {
		return JSON.stringify({
			match: currentMatch,
			rules: currentRows.map((row) => row.rule)
		});
	}

	function seedFromActive() {
		showErrors = false;
		confirmDiscardOpen = false;
		localArtists = {};
		if (activeGroup && activeGroup.rules.length > 0) {
			match = activeGroup.match;
			rows = activeGroup.rules.map((rule) => {
				rowSeq += 1;
				return { id: `init-${rowSeq}`, rule: { ...rule } };
			});
		} else {
			match = 'all';
			rowSeq += 1;
			rows = [{ id: `init-${rowSeq}`, rule: defaultRuleForField('rating') }];
		}
		openedSnapshot = snapshot(match, rows);
	}

	$effect(() => {
		if (open && !wasOpen) {
			wasOpen = true;
			untrack(() => seedFromActive());
		} else if (!open && wasOpen) {
			wasOpen = false;
			confirmDiscardOpen = false;
		}
	});

	const invalidCount = $derived(
		rows.reduce((count, row) => count + (validateRule(row.rule) ? 1 : 0), 0)
	);
	const validDraftGroup = $derived<AnyRuleGroup | null>(
		rows.length > 0 && invalidCount === 0
			? ({ match, rules: rows.map((row) => normalizeRule(row.rule)) } as AnyRuleGroup)
			: null
	);
	const draftRuleJson = $derived(validDraftGroup ? serializeRuleGroup(validDraftGroup) : null);
	const dirty = $derived(open && snapshot(match, rows) !== openedSnapshot);

	$effect(() => {
		if (!open || !draftRuleJson) {
			debouncedRuleGroup = null;
			return;
		}
		const target = draftRuleJson;
		const timer = setTimeout(() => {
			debouncedRuleGroup = target;
		}, COUNT_DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	const trackCountQuery = getLibraryTrackMatchCountQuery(
		() => ({
			...baseTrackParams,
			limit: 1,
			ruleGroup: debouncedRuleGroup ?? undefined
		}),
		() => open && entity === 'tracks' && Boolean(debouncedRuleGroup)
	);
	const albumCountQuery = getLibraryAlbumMatchCountQuery(
		() => ({
			...baseAlbumParams,
			limit: 1,
			ruleGroup: debouncedRuleGroup ?? undefined
		}),
		() => open && entity === 'albums' && Boolean(debouncedRuleGroup)
	);
	const artistCountQuery = getLibraryArtistMatchCountQuery(
		() => ({
			...baseArtistParams,
			limit: 1,
			ruleGroup: debouncedRuleGroup ?? undefined
		}),
		() => open && entity === 'artists' && Boolean(debouncedRuleGroup)
	);
	const countQuery = $derived(
		entity === 'albums'
			? albumCountQuery
			: entity === 'artists'
				? artistCountQuery
				: trackCountQuery
	);

	const singularEntity = $derived(
		entity === 'albums' ? 'album' : entity === 'artists' ? 'artist' : 'track'
	);

	function formatMatchCount(total: number): string {
		return total === 1
			? `1 ${singularEntity} matches`
			: `${total.toLocaleString()} ${entity} match`;
	}

	function handleArtistResolved(artist: ArtistOption) {
		localArtists = { ...localArtists, [artist.id]: artist };
	}

	function handleClear() {
		rows = [];
		showErrors = false;
	}

	function handleRequestClose() {
		if (dirty) {
			confirmDiscardOpen = true;
			return;
		}
		open = false;
	}

	function discardAndClose() {
		confirmDiscardOpen = false;
		open = false;
	}

	function handleApply() {
		if (rows.length === 0) {
			open = false;
			onapply(null, mergedArtists);
			return;
		}
		if (!validDraftGroup) {
			showErrors = true;
			return;
		}
		open = false;
		onapply(validDraftGroup, mergedArtists);
	}

	function handleSaveSmartPlaylist() {
		if (!onSaveSmartPlaylist) return;
		if (!validDraftGroup) {
			showErrors = true;
			return;
		}
		open = false;
		onSaveSmartPlaylist(validDraftGroup as TrackRuleGroup, mergedArtists);
	}
</script>

<Modal
	bind:open
	size="sheet"
	title="Smart filters"
	description="Combine rules to narrow your {entity}."
	onrequestclose={handleRequestClose}
>
	<div class="h-full overflow-y-auto px-4 py-4 md:px-6 md:py-5">
		<RuleGroupEditor
			{entity}
			bind:match
			bind:rows
			minRules={0}
			artistCache={mergedArtists}
			{showErrors}
			onartistresolved={handleArtistResolved}
		/>
	</div>

	{#snippet actions()}
		<div class="flex flex-col gap-3 md:flex-row md:items-center md:justify-between">
			<div
				role="status"
				aria-live="polite"
				class="flex min-h-5 min-w-[11rem] items-center gap-1.5 font-mono text-xs tabular-nums text-muted"
			>
				{#if rows.length === 0}
					<span>No rules active</span>
				{:else if invalidCount > 0}
					<span>Finish highlighted rules</span>
				{:else if countQuery.data !== undefined}
					<span>{formatMatchCount(countQuery.data.total)}</span>
					{#if countQuery.isFetching}
						<LoaderCircle class="size-3.5 animate-spin motion-keep" aria-hidden="true" />
					{/if}
				{:else if countQuery.isError}
					<span>Count unavailable</span>
				{:else}
					<LoaderCircle class="size-3.5 animate-spin motion-keep" aria-hidden="true" />
					<span>Counting {entity}...</span>
				{/if}
			</div>

			<div class="flex flex-wrap items-center justify-end gap-2">
				<Button variant="ghost" size="md" disabled={rows.length === 0} onclick={handleClear}>
					Clear
				</Button>
				<Button variant="ghost" size="md" onclick={handleRequestClose}>Cancel</Button>
				{#if onSaveSmartPlaylist}
					<Button
						variant="outline"
						size="md"
						disabled={rows.length === 0}
						class="max-sm:order-last max-sm:w-full"
						onclick={handleSaveSmartPlaylist}
					>
						Save as smart playlist
					</Button>
				{/if}
				<Button variant="primary" size="md" onclick={handleApply}>Apply</Button>
			</div>
		</div>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={confirmDiscardOpen}
	title="Discard unsaved filter changes?"
	message="Your edits to these rules have not been applied yet."
	tone="danger"
	paper={false}
	focusTitle
	cancelLabel="Keep editing"
	confirmLabel="Discard"
	onconfirm={discardAndClose}
/>
