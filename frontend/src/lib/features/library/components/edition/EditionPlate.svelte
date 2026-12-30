<!--
	The edition plate on a library album's page: which edition the copy is,
	who picked it, how many of its tracks the files hold and whether its
	folder keeps its own tags. Under it, for everyone, why a best guess or a
	missing match is what it is; for curators, the review waiting on them,
	and for everyone else a "Looks wrong" button. For curators the plate
	opens the edition sheet, as `?edition=choose` in the address does; with
	`from` (Check albums or Downloads) the sheet goes back there when it
	closes. With `request` and no copies it names the edition a request
	gets, and opens the sheet to pick another until the download starts.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ChevronRight, Flag, Hand, X } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createImportHeldMutation } from '$lib/features/downloads/queries/HeldQueries.svelte';
	import { getLibraryAlbumDetailQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import {
		createMarkLooksWrongMutation,
		getAlbumEditionStatusQuery,
		getAlbumEditionsQuery,
		getEditionPlanQuery
	} from '$lib/features/library/queries/EditionQueries.svelte';
	import { albumHref } from '$lib/utils/entityRoutes';
	import EditionDisc from './EditionDisc.svelte';
	import type EditionSheetType from './EditionSheet.svelte';
	import {
		editionFactsLine,
		editionName,
		failureRefusal,
		moreCopies,
		plateCopy,
		type PlateCopy
	} from './editionCopy';
	import type { EditionRequestPick } from './editionSheetState.svelte';

	interface Props {
		/** The album's library copies; the plate shows the first. */
		copies: AlbumView[];
		/** The release group the page shows, empty on a local album's page. */
		groupMbid?: string;
		/** The edition a request gets, on the page of an album with no copies. */
		request?: EditionRequestPick;
		/** Fired when an immediate join retires the open copy into a surviving copy. */
		oncopychange?: (survivorAlbumId: string) => void;
		/** Opens the manual Merge dialog for admins from a blocked-join callout. */
		onmerge?: () => void;
		/** Opens the single-album Organize modal for admins from Next steps on a manual folder. */
		onorganizefiles?: (albumId: string) => void;
		/** Optional override for lazy-loading EditionSheet (used by browser tests). */
		loadSheet?: () => Promise<typeof EditionSheetType>;
	}

	let {
		copies,
		groupMbid = '',
		request,
		oncopychange,
		onmerge,
		onorganizefiles,
		loadSheet
	}: Props = $props();

	const userId = () => authStore.user?.id;
	const copy = $derived(copies[0]);
	const statusQuery = getAlbumEditionStatusQuery(userId, () => copy?.id ?? '');
	const status = $derived(statusQuery.data?.album_id === copy?.id ? statusQuery.data : undefined);
	// The same plan, under the same key, as the sheet's current edition, so
	// the page and the sheet never disagree.
	const planQuery = getEditionPlanQuery(
		userId,
		() => copy?.id ?? '',
		() => null,
		() => status?.edition_kind === 'release'
	);
	const plan = $derived(
		planQuery.data && planQuery.data.release_mbid === status?.release_mbid ? planQuery.data : null
	);
	const lines = $derived(status ? plateCopy(status, plan, copy?.track_count ?? 0) : null);
	const canEdit = $derived(authStore.isTrusted);

	// No copies: the edition a request gets, named from the album's editions.
	// Fetch lazily: only when an edition is explicitly pinned or the sheet is open.
	let sheetOpen = $state(false);
	let sheetMounted = $state(false);
	type EditionSheetComponent = typeof EditionSheetType;
	let EditionSheetComp = $state.raw<EditionSheetComponent | null>(null);

	$effect(() => {
		if (!sheetOpen || EditionSheetComp) return;
		let cancelled = false;
		const loader = loadSheet ?? (() => import('./EditionSheet.svelte').then((mod) => mod.default));
		void loader()
			.then((comp) => {
				if (!cancelled) EditionSheetComp = comp as EditionSheetComponent;
			})
			.catch((error: unknown) => {
				if (cancelled) return;
				sheetOpen = false;
				sheetMounted = false;
				toastStore.fromError(error, 'Could not load the edition sheet. Try again.');
			});
		return () => {
			cancelled = true;
		};
	});
	const wanted = $derived(!copy && request ? request : null);
	const editionsQuery = getAlbumEditionsQuery(
		userId,
		() => groupMbid,
		() => Boolean(wanted && ((wanted.picked && wanted.release) || sheetOpen))
	);
	const wantedEdition = $derived(
		wanted?.release
			? (editionsQuery.data?.items.find((item) => item.release_mbid === wanted.release) ?? null)
			: null
	);
	const wantedLines = $derived.by(() => {
		if (!wanted) return null;
		const canChange = canEdit && !wanted.locked;
		if (!wanted.picked) {
			return {
				name: 'Any edition',
				chip: wanted.locked ? 'Downloading' : null,
				subtitle: 'Best available copy',
				facts: '',
				canChange,
				label: `Any edition. Best available copy.${canChange ? ' Change edition' : ''}`
			};
		}
		const facts = wantedEdition
			? {
					title: wantedEdition.title,
					disambiguation: wantedEdition.disambiguation,
					date: wantedEdition.date,
					country: wantedEdition.country,
					formats: wantedEdition.media_formats,
					track_count: wantedEdition.track_count
				}
			: null;
		const name = facts ? editionName(facts) : 'Edition';
		const chip = wanted.locked ? 'Downloading' : 'Pinned';
		return {
			name,
			chip,
			subtitle: '',
			facts: facts ? editionFactsLine(facts) : '',
			canChange,
			label: `${wanted.locked ? 'Downloading' : 'Pinned edition'}: ${name}.${canChange ? ' Change edition' : ''}`
		};
	});

	let sheetCopies = $state.raw<AlbumView[]>([]);

	// The sheet keeps the copies it opened with: a choice can move the copy
	// off this page while the sheet still shows what happened.
	function openSheet(): void {
		sheetCopies = copies;
		sheetMounted = true;
		sheetOpen = true;
	}

	// Where the sheet goes back to when it closes: a Check albums list at
	// the next album, or Downloads, where a held better copy waits.
	const LISTS = ['unconfirmed', 'unmatched', 'looks_wrong'];
	let back = $state<{ label: string; href: string } | null>(null);
	let heldRetry = $state<{ entryId: number; fileIds: number[] } | null>(null);

	function readReturn(params: URLSearchParams): void {
		const from = params.get('from') ?? '';
		if (LISTS.includes(from)) {
			const next = params.get('next');
			const query = new URLSearchParams([
				...(from !== 'unconfirmed' ? [['view', from]] : []),
				...(next ? [['focus', next]] : [])
			]).toString();
			back = { label: 'Back to Check albums', href: `/library/review${query ? `?${query}` : ''}` };
		} else if (from === 'downloads') {
			back = { label: 'Back to Downloads', href: '/downloads' };
			const entryId = Number(params.get('held'));
			const fileIds = (params.get('files') ?? '')
				.split(',')
				.map(Number)
				.filter((id) => Number.isInteger(id) && id > 0);
			heldRetry =
				Number.isInteger(entryId) && entryId > 0 && fileIds.length ? { entryId, fileIds } : null;
		}
	}

	let askedToChoose = false;
	$effect(() => {
		if (askedToChoose || !canEdit || !copy) return;
		if (page.url.searchParams.get('edition') !== 'choose') return;
		askedToChoose = true;
		readReturn(page.url.searchParams);
		openSheet();
		// Taken from the address once used, so a reload or a later redirect
		// does not open the sheet again.
		const url = new URL(page.url);
		for (const key of ['edition', 'from', 'next', 'held', 'files']) url.searchParams.delete(key);
		void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
	});

	// A better copy held for this album's check goes in as soon as a person
	// settles the edition, instead of at the held list's next pass.
	const importHeld = createImportHeldMutation();
	function settled(): void {
		const retry = heldRetry;
		if (!retry) return;
		heldRetry = null;
		importHeld.mutate({ entryId: retry.entryId, fileIds: retry.fileIds });
	}

	function closed(movedTo: string | null): void {
		const to = back;
		back = null;
		heldRetry = null;
		if (to) void goto(withBasePath(to.href));
		else if (movedTo) void goto(albumHref(movedTo));
	}

	// "Looks wrong": anyone who cannot change the edition can say so.
	const markWrong = createMarkLooksWrongMutation();
	async function toggleLooksWrong(): Promise<void> {
		if (!copy || !status) return;
		const looksWrong = !status.looks_wrong;
		try {
			await markWrong.mutateAsync({ userId: userId(), localId: copy.id, looksWrong });
			toastStore.show({
				message: looksWrong ? 'Thanks. A curator will check it.' : 'Mark taken back.',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, "The mark couldn't be saved.", {
				message: failureRefusal(error)
			});
		}
	}

	// Why a guess, or no match, is what it is: shown to everyone.
	const reason = $derived(
		status && (status.state === 'unconfirmed' || status.state === 'unmatched')
			? status.reason.message
			: null
	);
	// The open review of the copy, from its library detail.
	const detailQuery = getLibraryAlbumDetailQuery(() => (canEdit ? (copy?.id ?? '') : ''));
	const reviewId = $derived(
		detailQuery.data?.id === copy?.id ? (detailQuery.data?.pending_review_id ?? null) : null
	);
</script>

{#if wanted && wantedLines}
	{#if wanted.picked && editionsQuery.isPending && wanted.release}
		<div
			class="flex w-full max-w-xl items-center gap-3 rounded-box border border-line bg-base-200 p-3"
			aria-hidden="true"
		>
			<div class="skeleton h-10 w-10 shrink-0 rounded-full"></div>
			<div class="flex-1 space-y-1.5">
				<div class="skeleton h-4 w-1/2"></div>
				<div class="skeleton h-3 w-3/4"></div>
			</div>
		</div>
	{:else if wantedLines.canChange && wanted.picked && !wanted.requested && wanted.clear}
		<div
			class="flex w-full max-w-xl items-center gap-2 rounded-box border border-line bg-base-200 p-3 transition-colors hover:border-edge motion-reduce:transition-none"
		>
			<button
				type="button"
				class="flex min-w-0 flex-1 items-center gap-3 rounded-field text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus"
				aria-label={wantedLines.label}
				onclick={openSheet}
			>
				{@render wantedBody(wantedLines)}
			</button>
			<IconButton
				variant="ghost"
				size="sm"
				icon={X}
				label="Clear edition pin"
				class="shrink-0 max-sm:min-h-11 max-sm:min-w-11"
				onclick={wanted.clear}
			/>
		</div>
	{:else if wantedLines.canChange}
		<button
			type="button"
			class="flex w-full max-w-xl items-center gap-3 rounded-box border border-line bg-base-200 p-3 text-left transition-colors hover:border-edge focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus motion-reduce:transition-none"
			aria-label={wantedLines.label}
			onclick={openSheet}
		>
			{@render wantedBody(wantedLines)}
		</button>
	{:else}
		<div
			class="flex w-full max-w-xl items-center gap-3 rounded-box border border-line bg-base-200 p-3"
			role="group"
			aria-label={wantedLines.label}
		>
			{@render wantedBody(wantedLines)}
		</div>
	{/if}
{:else if !copy}
	<!-- The copy left this page; only the sheet stays until it closes. -->
{:else if statusQuery.isPending && !status}
	<div
		class="flex w-full max-w-xl items-center gap-3 rounded-box border border-line bg-base-200 p-3"
		aria-hidden="true"
	>
		<div class="skeleton h-10 w-10 shrink-0 rounded-full"></div>
		<div class="flex-1 space-y-1.5">
			<div class="skeleton h-4 w-1/2"></div>
			<div class="skeleton h-3 w-3/4"></div>
		</div>
	</div>
{:else if statusQuery.isError && !status}
	<p class="flex items-center gap-2 text-sm text-muted">
		The album's edition couldn't be loaded.
		<Button variant="ghost" size="xs" class="max-sm:min-h-11" onclick={() => statusQuery.refetch()}>
			Retry
		</Button>
	</p>
{:else if lines}
	{@render plate(lines)}
	{#if reason || (canEdit && reviewId) || (!canEdit && status)}
		<div class="mt-2 flex max-w-xl flex-wrap items-center gap-x-3 gap-y-1 text-sm">
			{#if reason}
				<p class="text-muted">{reason}</p>
			{/if}
			{#if canEdit && reviewId}
				<a
					class="link link-warning text-sm"
					href={withBasePath(`/library/review?review=${encodeURIComponent(reviewId)}`)}
				>
					Needs you: open its review
				</a>
			{/if}
			{#if !canEdit && status}
				<Button
					variant="ghost"
					size="xs"
					class="max-sm:min-h-11"
					icon={Flag}
					aria-pressed={status.looks_wrong}
					loading={markWrong.isPending}
					onclick={() => void toggleLooksWrong()}
				>
					{status.looks_wrong ? 'Marked as wrong' : 'Looks wrong'}
				</Button>
			{/if}
		</div>
	{/if}
{/if}

{#snippet plate(plateLines: PlateCopy)}
	{#if canEdit}
		<button
			type="button"
			class="flex w-full max-w-xl cursor-pointer items-center gap-3 rounded-box border border-line bg-base-200 p-3 text-left transition-colors hover:border-edge focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus motion-reduce:transition-none"
			aria-label={plateLines.label}
			onclick={openSheet}
		>
			{@render body(plateLines)}
		</button>
	{:else}
		<div
			class="flex w-full max-w-xl items-center gap-3 rounded-box border border-line bg-base-200 p-3"
			role="group"
			aria-label={plateLines.label.replace(/ (Change|Choose) edition$/, '')}
		>
			{@render body(plateLines)}
		</div>
	{/if}
{/snippet}

{#snippet wantedBody(wantedCopy: NonNullable<typeof wantedLines>)}
	<EditionDisc fill={0} tone="busy" spinning={false} />
	<span class="min-w-0 flex-1">
		<span class="flex flex-wrap items-center gap-x-2 gap-y-0.5">
			<span class="min-w-0 font-semibold break-words">{wantedCopy.name}</span>
			{#if wantedCopy.chip}
				<StatusChip tone="action" size="xs">{wantedCopy.chip}</StatusChip>
			{/if}
		</span>
		{#if wantedCopy.subtitle}
			<span class="block text-xs text-muted">{wantedCopy.subtitle}</span>
		{:else if wantedCopy.facts}
			<span class="block font-mono text-xs text-muted tabular-nums">{wantedCopy.facts}</span>
		{/if}
	</span>
	{#if wantedCopy.canChange}
		<span class="flex shrink-0 items-center gap-0.5 text-sm font-medium text-primary">
			Change<ChevronRight class="h-4 w-4" aria-hidden="true" />
		</span>
	{/if}
{/snippet}

{#snippet body(copyLines: NonNullable<typeof lines>)}
	<EditionDisc {...copyLines.disc} />
	<span class="min-w-0 flex-1">
		<span class="flex flex-wrap items-center gap-x-2 gap-y-0.5">
			<span class="min-w-0 font-semibold break-words">{copyLines.line1}</span>
			{#if copyLines.chip}
				<span
					class="inline-flex items-center gap-1 text-xs font-medium {copyLines.chip.kind === 'guess'
						? 'text-warning'
						: 'text-muted'}"
				>
					{#if copyLines.chip.kind === 'yours'}<Hand class="h-3 w-3" aria-hidden="true" />{/if}
					{copyLines.chip.label}
				</span>
			{/if}
		</span>
		<span class="block text-xs text-muted">
			<!-- A warning ("· 15 missing") wraps whole, its dot with it, so no
			     line ends with a dot. -->
			{copyLines.line2}{#each copyLines.warnings as warning (warning)}<wbr /><span
					class="whitespace-nowrap text-warning"
				>
					<span aria-hidden="true">&nbsp;·&nbsp;</span>{warning}
				</span>{/each}
		</span>
		{#if status?.keeps_own_tags}
			<span class="block text-xs text-muted">Folder keeps its own tags</span>
		{/if}
		{#if copies.length > 1}
			<span class="block text-xs text-muted">{moreCopies(copies.length - 1)}</span>
		{/if}
	</span>
	{#if canEdit}
		<span class="flex shrink-0 items-center gap-0.5 self-center text-sm font-medium text-primary">
			{copyLines.action}<ChevronRight class="h-4 w-4" aria-hidden="true" />
		</span>
	{/if}
{/snippet}

{#if EditionSheetComp && sheetMounted && wanted}
	<EditionSheetComp bind:open={sheetOpen} copies={[]} {groupMbid} request={wanted} />
{:else if EditionSheetComp && sheetMounted && sheetCopies.length}
	<EditionSheetComp
		bind:open={sheetOpen}
		copies={sheetCopies}
		{groupMbid}
		onclose={closed}
		backLabel={back?.label ?? null}
		onsettled={settled}
		{oncopychange}
		{onmerge}
		{onorganizefiles}
	/>
{/if}
