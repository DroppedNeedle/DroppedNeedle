<!--
	Playlist owner's album match sheet: wraps AlbumMatchModal with Spotify
	album vs single-song scope, and a reset action for manual matches.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import AlbumMatchModal from '$lib/features/album/components/AlbumMatchModal.svelte';
	import { getResolveAlbumMbidQuery } from '$lib/features/album/queries/AlbumQueries.svelte';
	import {
		createClearPlaylistAlbumMatchMutation,
		createMatchPlaylistAlbumMutation
	} from '$lib/features/playlists/queries/PlaylistV3Mutations.svelte';
	import Button from '$lib/ui/Button.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import { toastStore } from '$lib/stores/toast';

	interface Props {
		playlistId: string;
		entryId: string;
		trackName: string;
		artistName: string;
		albumName?: string | null;
		spotifyAlbumId?: string | null;
		spotifyAlbumSongs?: number;
		spotifyAlbumCompilation?: boolean;
		spotifyAlbumOverride?: boolean;
		manualMatch?: boolean;
		onclose: () => void;
	}

	let {
		playlistId,
		entryId,
		trackName,
		artistName,
		albumName = null,
		spotifyAlbumId = null,
		spotifyAlbumSongs = 0,
		spotifyAlbumCompilation = false,
		spotifyAlbumOverride = false,
		manualMatch = false,
		onclose
	}: Props = $props();

	let scope = $state<'album' | 'entry'>(
		untrack(() => (spotifyAlbumId ? (spotifyAlbumCompilation ? 'entry' : 'album') : 'entry'))
	);
	const matchMutation = createMatchPlaylistAlbumMutation();
	const clearMutation = createClearPlaylistAlbumMatchMutation();
	const pending = $derived(matchMutation.isPending || clearMutation.isPending);

	const scopeOptions = $derived([
		{
			value: 'album' as const,
			label: `This Spotify album (${spotifyAlbumSongs} ${spotifyAlbumSongs === 1 ? 'song' : 'songs'})`
		},
		{ value: 'entry' as const, label: 'Only this song' }
	]);
	const scopeHelper = $derived(
		scope === 'entry'
			? 'Changes only this song on this playlist.'
			: spotifyAlbumCompilation
				? 'Applies to this Spotify album in your playlists; compilation albums are not saved to your account.'
				: 'Saved to your account and reused across your playlists, imports and sync.'
	);
	const description = $derived(`${trackName} · ${artistName}`);
	const resetLabel = $derived(
		spotifyAlbumOverride
			? 'Reset this Spotify album to automatic match'
			: 'Reset this song to automatic match'
	);
	const errorMessage = $derived(
		matchMutation.isError
			? matchMutation.error instanceof Error && matchMutation.error.message
				? matchMutation.error.message
				: 'Match failed'
			: clearMutation.isError
				? clearMutation.error instanceof Error && clearMutation.error.message
					? clearMutation.error.message
					: 'Could not reset the match'
				: null
	);

	async function pickMbid(releaseGroupMbid: string) {
		if (pending) return;
		try {
			const result = await matchMutation.mutateAsync({
				playlistId,
				entryId,
				releaseGroupMbid,
				scope
			});
			toastStore.show({
				message: result.album_name ? `Matched to ${result.album_name}.` : 'Album matched.',
				type: 'success'
			});
			onclose();
		} catch {
			// the modal shows the failure inline; keep it open to retry
		}
	}

	async function clearMatch() {
		if (pending) return;
		try {
			await clearMutation.mutateAsync({ playlistId, entryId });
			toastStore.show({ message: 'Reset to automatic match.', type: 'success' });
			onclose();
		} catch {
			// the modal shows the failure inline; keep it open to retry
		}
	}
</script>

{#snippet scopeControl()}
	<div class="space-y-1.5">
		<SegmentedChoice
			label="Match scope"
			options={scopeOptions}
			bind:value={scope}
			disabled={pending}
		/>
		<p class="text-xs text-muted">{scopeHelper}</p>
	</div>
{/snippet}

{#snippet resetFooter()}
	<div class="flex flex-wrap items-center justify-between gap-2">
		<Button
			variant="outline"
			size="sm"
			loading={clearMutation.isPending}
			loadingLabel="Resetting..."
			disabled={pending}
			onclick={() => void clearMatch()}
		>
			{resetLabel}
		</Button>
	</div>
{/snippet}

<AlbumMatchModal
	title="Match to an album"
	{description}
	search={albumName || trackName}
	artist={artistName}
	createResolveQuery={(getInput) => getResolveAlbumMbidQuery(getInput)}
	onpick={pickMbid}
	{pending}
	pendingLabel={clearMutation.isPending ? 'Resetting match...' : 'Saving match...'}
	error={errorMessage}
	{onclose}
	scopeControl={spotifyAlbumId ? scopeControl : undefined}
	footer={manualMatch ? resetFooter : undefined}
/>
