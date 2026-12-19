<!--
	My requests: what the person asked for that is still on its way, and
	where each one is, their own even for an admin who sees everyone's.
	Rows (cover, title, a status chip) up to the medium look, 3, 5 or 8 of
	them by rows; tiles from the wide look.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import type { components } from '$lib/api/v3/openapi';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import ShelfRow from '$lib/ui/ShelfRow.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import WidgetShelf from '$lib/ui/WidgetShelf.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { albumHref } from '$lib/utils/entityRoutes';
	import { getMyActiveRequestsQuery } from '../../queries/widgetData.svelte';
	import { customTitle } from '../../state/widgets';
	import type { CustomWidgetProps } from './types';

	type Request = components['schemas']['RequestItem'];
	type Tone = 'neutral' | 'info' | 'success' | 'warning' | 'error';

	let { config, look, rows, perRow }: CustomWidgetProps<'my_requests'> = $props();

	const query = getMyActiveRequestsQuery();

	// The request's state in the Requests page's words.
	const STATUS: Record<Request['status'], { label: string; tone: Tone }> = {
		pending: { label: 'Searching', tone: 'warning' },
		queued: { label: 'Queued', tone: 'warning' },
		downloading: { label: 'Downloading', tone: 'info' },
		awaiting_approval: { label: 'Waiting for approval', tone: 'warning' },
		cancelling: { label: 'Cancelling', tone: 'neutral' },
		cancelled: { label: 'Cancelled', tone: 'neutral' },
		failed: { label: 'Failed', tone: 'error' },
		imported: { label: 'Imported', tone: 'success' },
		incomplete: { label: 'Incomplete', tone: 'warning' },
		rejected: { label: 'Rejected', tone: 'error' }
	};

	const title = (request: Request) =>
		request.request_kind === 'track'
			? (request.track_title ?? request.album_title)
			: request.album_title;
	const albumMbid = (request: Request) =>
		request.request_kind === 'track'
			? (request.track_release_group_mbid ?? request.musicbrainz_id)
			: request.musicbrainz_id;
	const key = (request: Request) =>
		`${request.request_kind}:${request.musicbrainz_id}:${request.track_title ?? ''}`;
</script>

{#snippet status(request: Request)}
	<StatusChip size="xs" tone={STATUS[request.status].tone}>
		{STATUS[request.status].label}
	</StatusChip>
{/snippet}

{#snippet cover(request: Request, size: 'sm' | 'full')}
	<AlbumImage
		mbid={albumMbid(request)}
		customUrl={request.cover_url ?? null}
		alt=""
		{size}
		className="h-full w-full"
	/>
{/snippet}

{#snippet tile(request: Request)}
	<MediaTile title={title(request)} href={albumHref(albumMbid(request))} class="w-full">
		{#snippet art()}{@render cover(request, 'full')}{/snippet}
		{#snippet meta()}{request.artist_name}{/snippet}
		{#snippet footer()}{@render status(request)}{/snippet}
	</MediaTile>
{/snippet}

{#snippet row(request: Request)}
	<ShelfRow
		number={null}
		title={title(request)}
		href={albumHref(albumMbid(request))}
		byline={request.artist_name}
	>
		{#snippet art()}{@render cover(request, 'sm')}{/snippet}
		{#snippet aside()}{@render status(request)}{/snippet}
	</ShelfRow>
{/snippet}

<section>
	<SectionHead title={customTitle(config)} href={withBasePath('/requests')} />
	<QueryBoundary {query} what="your requests">
		{#snippet loading()}
			<div class="skeleton skeleton-shimmer h-28 w-full"></div>
		{/snippet}
		{#snippet empty()}
			<p class="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted">
				No requests on their way.
				<Button variant="caps-link" size="xs" href={withBasePath('/discover')}>Find music</Button>
			</p>
		{/snippet}
		{#snippet children(answer)}
			<WidgetShelf
				items={answer.items}
				{key}
				{look}
				{rows}
				across={perRow}
				listInMedium
				{tile}
				{row}
				label="Your requests"
			/>
		{/snippet}
	</QueryBoundary>
</section>
