<!--
	Profile > Linked accounts > Sonos: the person's Sonos Cloud login in one
	row. Shown only when Sonos Cloud is enabled on this server or the person
	already has a link. Connect leaves for Sonos, which sends the person back
	to this row with what happened.
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import { getSonosStatusQuery } from '$lib/features/profile/queries/sonos.svelte';
	import {
		createConnectSonosMutation,
		createDisconnectMutation
	} from '$lib/features/profile/queries/ConnectionsMutations.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';

	const query = getSonosStatusQuery();
	const status = $derived(query.data);
	const shown = $derived(Boolean(status && (status.cloud_enabled || status.cloud_linked)));
	const linked = $derived(Boolean(status?.cloud_linked));

	const connect = createConnectSonosMutation();
	const disconnect = createDisconnectMutation();
	let error = $state<string | null>(null);
	let setUpHint = $state(false);

	async function start() {
		error = null;
		setUpHint = false;
		try {
			await connect.mutateAsync();
		} catch (err) {
			if (err instanceof ApiError) {
				error = err.message || 'Could not start Sonos sign-in.';
				setUpHint = err.code === 'SPEAKERS_DISABLED' || err.code === 'INVALID_INPUT';
			} else {
				error = 'Could not start Sonos sign-in.';
			}
		}
	}

	async function unlink() {
		error = null;
		setUpHint = false;
		try {
			await disconnect.mutateAsync('sonos');
		} catch (err) {
			error =
				err instanceof ApiError && err.message
					? err.message
					: 'Could not disconnect Sonos. Try again.';
		}
	}

	const chip = $derived(
		!status
			? null
			: linked
				? ({ label: 'Linked', tone: 'success' } as const)
				: ({ label: 'Not linked', tone: 'neutral' } as const)
	);

	const detail = $derived(
		`Play your library in your Sonos rooms from the player. The music keeps playing when you close the page.${
			linked ? '' : ' Opens Sonos to approve it.'
		}`
	);
</script>

{#if shown}
	<SettingsRow block="my-sonos" {chip}>
		{#snippet value()}
			<SettingsValue
				text={linked ? 'Sonos Cloud account' : 'Sonos Cloud'}
				quiet={linked ? 'play your library in your Sonos rooms' : 'connect your Sonos account'}
			/>
		{/snippet}
		{#if linked && !status?.cloud_enabled}
			<p class="text-sm text-muted">
				Sonos Cloud playback is turned off by an admin. You can disconnect your saved login.
			</p>
		{:else}
			<p class="text-sm text-muted">{detail}</p>
		{/if}
		<div class="flex flex-wrap items-center gap-2">
			{#if !linked}
				<Button
					variant="primary"
					size="sm"
					class="min-h-11"
					loading={connect.isPending}
					onclick={start}
				>
					Connect Sonos
				</Button>
			{:else}
				<Button
					variant="outline"
					size="sm"
					class="min-h-11"
					loading={disconnect.isPending}
					onclick={unlink}
				>
					Disconnect
				</Button>
			{/if}
		</div>
		{#if error}
			<p class="text-sm text-error" role="alert">
				{error}
				{#if setUpHint && authStore.isAdmin}
					Check that Sonos Cloud is set up in
					<a class="link" href={settingsHref('sonos')}>Settings</a>.
				{:else if setUpHint}
					Ask an admin to set up Sonos Cloud.
				{/if}
			</p>
		{/if}
	</SettingsRow>
{/if}
