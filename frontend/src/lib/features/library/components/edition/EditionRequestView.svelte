<script lang="ts">
	import { tick, untrack } from 'svelte';
	import { ChevronLeft, ExternalLink } from 'lucide-svelte';
	import { coverPath } from '$lib/api/covers';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { formatDuration } from '$lib/utils/formatting';
	import Modal from '$lib/ui/Modal.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import {
		getAlbumEditionsQuery,
		getEditionTracksQuery
	} from '$lib/features/library/queries/EditionQueries.svelte';
	import EditionList from './EditionList.svelte';
	import EditionListSkeleton from './EditionListSkeleton.svelte';
	import EditionDetailSkeleton from './EditionDetailSkeleton.svelte';
	import type { EditionRequestPick } from './editionSheetState.svelte';
	import { editionFactsLine, editionName, failureSentence } from './editionCopy';
	import { buildRequestGroups, factsOfEdition, filterEditionGroups } from './editionSheetHelpers';

	interface Props {
		open: boolean;
		groupMbid: string;
		request: EditionRequestPick;
		onclose?: (movedTo: string | null) => void;
	}

	let { open = $bindable(false), groupMbid, request, onclose }: Props = $props();

	const userId = () => authStore.user?.id;

	let selected = $state<string | null>(null);
	let step = $state<'list' | 'detail'>('list');
	let filter = $state('');
	let actionError = $state<string | null>(null);

	let wasOpen = false;
	$effect(() => {
		const isOpen = open;
		if (isOpen && !wasOpen) untrack(reset);
		wasOpen = isOpen;
	});

	function reset(): void {
		selected = request.picked || request.requested ? request.release : null;
		step = 'list';
		filter = '';
		actionError = null;
	}

	const editionsQuery = getAlbumEditionsQuery(
		userId,
		() => groupMbid,
		() => open && Boolean(groupMbid)
	);
	const editions = $derived(editionsQuery.data?.items ?? []);
	const editionByRelease = $derived(new Map(editions.map((item) => [item.release_mbid, item])));
	const groups = $derived(buildRequestGroups(editions, request));
	const filtered = $derived(filterEditionGroups(groups, filter, selected));

	// For a pending live request with no pinned release yet, start on the first
	// preference-sorted edition once the list arrives.
	$effect(() => {
		if (open && request.requested && !selected && editions.length > 0) {
			selected = editions[0].release_mbid;
		}
	});

	const pickTracksQuery = getEditionTracksQuery(
		userId,
		() => groupMbid,
		() => selected,
		() => open
	);
	const canPick = $derived(
		Boolean(!request.locked && selected && (selected !== request.release || !request.picked))
	);
	const canUseAnyEdition = $derived(
		Boolean(
			!request.locked &&
			!request.requested &&
			(selected === null || (request.picked && selected === request.release && request.clear))
		)
	);
	const showRequestAction = $derived(canPick || canUseAnyEdition);

	// On a phone the detail replaces the list, so focus moves to its heading.
	async function focusDetail(): Promise<void> {
		if (!window.matchMedia('(max-width: 767px)').matches) return;
		await tick();
		const heading = document.getElementById('edition-detail-title');
		(heading ?? document.getElementById('edition-selected'))?.focus();
	}

	function select(release: string): void {
		selected = release;
		actionError = null;
		step = 'detail';
		void focusDetail();
	}

	function selectAnyEdition(): void {
		selected = null;
		actionError = null;
		step = 'detail';
		void focusDetail();
	}

	function finish(): void {
		open = false;
		onclose?.(null);
	}

	function useAnyEdition(): void {
		request.clear?.();
		finish();
	}

	async function pickEdition(): Promise<void> {
		const release = selected;
		if (!release) return;
		actionError = null;
		try {
			await request.pick(release);
			finish();
		} catch (error) {
			actionError = failureSentence(error, "This edition couldn't be chosen.");
		}
	}
</script>

<Modal
	bind:open
	size="sheet"
	title="Edition of {request.albumTitle}"
	description="Automatic matching picks the best copy. Pin only for a specific tracklist or remaster."
	onclose={finish}
>
	<div
		class="grid flex-1 md:h-full md:min-h-0 md:grid-cols-[minmax(0,2fr)_minmax(0,3fr)] md:divide-x md:divide-line"
	>
		<div
			class="flex-col gap-4 px-4 py-4 md:flex md:overflow-y-auto md:px-6 {step === 'detail'
				? 'hidden'
				: 'flex'}"
			aria-label="Editions"
			role="region"
		>
			{#if !request.requested}
				<button
					type="button"
					class="w-full rounded-box text-left transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus motion-reduce:transition-none {selected ===
					null
						? 'border-2 border-primary bg-selected p-[11px]'
						: 'border border-line bg-base-200 p-3 hover:border-edge'}"
					aria-pressed={selected === null}
					onclick={selectAnyEdition}
				>
					<span class="flex flex-wrap items-center justify-between gap-2">
						<span class="text-sm font-semibold">Any edition (best match)</span>
						{#if selected === null}
							<StatusChip tone="action" size="xs">Default</StatusChip>
						{/if}
					</span>
					<span class="mt-0.5 block text-xs text-muted">Best official copy of this album</span>
				</button>
			{/if}
			<QueryBoundary query={editionsQuery} what="this album's editions">
				{#snippet loading()}<EditionListSkeleton />{/snippet}
				<EditionList
					groups={filtered.visibleGroups}
					{selected}
					bind:filter
					showFilter={filtered.allRows.length > 6}
					onselect={select}
					currentLabel={request.requested ? 'Requested' : 'Pinned'}
				/>
			</QueryBoundary>
		</div>

		<div
			id="edition-selected"
			class="flex-col gap-4 px-4 py-4 md:flex md:overflow-y-auto md:px-6 {step === 'list'
				? 'hidden'
				: 'flex'}"
			aria-label="Selected edition"
			role="region"
			tabindex="-1"
		>
			<Button
				variant="ghost"
				size="sm"
				icon={ChevronLeft}
				class="-ml-2 self-start md:hidden"
				onclick={() => (step = 'list')}
			>
				All editions
			</Button>
			{#if selected === null && !request.requested}
				<header class="space-y-1">
					<h3 id="edition-detail-title" class="text-lg font-bold" tabindex="-1">
						Any edition (best match)
					</h3>
					<p class="font-mono text-xs text-muted">
						Default<span aria-hidden="true">&nbsp;·&nbsp;</span>All official editions of
						{request.albumTitle}
					</p>
				</header>
				<p class="text-sm text-muted">
					DroppedNeedle searches across official releases and picks the highest-quality complete
					copy matching your download settings.
				</p>
				{#if showRequestAction}
					<div class="hidden flex-wrap items-center gap-3 md:flex">
						{@render pickAction()}
					</div>
				{/if}
			{:else if selected}
				{@const facts = factsOfEdition(editionByRelease, selected)}
				{@const link = outsideLink(`https://musicbrainz.org/release/${selected}`)}
				<header class="flex items-start gap-4">
					<AlbumImage
						customUrl={coverPath('release', selected, 250)}
						alt=""
						size="full"
						className="h-20 w-20 shrink-0 rounded-box"
						retryOnError={false}
					/>
					<div class="min-w-0">
						<h3 id="edition-detail-title" class="text-lg font-bold" tabindex="-1">
							{editionName(facts ?? {})}
						</h3>
						{#if facts}
							<p class="font-mono text-xs text-muted tabular-nums">{editionFactsLine(facts)}</p>
						{/if}
						{#if link}
							<a
								class="link inline-flex items-center gap-1 text-xs text-muted"
								href={link}
								target="_blank"
								rel="noreferrer"
							>
								Open in MusicBrainz <ExternalLink class="h-3 w-3" aria-hidden="true" />
							</a>
						{/if}
					</div>
				</header>
				<QueryBoundary query={pickTracksQuery} what="this edition's tracks">
					{#snippet loading()}<EditionDetailSkeleton />{/snippet}
					{#snippet children(info)}
						{@const discs = new Set(info.tracks.map((track) => track.disc_number)).size}
						<ol class="flex flex-col text-sm" aria-label="Tracks">
							{#each info.tracks as track (`${track.disc_number}-${track.position}`)}
								<li class="flex items-baseline gap-3 border-b border-line py-1.5">
									<span class="w-8 shrink-0 text-right font-mono text-muted tabular-nums">
										{discs > 1 ? `${track.disc_number}-${track.position}` : track.position}
									</span>
									<span class="min-w-0 flex-1 truncate">{track.title}</span>
									<span class="shrink-0 font-mono text-muted tabular-nums">
										{formatDuration(track.length)}
									</span>
								</li>
							{/each}
						</ol>
					{/snippet}
				</QueryBoundary>
				{#if showRequestAction}
					<div class="hidden flex-wrap items-center gap-3 md:flex">
						{@render pickAction()}
					</div>
				{/if}
				{#if actionError}<p class="text-sm text-error" role="alert">{actionError}</p>{/if}
			{/if}
		</div>
	</div>

	{#snippet actions()}
		<div class="flex items-center gap-2">
			<div class="flex min-w-0 flex-1 flex-wrap items-center gap-2 md:hidden">
				{#if step === 'detail' && showRequestAction}
					{@render pickAction()}
				{/if}
			</div>
			<Button size="sm" class="ml-auto" onclick={finish}>Done</Button>
		</div>
	{/snippet}
</Modal>

{#snippet pickAction()}
	{#if selected === null && !request.requested}
		<Button variant="primary" size="sm" onclick={useAnyEdition}>Use any edition</Button>
	{:else if canPick}
		<AsyncButton variant="primary" size="sm" onclick={pickEdition}>
			{request.requested ? 'Switch to this edition' : 'Pin this edition'}
		</AsyncButton>
	{:else if canUseAnyEdition}
		<Button variant="outline" size="sm" onclick={useAnyEdition}>Use any edition</Button>
	{/if}
{/snippet}
