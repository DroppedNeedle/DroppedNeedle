<!--
	Songs that would fit a playlist, under its last song, for whoever may edit
	it. Closed until opened, and open or closed stays so on this device; nothing
	is read while closed. The songs come from the playlist's radio: library
	songs that sound like it and popular songs by close artists the library
	lacks, each with its reason, never one the playlist holds or one shown
	already. Add puts a song at the end (one the library lacks goes in missing,
	for the playlist's Request); Hide keeps it out of this playlist's
	suggestions on this device.
-->
<script lang="ts">
	import { ChevronDown, ChevronUp, EyeOff, Play, Plus, RefreshCw } from 'lucide-svelte';
	import type { components } from '$lib/api/v3/openapi';
	import type { PlaylistDetail, TrackData } from '$lib/api/playlists';
	import { getPlaylistSongsQuery } from '$lib/features/discover/queries/DiscoverV3Queries.svelte';
	import { readIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { planTrackToQueueItem } from '$lib/features/player/playback/launchRadio';
	import { withPlayedFrom } from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { createAddPlaylistTracksV3Mutation } from '$lib/features/playlists/queries/PlaylistV3Mutations.svelte';
	import { createUserChoice } from '$lib/stores/userChoice.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';

	type PlanTrack = components['schemas']['RadioPlanTrack'];
	type StationTrack = components['schemas']['StationTrack'];

	interface Props {
		playlist: PlaylistDetail;
	}

	let { playlist }: Props = $props();

	/** Shown at a time. */
	const SHOWN = 10;
	/** The most songs one ask may leave out, as the server takes them. */
	const SENT_MOST = 500;
	const NOT_THIS_MOST = 50;

	const open = createUserChoice<boolean>({
		keyPrefix: 'dn:playlist-suggestions-open',
		fallback: false,
		parse: (raw) => raw === '1',
		serialize: (value) => (value ? '1' : '0')
	});
	/** Per playlist, the songs hidden from its suggestions, newest last. */
	const hiddenChoice = createUserChoice<Record<string, string[]>>({
		keyPrefix: 'dn:playlist-suggestions-hidden',
		fallback: {},
		parse(raw) {
			if (!raw) return {};
			const parsed: unknown = JSON.parse(raw);
			if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
			const out: Record<string, string[]> = {};
			for (const [id, keys] of Object.entries(parsed)) {
				if (Array.isArray(keys)) out[id] = keys.filter((key) => typeof key === 'string');
			}
			return out;
		}
	});
	/** Hidden songs kept per playlist. */
	const HIDDEN_MOST = 200;

	let round = $state(0);
	let shown = $state<StationTrack[]>([]);

	const hidden = $derived(hiddenChoice.value[playlist.id] ?? []);

	/** A song's names: its library copy, its recording, and its artist and title. */
	function keysOf(song: {
		local: string | null | undefined;
		recording: string | null | undefined;
		artist_name: string;
		track_name: string;
	}): string[] {
		return [
			song.local ? `t:${song.local}` : null,
			song.recording ? `r:${song.recording}` : null,
			`n:${song.artist_name}|${song.track_name}`.toLowerCase()
		].filter((key): key is string => key !== null);
	}

	const planKeys = (track: PlanTrack) =>
		keysOf({ local: track.local_file_id, recording: track.recording_mbid, ...track });

	const held = $derived(
		new Set(
			playlist.tracks.flatMap((track) =>
				keysOf({ local: track.library_file_id, recording: track.recording_mbid, ...track })
			)
		)
	);

	const toStation = (track: PlanTrack): StationTrack => ({
		local_track_id: track.local_file_id ?? null,
		recording_mbid: track.recording_mbid ?? null,
		artist_mbid: track.artist_mbid ?? '',
		artist_name: track.artist_name,
		track_name: track.track_name
	});

	const stationTracks = $derived.by((): StationTrack[] => {
		const own = playlist.tracks.map((track) => ({
			local_track_id: track.library_file_id ?? null,
			recording_mbid: track.recording_mbid ?? null,
			artist_mbid: '',
			artist_name: track.artist_name,
			track_name: track.track_name
		}));
		return [...own.slice(-Math.max(0, SENT_MOST - shown.length)), ...shown].slice(-SENT_MOST);
	});

	const songsQuery = getPlaylistSongsQuery(() => ({
		playlistId: playlist.id,
		round,
		stationTracks,
		notThis: hidden
			.filter((key) => key.startsWith('t:'))
			.map((key) => key.slice(2))
			.slice(-NOT_THIS_MOST),
		enabled: open.value
	}));

	const ytConfigured = $derived(!!readIntegrationStatus()?.youtube_api);
	const songs = $derived(
		(songsQuery.data?.tracks ?? [])
			.filter((track) => planKeys(track).every((key) => !held.has(key) && !hidden.includes(key)))
			.slice(0, SHOWN)
	);

	const addMutation = createAddPlaylistTracksV3Mutation();

	function toggle() {
		open.set(!open.value);
	}

	function refresh() {
		shown = [...shown, ...songs.map(toStation)];
		round += 1;
	}

	function hide(track: PlanTrack) {
		const next = [...hidden, planKeys(track)[0]].slice(-HIDDEN_MOST);
		hiddenChoice.set({ ...hiddenChoice.value, [playlist.id]: next });
	}

	function play(track: PlanTrack) {
		const item = planTrackToQueueItem(track, ytConfigured);
		if (!item) return;
		playerStore.playQueue(withPlayedFrom([item], { kind: 'playlist', id: playlist.id }), 0, false);
	}

	function toTrackData(track: PlanTrack): TrackData {
		const local = track.in_library && track.local_file_id ? track.local_file_id : null;
		return {
			track_name: track.track_name,
			artist_name: track.artist_name,
			album_name: track.album_name || 'Unknown Album',
			album_id: track.album_mbid ?? null,
			artist_id: track.artist_mbid || null,
			track_source_id: local,
			cover_url: null,
			source_type: local ? 'local' : '',
			available_sources: null,
			format: track.file_format ?? null,
			track_number: null,
			disc_number: null,
			duration: track.duration_s ?? null,
			plex_rating_key: null,
			recording_mbid: track.recording_mbid ?? null
		};
	}

	async function add(track: PlanTrack) {
		try {
			await addMutation.mutateAsync({ id: playlist.id, tracks: [toTrackData(track)] });
			toastStore.show({ message: `Added ${track.track_name}`, type: 'success' });
		} catch (error) {
			toastStore.fromError(error, `Couldn't add ${track.track_name}`);
		}
	}
</script>

<Card as="section" variant="bordered" padding="sm" aria-label="Suggested songs">
	<div class="flex flex-wrap items-center justify-between gap-2">
		<Button
			variant="ghost"
			size="sm"
			icon={open.value ? ChevronUp : ChevronDown}
			onclick={toggle}
			aria-expanded={open.value}
		>
			Suggested songs
		</Button>
		{#if open.value && songsQuery.isSuccess}
			<Button variant="ghost" size="sm" icon={RefreshCw} onclick={refresh}>Refresh</Button>
		{/if}
	</div>

	{#if open.value}
		{#if songsQuery.isPending}
			<p class="mt-3 text-sm text-muted">Finding songs that fit...</p>
		{:else if songsQuery.isError}
			<p class="mt-3 text-sm text-muted">Couldn't find suggestions just now.</p>
		{:else if songs.length === 0}
			<p class="mt-3 text-sm text-muted">Nothing new to suggest for this playlist.</p>
		{:else}
			<ul class="mt-3 divide-y divide-base-content/10">
				{#each songs as track (planKeys(track)[0])}
					<li class="flex items-center gap-3 py-2">
						<div class="min-w-0 flex-1">
							<p class="truncate text-sm font-medium">{track.track_name}</p>
							<p class="truncate text-xs text-muted">
								{track.artist_name}{track.reason ? ` · ${track.reason.line}` : ''}
							</p>
						</div>
						{#if track.in_library || ytConfigured}
							<IconButton
								label="Play {track.track_name}"
								icon={Play}
								variant="ghost"
								size="sm"
								onclick={() => play(track)}
							/>
						{/if}
						<IconButton
							label="Add {track.track_name}"
							icon={Plus}
							variant="ghost"
							size="sm"
							disabled={addMutation.isPending}
							onclick={() => add(track)}
						/>
						<IconButton
							label="Hide {track.track_name}"
							icon={EyeOff}
							variant="ghost"
							size="sm"
							onclick={() => hide(track)}
						/>
					</li>
				{/each}
			</ul>
		{/if}
	{/if}
</Card>
