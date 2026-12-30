<!--
	Profile > Scrobbling > Last.fm: the person's Last.fm link in one row.
	Closed, it says linked as whom, whether it scrobbles and how that is going,
	that Last.fm is off on this server, or that a sign-in waits for Finish.
	Open: the scrobble switch and Disconnect, or Connect, which opens Last.fm to
	approve the link and then Finish. With no Last.fm app key on the server the
	person can give their own pair. The waiting sign-in lives with the page, so
	folding the row or opening another section keeps it.
-->
<script lang="ts">
	import { ExternalLink } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { getIntegrationStatusQuery } from '$lib/features/home/queries/home.svelte';
	import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
	import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
	import {
		createDisconnectMutation,
		createLastFmExchangeSessionMutation,
		createLastFmRequestTokenMutation,
		createSetLastFmCredentialsMutation
	} from '$lib/features/profile/queries/ConnectionsMutations.svelte';
	import { getScrobbleStatusQuery } from '$lib/features/profile/queries/scrobble-preferences.svelte';
	import { pendingLinks } from '$lib/features/profile/state/pendingLinks.svelte';
	import { createScrobblePref } from '$lib/features/profile/state/scrobblePref.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { guardUnsaved } from '$lib/ui/settingsSection.svelte';
	import { scrobbleHealth } from './scrobbleWords';

	const connections = getConnectionsQuery();
	const lfm = $derived(connections.data?.connections.find((c) => c.service === 'lastfm'));
	// The user's own key pair is stored as the Last.fm connection before the
	// sign-in finishes; it is linked once it carries an account name.
	const linked = $derived(Boolean(lfm?.username));
	// The admin's switch. While it is off, Connect or reads could only fail.
	const integration = getIntegrationStatusQuery();
	const off = $derived(integration.data?.lastfm === false);
	const status = getScrobbleStatusQuery(() => linked);
	const health = $derived(linked ? scrobbleHealth('lastfm', status.data?.lastfm) : null);
	const scrobble = createScrobblePref(
		'scrobble_to_lastfm',
		false,
		"Couldn't change scrobbling to Last.fm."
	);
	const waiting = $derived(!linked ? pendingLinks.lastfm : null);

	const requestToken = createLastFmRequestTokenMutation();
	const exchange = createLastFmExchangeSessionMutation();
	const saveCredentials = createSetLastFmCredentialsMutation();
	const disconnect = createDisconnectMutation();

	let error = $state<string | null>(null);
	let credentialsOpen = $state(false);
	let apiKey = $state('');
	let secret = $state('');

	function discardCredentials() {
		apiKey = '';
		secret = '';
		credentialsOpen = false;
	}
	guardUnsaved({
		get dirty() {
			return Boolean(apiKey || secret);
		},
		discard: discardCredentials
	});

	const failure = (e: unknown, fallback: string) => (e instanceof ApiError ? e.message : fallback);

	async function start() {
		error = null;
		try {
			const data = await requestToken.mutateAsync();
			const href = outsideLink(data.auth_url);
			if (!href) {
				error = 'Could not start Last.fm sign-in.';
				return;
			}
			pendingLinks.setLastfm(data.token);
			window.open(href, '_blank', 'popup=yes,noopener,noreferrer');
		} catch (e) {
			// No Last.fm app key to link with: the admin has not saved the server's
			// key pair and this person has not saved their own.
			if (e instanceof ApiError && e.code === 'PROVIDER_NOT_CONFIGURED') {
				credentialsOpen = true;
				return;
			}
			error = failure(e, 'Could not start Last.fm sign-in.');
		}
	}

	async function saveAndStart() {
		error = null;
		try {
			await saveCredentials.mutateAsync({ api_key: apiKey.trim(), shared_secret: secret.trim() });
			discardCredentials();
			await start();
		} catch (e) {
			error = failure(e, 'Could not save your Last.fm credentials.');
		}
	}

	async function finish() {
		const token = pendingLinks.lastfm;
		if (!token) return;
		error = null;
		try {
			await exchange.mutateAsync(token);
			pendingLinks.setLastfm(null);
		} catch (e) {
			error = failure(e, "Authorization isn't complete yet - approve it, then retry.");
		}
	}

	function cancel() {
		pendingLinks.setLastfm(null);
		error = null;
	}

	async function unlink() {
		await disconnect.mutateAsync('lastfm');
		pendingLinks.setLastfm(null);
		await scrobbleManager.refreshSettings();
	}

	const chip = $derived.by(() => {
		if (!connections.data) return null;
		if (waiting) return { label: 'Waiting', tone: 'info' } as const;
		if (off) return { label: 'Off', tone: 'neutral' } as const;
		if (!linked) return { label: 'Not linked', tone: 'neutral' } as const;
		return health?.chip ?? ({ label: 'Linked', tone: 'success' } as const);
	});
	const quiet = $derived.by(() => {
		if (off) return 'off on this server';
		if (health?.warn || health?.chip) return health.text;
		const state = scrobble.value ? 'scrobbling' : 'not scrobbling';
		return health ? `${state} · ${health.text}` : state;
	});
</script>

<SettingsRow block="my-lastfm" {chip}>
	{#snippet value()}
		{#if !connections.data}
			<SettingsValue loading={!connections.isError} failed={connections.isError} />
		{:else if linked}
			<SettingsValue text="@{lfm?.username}" {quiet} />
		{:else if waiting}
			<SettingsValue quiet="Waiting for you to approve it on Last.fm" />
		{:else if off}
			<SettingsValue quiet="Off on this server" />
		{:else}
			<SettingsValue quiet="Scrobbling and Now Playing" />
		{/if}
	{/snippet}
	{#if linked}
		<ToggleRow
			label="Scrobble to Last.fm"
			description={off ? 'Off on this server.' : health?.text}
			disabled={off || !scrobble.prefs}
			bind:checked={() => scrobble.value, (on) => void scrobble.set(on)}
		/>
	{:else if waiting}
		<p class="text-sm">
			Approve DroppedNeedle in the Last.fm window that opened, then choose Finish.
		</p>
		<div class="flex flex-wrap items-center gap-2">
			<AsyncButton variant="primary" size="sm" pending={exchange.isPending} onclick={finish}>
				Finish
			</AsyncButton>
			<Button variant="ghost" size="sm" onclick={cancel}>Cancel</Button>
		</div>
	{:else if off}
		<p class="text-sm text-muted">
			Last.fm is off on this server.
			{#if authStore.isAdmin}
				<a class="link" href={settingsHref('lastfm')}>Turn it on in Settings</a>
			{:else}
				An admin can turn it on in Settings.
			{/if}
		</p>
	{:else if credentialsOpen}
		<form
			class="flex max-w-md flex-col gap-3"
			onsubmit={(event) => {
				event.preventDefault();
				void saveAndStart();
			}}
		>
			<p class="text-sm text-muted">
				This server has no Last.fm app key, so link with your own
				<a
					href={outsideLink('https://www.last.fm/api/account/create')}
					target="_blank"
					rel="noopener noreferrer"
					class="link"
				>
					Last.fm API key
				</a>
				and shared secret. Existing keys scrobble free; creating a new key requires Last.fm Pro once.
			</p>
			<TextField label="Last.fm API key" autocomplete="off" bind:value={apiKey} />
			<SecretField label="Last.fm shared secret" autocomplete="off" bind:value={secret} />
			<div class="flex flex-wrap items-center gap-2">
				<AsyncButton
					type="submit"
					variant="primary"
					size="sm"
					pending={saveCredentials.isPending}
					disabled={!apiKey.trim() || !secret.trim()}
				>
					Save and connect
				</AsyncButton>
				<Button variant="ghost" size="sm" onclick={discardCredentials}>Cancel</Button>
			</div>
		</form>
	{:else}
		<div class="flex flex-wrap items-center gap-3">
			<Button
				variant="lastfm"
				size="sm"
				icon={ExternalLink}
				loading={requestToken.isPending}
				onclick={start}
			>
				Connect Last.fm
			</Button>
			<p class="text-sm text-muted">Opens Last.fm to approve it.</p>
		</div>
	{/if}
	{#if lfm}
		<div>
			<Button variant="outline" size="sm" loading={disconnect.isPending} onclick={unlink}>
				Disconnect
			</Button>
		</div>
	{/if}
	{#if error}<p class="text-sm text-error" role="alert">{error}</p>{/if}
</SettingsRow>
