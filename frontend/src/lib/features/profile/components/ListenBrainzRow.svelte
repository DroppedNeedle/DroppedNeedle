<!--
	Profile > Scrobbling > ListenBrainz: the person's own ListenBrainz link in
	one row. Closed, it says linked as whom, whether it scrobbles and how that
	is going, with a chip when it needs them. Open: the scrobble switch and
	Disconnect, or the token form to link it. Linking another account than
	the one the history is kept from asks first.
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import { getIntegrationStatusQuery } from '$lib/features/home/queries/home.svelte';
	import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
	import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
	import {
		createConnectListenBrainzMutation,
		createDisconnectMutation
	} from '$lib/features/profile/queries/ConnectionsMutations.svelte';
	import { getScrobbleStatusQuery } from '$lib/features/profile/queries/scrobble-preferences.svelte';
	import { createScrobblePref } from '$lib/features/profile/state/scrobblePref.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { guardUnsaved } from '$lib/ui/settingsSection.svelte';
	import { scrobbleHealth } from './scrobbleWords';

	const connections = getConnectionsQuery();
	const lb = $derived(connections.data?.connections.find((c) => c.service === 'listenbrainz'));
	const integration = getIntegrationStatusQuery();
	const lbOff = $derived(integration.data?.listenbrainz === false);
	const status = getScrobbleStatusQuery(() => Boolean(lb));
	const health = $derived(lb ? scrobbleHealth('listenbrainz', status.data?.listenbrainz) : null);
	const scrobble = createScrobblePref(
		'scrobble_to_listenbrainz',
		false,
		"Couldn't change scrobbling to ListenBrainz."
	);

	const connect = createConnectListenBrainzMutation();
	const disconnect = createDisconnectMutation();

	let token = $state('');
	let username = $state('');
	let importHistory = $state(false);
	let error = $state<string | null>(null);
	// Linking another account than the one the history is kept from asks first.
	let replacing = $state<{ from: string; to: string } | null>(null);
	let replaceOpen = $state(false);

	function discard() {
		token = '';
		username = '';
		importHistory = false;
		error = null;
	}
	guardUnsaved({
		get dirty() {
			return Boolean(token || username);
		},
		discard
	});

	async function link(replaceHistory = false) {
		error = null;
		try {
			await connect.mutateAsync({
				user_token: token.trim(),
				username: username.trim(),
				replace_history: replaceHistory,
				import_history: importHistory
			});
			discard();
		} catch (e) {
			if (e instanceof ApiError && e.code === 'HISTORY_ACCOUNT_DIFFERS') {
				const kept = (e.details as { kept_account?: unknown } | null)?.kept_account;
				replacing = {
					from: typeof kept === 'string' ? kept : 'your other account',
					to: username.trim()
				};
				replaceOpen = true;
				return;
			}
			error = e instanceof ApiError ? e.message : 'Could not verify that token.';
		}
	}

	async function unlink() {
		await disconnect.mutateAsync('listenbrainz');
		await scrobbleManager.refreshSettings();
	}

	const chip = $derived(
		!connections.data
			? null
			: !lb
				? ({ label: 'Not linked', tone: 'neutral' } as const)
				: (health?.chip ?? ({ label: 'Linked', tone: 'success' } as const))
	);
	const quiet = $derived.by(() => {
		if (health?.warn || health?.chip) return health.text;
		const state = scrobble.value ? 'scrobbling' : 'not scrobbling';
		return health ? `${state} · ${health.text}` : state;
	});
</script>

<SettingsRow block="my-listenbrainz" {chip}>
	{#snippet value()}
		{#if !connections.data}
			<SettingsValue loading={!connections.isError} failed={connections.isError} />
		{:else if lb}
			<SettingsValue text="@{lb.username || 'linked'}" {quiet} />
		{:else}
			<SettingsValue quiet="Scrobbling, recommendations and your history" />
		{/if}
	{/snippet}
	{#if lb}
		<ToggleRow
			label="Scrobble to ListenBrainz"
			description={health?.text}
			disabled={!scrobble.prefs}
			bind:checked={() => scrobble.value, (on) => void scrobble.set(on)}
		/>
		<div>
			<Button variant="outline" size="sm" loading={disconnect.isPending} onclick={unlink}>
				Disconnect
			</Button>
		</div>
	{:else}
		<form
			class="flex max-w-md flex-col gap-3"
			onsubmit={(event) => {
				event.preventDefault();
				void link();
			}}
		>
			<p class="text-sm text-muted">
				Until you link it, your plays are not sent there. The token is on your ListenBrainz settings
				page.
			</p>
			<SecretField label="ListenBrainz user token" autocomplete="off" bind:value={token} />
			<TextField label="ListenBrainz username" autocomplete="off" bind:value={username} />
			{#if !lbOff}
				<ToggleRow
					label="Also import my listening history"
					description="ListenBrainz emails you when the export is ready, then new listens stay in sync."
					bind:checked={importHistory}
				/>
			{/if}
			{#if error}<p class="text-sm text-error" role="alert">{error}</p>{/if}
			<div class="flex flex-wrap items-center gap-2">
				<AsyncButton
					type="submit"
					variant="primary"
					size="sm"
					pending={connect.isPending}
					disabled={!token.trim() || !username.trim()}
				>
					Link account
				</AsyncButton>
				{#if token || username || importHistory}
					<Button variant="ghost" size="sm" onclick={discard}>Discard</Button>
				{/if}
			</div>
		</form>
	{/if}
	<ConfirmDialog
		bind:open={replaceOpen}
		title={importHistory ? 'Replace your listening history?' : 'Clear your listening history?'}
		message={importHistory
			? `Replace the history kept from ${replacing?.from ?? ''} with ${replacing?.to ?? ''}'s?`
			: `Linking ${replacing?.to ?? ''} clears the history kept from ${replacing?.from ?? ''}.`}
		confirmLabel={importHistory ? 'Replace' : 'Clear and link'}
		tone="danger"
		pending={connect.isPending}
		onconfirm={() => link(true)}
		onclose={() => (replacing = null)}
	/>
</SettingsRow>
