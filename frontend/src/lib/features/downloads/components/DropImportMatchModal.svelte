<script lang="ts">
	import {
		createMatchHeldMutation,
		getHeldResolveMbidQuery
	} from '$lib/features/downloads/queries/HeldQueries.svelte';
	import AlbumMatchModal from '$lib/features/album/components/AlbumMatchModal.svelte';

	// Curators pick the album a held entry's files belong to; the app pairs them.
	interface Props {
		entryId: number;
		/** The upload's or album's name, shown under the title. */
		name?: string;
		/** What the search starts with. */
		search: string;
		/** Known artist name, pre-seeding "Browse by artist". */
		artist?: string | null;
		fileCount: number;
		/** The album the entry is held under, refreshed after the match. */
		releaseGroupMbid?: string | null;
		onclose: () => void;
	}

	let {
		entryId,
		name,
		search,
		artist = null,
		fileCount,
		releaseGroupMbid = null,
		onclose
	}: Props = $props();

	const match = createMatchHeldMutation();

	const label = $derived(`${name || search} · ${fileCount} file${fileCount === 1 ? '' : 's'}`);
	const matchError = $derived(
		match.error instanceof Error && match.error.message ? match.error.message : 'Match failed'
	);

	async function pickMbid(mbid: string) {
		if (match.isPending) return;
		try {
			await match.mutateAsync({
				entryId,
				matchMbid: mbid,
				releaseGroupMbid
			});
			onclose();
		} catch {
			// the modal shows the failure inline; keep it open to retry
		}
	}
</script>

<AlbumMatchModal
	{search}
	{artist}
	{fileCount}
	description={label}
	createResolveQuery={(getInput) => getHeldResolveMbidQuery(getInput)}
	onpick={pickMbid}
	pending={match.isPending}
	pendingLabel="Importing your files..."
	error={match.isError ? matchError : null}
	{onclose}
/>
