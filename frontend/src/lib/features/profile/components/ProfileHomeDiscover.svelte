<!--
	Profile > Home and Discover as folded rows: the sections Discover shows,
	the weekly set's day and Your Weekly Mix, then the person's playlists in
	their apps and lists on rotation. Each change saves at once. The set's day
	and the app playlists are parts of one stored record, so each save reads
	it again and sends only its own change (createSaveDiscoverPrefsMutation).
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import {
		createSaveDiscoverPrefsMutation,
		getDiscoverPrefsQuery,
		type SetDay
	} from '$lib/features/discover/queries/week.svelte';
	import RotationSwitch from '$lib/features/playlists/components/RotationSwitch.svelte';
	import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
	import { createRefreshPersonalMixMutation } from '$lib/features/profile/queries/scrobble-preferences.svelte';
	import { createScrobblePref } from '$lib/features/profile/state/scrobblePref.svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { getSectionPrefsQuery } from '$lib/features/settings/queries/section-prefs.svelte';
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import Button from '$lib/ui/Button.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import SectionPrefsManager from './SectionPrefsManager.svelte';

	createProfileSection('discover');

	const sectionPrefs = getSectionPrefsQuery();
	const discoverPrefs = getDiscoverPrefsQuery();
	const saveDiscoverPrefs = createSaveDiscoverPrefsMutation();
	const connections = getConnectionsQuery();
	const mix = createScrobblePref(
		'auto_request_personal_mix',
		false,
		"Couldn't change requests for Your Weekly Mix."
	);
	const refreshMix = createRefreshPersonalMixMutation();

	const DAYS: { value: SetDay; label: string }[] = [
		{ value: 'monday', label: 'Monday' },
		{ value: 'tuesday', label: 'Tuesday' },
		{ value: 'wednesday', label: 'Wednesday' },
		{ value: 'thursday', label: 'Thursday' },
		{ value: 'friday', label: 'Friday' },
		{ value: 'saturday', label: 'Saturday' },
		{ value: 'sunday', label: 'Sunday' }
	];

	// What was just chosen shows while it saves; a failed save goes back, with a message.
	let dayChosen = $state<SetDay | null>(null);
	let appPlaylistsChosen = $state<boolean | null>(null);
	const setDay = $derived(dayChosen ?? discoverPrefs.data?.set_day ?? 'friday');
	const appPlaylists = $derived(appPlaylistsChosen ?? discoverPrefs.data?.app_playlists ?? true);
	const dayLabel = $derived(DAYS.find((day) => day.value === setDay)?.label ?? setDay);

	function chooseDay(day: SetDay) {
		dayChosen = day;
		saveDiscoverPrefs.mutate(
			{ set_day: day },
			{
				onSettled: () => {
					if (dayChosen === day) dayChosen = null;
				}
			}
		);
	}

	function chooseAppPlaylists(on: boolean) {
		appPlaylistsChosen = on;
		saveDiscoverPrefs.mutate(
			{ app_playlists: on },
			{
				onSettled: () => {
					if (appPlaylistsChosen === on) appPlaylistsChosen = null;
				}
			}
		);
	}

	// Discover's sections a person can use; one waiting on a link or a setup counts apart.
	const sections = $derived(sectionPrefs.data?.pages?.discover ?? null);
	const usable = $derived(sections?.filter((item) => item.available) ?? []);
	const shown = $derived(usable.filter((item) => item.enabled).length);
	const waiting = $derived(sections?.filter((item) => !item.available) ?? []);
	const waitingLine = $derived.by(() => {
		if (waiting.length === 0) return undefined;
		const n = waiting.length;
		return waiting.every((item) => item.requires === 'listenbrainz' && !item.turned_off)
			? `${n} ${n === 1 ? 'needs' : 'need'} ListenBrainz`
			: `${n} not available here`;
	});

	const lbLinked = $derived(
		Boolean(connections.data?.connections.some((c) => c.service === 'listenbrainz'))
	);
	const autoState = $derived(mix.prefs?.auto_request_state ?? 'none');
	const mixChip = $derived(
		!lbLinked || !mix.value
			? null
			: autoState === 'pending'
				? ({ label: 'Waiting', tone: 'info' } as const)
				: autoState === 'rejected' || autoState === 'revoked'
					? ({ label: 'Declined', tone: 'warning' } as const)
					: null
	);
	const mixNote = $derived.by(() => {
		if (!lbLinked) return 'Link ListenBrainz first.';
		if (mix.value && autoState === 'pending') return 'Waiting for an admin to approve requests.';
		if (autoState === 'rejected' || autoState === 'revoked')
			return 'An admin declined requests for your mix.';
		return 'For albums the mix wants that you do not have.';
	});
	// On the folded row: a warning's reason, else what the switch does.
	const mixQuiet = $derived(
		!mix.value
			? undefined
			: autoState === 'rejected' || autoState === 'revoked'
				? 'an admin declined requests'
				: autoState === 'pending'
					? 'requests wait for an admin'
					: 'requests what is missing'
	);
	let mixMessage = $state<string | null>(null);

	async function refreshPersonalMix() {
		mixMessage = null;
		try {
			const result = await refreshMix.mutateAsync();
			// The build runs in the background; a toast says when it is ready.
			mixMessage =
				result.status === 'already_running'
					? 'A refresh is already running.'
					: "Refreshing. You'll get a message when it's ready.";
		} catch (error) {
			mixMessage = error instanceof ApiError ? error.message : "Couldn't refresh Your Weekly Mix.";
		}
	}
</script>

<div class="dn-set-rows">
	<SettingsRow block="discover-sections">
		{#snippet value()}
			<SettingsValue
				loading={!sectionPrefs.data && !sectionPrefs.isError}
				failed={!sectionPrefs.data && sectionPrefs.isError}
				text={shown === usable.length ? `All ${shown} shown` : `${shown} of ${usable.length} shown`}
				quiet={waitingLine}
			/>
		{/snippet}
		<SectionPrefsManager page="discover" />
	</SettingsRow>
	<SettingsRow block="weekly-set">
		{#snippet value()}
			<SettingsValue
				loading={!discoverPrefs.data && !discoverPrefs.isError}
				failed={!discoverPrefs.data && discoverPrefs.isError}
				text="New every {dayLabel}"
			/>
		{/snippet}
		<div class="max-w-xs">
			<SelectField
				label="New set on"
				help="This week's set stays as it is."
				options={DAYS}
				disabled={!discoverPrefs.data}
				bind:value={() => setDay, chooseDay}
			/>
		</div>
	</SettingsRow>
	<SettingsRow block="weekly-mix" chip={mixChip}>
		{#snippet value()}
			{#if !connections.data && !connections.isError}
				<SettingsValue loading />
			{:else if !lbLinked}
				<SettingsValue quiet="Link ListenBrainz to get one" />
			{:else}
				<SettingsValue text="Refreshed weekly" quiet={mixQuiet} />
			{/if}
		{/snippet}
		<p class="text-sm text-muted">
			A playlist from your ListenBrainz listening, made new every week.
			{#if !lbLinked}<a class="link" href={profileHref('scrobbling')}>Link ListenBrainz</a>{/if}
		</p>
		<ToggleRow
			label="Request missing music"
			description={mixNote}
			disabled={!lbLinked || !mix.prefs}
			bind:checked={() => mix.value, (on) => void mix.set(on)}
		/>
		<div class="flex flex-wrap items-center gap-3">
			<Button
				variant="outline"
				size="sm"
				loading={refreshMix.isPending}
				disabled={!lbLinked}
				onclick={refreshPersonalMix}
			>
				Refresh my mix
			</Button>
			<p class="text-sm text-muted" role="status">{mixMessage ?? ''}</p>
		</div>
	</SettingsRow>
</div>

<div class="dn-set-rows">
	<SettingsRow
		block="app-playlists"
		note="Your weekly set, shelves and mixes, in Subsonic and Jellyfin apps."
	>
		{#snippet control()}
			<ToggleRow
				bare
				label="Playlists in my apps"
				disabled={!discoverPrefs.data}
				bind:checked={() => appPlaylists, chooseAppPlaylists}
			/>
		{/snippet}
	</SettingsRow>
	<SettingsRow block="rotation" note="Five playlists from your library, changed every Monday.">
		{#snippet control()}
			<RotationSwitch />
		{/snippet}
	</SettingsRow>
	<SettingsRow
		block="rotation-taste"
		note="Never played, Lossless, Long ones and the decade list start with your artists."
	>
		{#snippet control()}
			<RotationSwitch taste />
		{/snippet}
	</SettingsRow>
</div>
