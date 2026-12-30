<!--
	Profile > Linked accounts: one media server in one row. Closed, it says
	linked as whom, that the saved login needs signing in again, that plays
	still go through the shared account, that a Plex sign-in is waiting, or
	that the server is not set up here. Open: the server's link, then
	Disconnect, or the sign-in that links the person's own account (a
	username and password for Navidrome and Jellyfin, Plex's own page for
	Plex); a login that needs it gets both. Navidrome's music folders sit in
	its row with their own Save. A server an admin has not set up says who
	can set it up, and still lets a leftover link go.
	The row draws from the plain status at once, then from the one that
	tried the person's own link on the server.
-->
<script lang="ts">
	import { ExternalLink } from 'lucide-svelte';
	import { untrack } from 'svelte';
	import { ApiError } from '$lib/api/errors';
	import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
	import {
		createConnectJellyfinMutation,
		createConnectNavidromeMutation,
		createDisconnectMutation,
		createPlexLinkPinMutation,
		createPlexLinkPollMutation
	} from '$lib/features/profile/queries/ConnectionsMutations.svelte';
	import { pendingLinks } from '$lib/features/profile/state/pendingLinks.svelte';
	import {
		getRemoteCheckedConnectionQuery,
		getRemoteConnectionQuery,
		getRemoteFoldersQuery
	} from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import PasswordField from '$lib/ui/PasswordField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { guardUnsaved } from '$lib/ui/settingsSection.svelte';
	import NavidromeMusicFoldersCard from './NavidromeMusicFoldersCard.svelte';

	type Source = 'navidrome' | 'jellyfin' | 'plex';
	interface Props {
		source: Source;
		/** The row's block, named where the row is placed so the list's check finds it. */
		block: 'my-navidrome' | 'my-jellyfin' | 'my-plex';
	}
	let { source, block }: Props = $props();

	const NAMES: Record<Source, string> = {
		navidrome: 'Navidrome',
		jellyfin: 'Jellyfin',
		plex: 'Plex'
	};
	// One row is one server for its life.
	const which = untrack(() => source);
	const name = NAMES[which];

	const plain = getRemoteConnectionQuery(() => which);
	const checked = getRemoteCheckedConnectionQuery(
		() => which,
		() => plain.data?.configured === true && plain.data.link === 'linked'
	);
	// The checked answer counts while the plain one says linked. A sign-in or
	// Disconnect waits for both to be read again before it settles.
	const server = $derived(
		plain.data?.link === 'linked' && checked.data ? checked.data : plain.data
	);
	const setUp = $derived(Boolean(server?.configured));
	const linkState = $derived(server?.link ?? 'none');
	const reconnect = $derived(linkState === 'reconnect');
	const connections = getConnectionsQuery();
	const linkName = $derived(
		connections.data?.connections.find((c) => c.service === which)?.username ?? ''
	);
	const folders = getRemoteFoldersQuery(
		() => which === 'navidrome' && Boolean(server?.connected) && Boolean(authStore.user?.id)
	);

	const connectNavidrome = createConnectNavidromeMutation();
	const connectJellyfin = createConnectJellyfinMutation();
	const plexPin = createPlexLinkPinMutation();
	const plexPoll = createPlexLinkPollMutation();
	const disconnect = createDisconnectMutation();
	const signIn = which === 'jellyfin' ? connectJellyfin : connectNavidrome;

	let username = $state('');
	let password = $state('');
	let error = $state<string | null>(null);
	const waiting = $derived(which === 'plex' && linkState !== 'linked' ? pendingLinks.plex : null);

	function discard() {
		username = '';
		password = '';
		error = null;
	}
	guardUnsaved({
		get dirty() {
			return Boolean(username || password);
		},
		discard
	});

	const failure = (e: unknown, fallback: string) => (e instanceof ApiError ? e.message : fallback);

	async function linkAccount() {
		error = null;
		try {
			await signIn.mutateAsync({ username: username.trim(), password });
			discard();
		} catch (e) {
			error = failure(e, `Could not sign in to ${name}.`);
		}
	}

	async function startPlex() {
		error = null;
		try {
			const pin = await plexPin.mutateAsync();
			const href = outsideLink(pin.auth_url);
			if (!href) {
				error = 'Could not start Plex sign-in.';
				return;
			}
			pendingLinks.setPlex(pin.pin_id);
			window.open(href, '_blank', 'popup=yes,noopener,noreferrer');
		} catch (e) {
			error = failure(e, 'Could not start Plex sign-in.');
		}
	}

	// Asks Plex every few seconds whether the person approved the pin, while
	// this row is on screen; the server keeps the link once they did. Opening
	// another section and coming back picks the same pin up again.
	$effect(() => {
		const pinId = waiting;
		if (pinId === null) return;
		const interval = setInterval(async () => {
			try {
				const result = await plexPoll.mutateAsync(pinId);
				if (result.completed) pendingLinks.setPlex(null);
			} catch (e) {
				pendingLinks.setPlex(null);
				error = failure(e, 'Plex sign-in failed.');
			}
		}, 3000);
		return () => clearInterval(interval);
	});

	const openHref = $derived(outsideLink(server?.server_url ?? null));
	// Only Navidrome has music folders to choose.
	const folderCount = $derived.by(() => {
		if (which !== 'navidrome') return undefined;
		const data = folders.data;
		if (!data || data.mode !== 'selected') return data ? 'all music folders' : undefined;
		const of = data.available_folders.length;
		return `${data.folder_ids.length} of ${of} music ${of === 1 ? 'folder' : 'folders'}`;
	});

	const chip = $derived.by(() => {
		if (!server || !connections.data) return null;
		if (!setUp) return null;
		if (waiting) return { label: 'Waiting', tone: 'info' } as const;
		if (reconnect) return { label: 'Reconnect', tone: 'warning' } as const;
		return linkState === 'linked'
			? ({ label: 'Linked', tone: 'success' } as const)
			: ({ label: 'Not linked', tone: 'neutral' } as const);
	});
</script>

{#snippet disconnectButton()}
	<Button
		variant="outline"
		size="sm"
		loading={disconnect.isPending}
		onclick={() => disconnect.mutate(which)}
	>
		Disconnect
	</Button>
{/snippet}

<SettingsRow {block} {chip}>
	{#snippet value()}
		{#if !server || !connections.data}
			<SettingsValue loading={!plain.isError} failed={plain.isError} />
		{:else if !setUp}
			<SettingsValue quiet="Not set up on this server" />
		{:else if waiting}
			<SettingsValue quiet="Waiting for you to approve it on Plex" />
		{:else if reconnect}
			<SettingsValue quiet="Login stopped working · sign in again" />
		{:else if linkState === 'linked'}
			<SettingsValue
				text={linkName ? `@${linkName}` : undefined}
				quiet={folderCount ?? (linkName ? undefined : 'your own account')}
			/>
		{:else}
			<SettingsValue quiet={server.connected ? 'Uses the shared account' : 'Link your account'} />
		{/if}
	{/snippet}
	{#if !setUp}
		{#if authStore.isAdmin}
			<div>
				<Button variant="outline" size="sm" href={settingsHref(which)}>
					Connect {name} in Settings
				</Button>
			</div>
		{:else}
			<p class="text-sm text-muted">An admin can connect {name} in Settings.</p>
		{/if}
		{#if linkState !== 'none'}
			<p class="text-sm">Your old {name} link is still saved.</p>
			<div>{@render disconnectButton()}</div>
		{/if}
	{:else}
		{#if reconnect}
			<p class="text-sm">Your saved {name} login stopped working. Sign in again.</p>
		{/if}
		{#if linkState === 'linked'}
			<p class="text-sm">Your plays count as {linkName ? `@${linkName}` : 'your account'}.</p>
			<div>{@render disconnectButton()}</div>
		{:else if which === 'plex'}
			{#if !reconnect}
				<p class="text-sm text-muted">Until you link it, your plays are not sent there.</p>
			{/if}
			{#if waiting}
				<p class="text-sm">Approve DroppedNeedle in the Plex window that opened.</p>
				<div>
					<Button variant="ghost" size="sm" onclick={() => pendingLinks.setPlex(null)}>
						Cancel
					</Button>
				</div>
			{:else}
				<div class="flex flex-wrap items-center gap-2">
					<Button variant="primary" size="sm" loading={plexPin.isPending} onclick={startPlex}>
						{reconnect ? 'Sign in to Plex' : 'Connect Plex'}
					</Button>
					{#if reconnect}{@render disconnectButton()}{/if}
				</div>
			{/if}
		{:else}
			<form
				class="flex max-w-md flex-col gap-3"
				onsubmit={(event) => {
					event.preventDefault();
					void linkAccount();
				}}
			>
				{#if !reconnect || which === 'jellyfin'}
					<p class="text-sm text-muted">
						{#if !reconnect}Until you link it, your plays are not sent there.{/if}
						{#if which === 'jellyfin'}The password is swapped for a token and never stored.{/if}
					</p>
				{/if}
				<TextField label="{name} username" autocomplete="off" bind:value={username} />
				<PasswordField label="{name} password" bind:value={password} />
				<div class="flex flex-wrap items-center gap-2">
					<AsyncButton
						type="submit"
						variant="primary"
						size="sm"
						pending={signIn.isPending}
						disabled={!username.trim() || !password}
					>
						{reconnect ? 'Sign in' : 'Link account'}
					</AsyncButton>
					{#if reconnect}{@render disconnectButton()}{/if}
					{#if username || password}
						<Button variant="ghost" size="sm" onclick={discard}>Discard</Button>
					{/if}
				</div>
			</form>
		{/if}
		{#if error}<p class="text-sm text-error" role="alert">{error}</p>{/if}
		{#if openHref}
			<p class="text-sm">
				<a
					href={openHref}
					target="_blank"
					rel="noopener noreferrer"
					class="link inline-flex items-center gap-1"
				>
					Open {name}
					<ExternalLink class="size-3.5" aria-hidden="true" />
				</a>
			</p>
		{/if}
		{#if which === 'navidrome' && server?.connected}
			<NavidromeMusicFoldersCard userId={authStore.user?.id ?? ''} />
		{/if}
	{/if}
</SettingsRow>
