<!--
	Profile > Scrobbling as folded rows: each scrobbling account with its own
	switch, whether Navidrome sends the plays itself, then who sees what the
	person plays and the history kept. The switches and Now Playing are parts
	of the scrobble preferences; each sends only its own field.
-->
<script lang="ts">
	import type { NowPlayingVisibility } from '$lib/features/profile/queries/scrobble-preferences.svelte';
	import { createScrobblePref } from '$lib/features/profile/state/scrobblePref.svelte';
	import { getRemoteConnectionQuery } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import LastFmRow from './LastFmRow.svelte';
	import ListenBrainzRow from './ListenBrainzRow.svelte';
	import ListeningHistoryRow from './ListeningHistoryRow.svelte';
	import ScrobbleServersRow from './ScrobbleServersRow.svelte';

	createProfileSection('scrobbling');

	const navidrome = getRemoteConnectionQuery(() => 'navidrome');
	const navidromeSends = createScrobblePref(
		'navidrome_handles_external_scrobbles',
		true,
		"Couldn't change who sends your plays."
	);
	const visibility = createScrobblePref(
		'now_playing_visibility',
		'full',
		"Couldn't change who sees what you play."
	);

	const VISIBILITY: { value: NowPlayingVisibility; label: string; description: string }[] = [
		{ value: 'full', label: "Show what I'm playing", description: 'Track and artist.' },
		{
			value: 'track_hidden',
			label: "Show I'm listening, hide the track",
			description: 'Only that you are listening.'
		},
		{ value: 'offline', label: "Don't show my activity", description: 'Nothing at all.' }
	];
</script>

<div class="dn-set-rows">
	<ListenBrainzRow />
	<LastFmRow />
	<ScrobbleServersRow />
	{#if navidrome.data?.connected}
		<SettingsRow
			block="navidrome-scrobbles"
			note="On while Navidrome sends your plays. To send them from here instead, first turn off external scrobbles for the DroppedNeedle player in Navidrome."
		>
			{#snippet control()}
				<ToggleRow
					bare
					label="Navidrome sends them"
					disabled={!navidromeSends.prefs}
					bind:checked={() => navidromeSends.value, (on) => void navidromeSends.set(on)}
				/>
			{/snippet}
		</SettingsRow>
	{/if}
</div>

<div class="dn-set-rows">
	<SettingsRow block="now-playing">
		{#snippet value()}
			<SettingsValue
				loading={!visibility.prefs}
				text={VISIBILITY.find((option) => option.value === visibility.value)?.label}
				quiet="on Home, for others"
			/>
		{/snippet}
		<RadioCards
			label="Now Playing"
			options={VISIBILITY}
			value={visibility.value}
			onchange={(next) => void visibility.set(next as NowPlayingVisibility)}
			class="sm:grid-cols-3"
		/>
	</SettingsRow>
	<ListeningHistoryRow />
</div>

<p class="text-sm text-muted">Choices save by themselves, for you only.</p>
