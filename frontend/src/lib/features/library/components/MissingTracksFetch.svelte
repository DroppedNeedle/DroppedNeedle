<!--
	"Get missing tracks" for every album the Missing tracks filter lists, for
	curators. It reads the whole list first and asks before it starts, with
	how many albums and tracks; then each album gets a download of its own
	for its missing tracks alone (owned tracks are not upgraded), one album
	at a time on the server, with progress here while it runs.
-->
<script lang="ts">
	import { Download } from 'lucide-svelte';
	import type { LibraryV3AlbumsParams } from '$lib/features/library/queries/LibraryQueryKeyFactory';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import {
		MOST_ALBUMS,
		createFetchMissingTracksMutation,
		getMissingTracksProgressQuery,
		listedAlbums,
		missingOf,
		missingTracksLive
	} from '$lib/features/library/queries/MissingTracksQueries.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';

	interface Props {
		/** The album list's filters, Missing tracks on. */
		params: LibraryV3AlbumsParams;
	}

	let { params }: Props = $props();

	let reading = $state(false);
	let picked = $state.raw<{ albums: AlbumView[]; more: boolean } | null>(null);
	let jobId = $state<string | null>(null);

	const fetchMutation = createFetchMissingTracksMutation();
	const progressQuery = getMissingTracksProgressQuery(() => jobId);
	const progress = $derived(progressQuery.data);
	const live = $derived(missingTracksLive(progress) || fetchMutation.isPending);
	const tracks = $derived(picked?.albums.reduce((sum, album) => sum + missingOf(album), 0) ?? 0);
	const counts = $derived.by(() => {
		const by = { started: 0, already_in_progress: 0, already_complete: 0, failed: 0 };
		for (const result of progress?.results ?? []) by[result.status] += 1;
		return by;
	});

	const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
	const summary = $derived.by(() => {
		if (!progress) return '';
		const parts = progress.results.length
			? [
					`${plural(counts.started, 'album')} asked for`,
					...(counts.already_in_progress
						? [`${counts.already_in_progress} already downloading`]
						: []),
					...(counts.already_complete ? [`${counts.already_complete} complete now`] : []),
					...(counts.failed ? [`${counts.failed} couldn't be asked for`] : [])
				]
			: [`${plural(progress.total, 'album')} asked for`];
		return `${parts.join(', ')}.${progress.message ? ` ${progress.message}` : ''}`;
	});

	async function read() {
		reading = true;
		try {
			const listed = await listedAlbums(params);
			picked = {
				albums: listed.albums.filter((album) => album.release_group_mbid),
				more: listed.more
			};
		} catch (error) {
			toastStore.fromError(error, "Couldn't read the albums missing tracks");
		} finally {
			reading = false;
		}
	}

	async function start() {
		if (!picked) return;
		const queued = await fetchMutation.mutateAsync(picked.albums);
		jobId = queued.job_id;
		picked = null;
	}
</script>

<div class="mb-3 flex flex-wrap items-center gap-x-3 gap-y-2">
	<Button
		variant="outline"
		size="sm"
		icon={Download}
		loading={reading}
		disabled={reading || live}
		onclick={read}
	>
		Get missing tracks
	</Button>
	{#if progress && missingTracksLive(progress)}
		<p class="text-sm text-muted" role="status">
			Asking for missing tracks: {progress.processed} of {plural(progress.total, 'album')}
		</p>
	{:else if progress?.state === 'done' || progress?.state === 'failed'}
		<p class="text-sm text-muted" role="status">
			{summary}
		</p>
	{/if}
</div>

<ConfirmDialog
	open={picked !== null}
	title="Get the missing tracks?"
	message={picked && picked.albums.length > 0
		? `Asks for ${plural(tracks, 'missing track')} on ${plural(picked.albums.length, 'album')}, each in a download of its own. Tracks you have are not upgraded.${picked.more ? ` This takes the first ${MOST_ALBUMS}; press again later for the rest.` : ''}`
		: 'No album here is missing tracks.'}
	confirmLabel="Get missing tracks"
	icon={Download}
	canConfirm={!!picked && picked.albums.length > 0}
	onconfirm={start}
	oncancel={() => (picked = null)}
/>
