<!--
	Profile > Linked accounts: one media server in one row. Closed, it says
	linked as whom, that plays still go through the shared account, that a
	Plex sign-in is waiting, or that the server is not set up here. Open: the
	server's link, then Disconnect, or the sign-in that links the person's own
	account (a username and password for Navidrome and Jellyfin, Plex's own
	page for Plex). Navidrome's music folders sit in its row with their own
	Save. A server an admin has not set up says who can set it up.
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

	const server = getRemoteConnectionQuery(() => which);
	const setUp = $derived(Boolean(server.data?.connected));
	const connections = getConnectionsQuery();
	const link = $derived(connections.data?.connections.find((c) => c.service === which));
	const folders = getRemoteFoldersQuery(
		() => which === 'navidrome' && setUp && Boolean(authStore.user?.id)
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
	const waiting = $derived(which === 'plex' && !link ? pendingLinks.plex : null);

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
			pendingLinks.setPlex(pin.pin_id);
			window.open(pin.auth_url, '_blank', 'popup=yes,noopener,noreferrer');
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

	const openHref = $derived(outsideLink(server.data?.server_url ?? null));
	// Only Navidrome has music folders to choose.
	const folderCount = $derived.by(() => {
		if (which !== 'navidrome') return undefined;
		const data = folders.data;
		if (!data || data.mode !== 'selected') return data ? 'all music folders' : undefined;
		const of = data.available_folders.length;
		return `${data.folder_ids.length} of ${of} music ${of === 1 ? 'folder' : 'folders'}`;
	});

	const chip = $derived.by(() => {
		if (!server.data || !connections.data) return null;
		if (!setUp) return null;
		if (waiting) return { label: 'Waiting', tone: 'info' } as const;
		return link
			? ({ label: 'Linked', tone: 'success' } as const)
			: ({ label: 'Not linked', tone: 'neutral' } as const);
	});
</script>

<SettingsRow {block} {chip}>
	{#snippet value()}
		{#if !server.data || !connections.data}
			<SettingsValue loading={!server.isError} failed={server.isError} />
		{:else if !setUp}
			<SettingsValue quiet="Not set up on this server" />
		{:else if link}
			<SettingsValue text="@{link.username || 'linked'}" quiet={folderCount} />
		{:else if waiting}
			<SettingsValue quiet="Waiting for you to approve it on Plex" />
		{:else}
			<SettingsValue quiet="Uses the shared account" />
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
	{:else}
		{#if link}
			<p class="text-sm">Your plays count as @{link.username || 'your account'}.</p>
			<div class="flex flex-wrap items-center gap-2">
				<Button
					variant="outline"
					size="sm"
					loading={disconnect.isPending}
					onclick={() => disconnect.mutate(which)}
				>
					Disconnect
				</Button>
			</div>
		{:else if which === 'plex'}
			<p class="text-sm text-muted">Until you link it, your plays are not sent there.</p>
			{#if waiting}
				<p class="text-sm">Approve DroppedNeedle in the Plex window that opened.</p>
				<div>
					<Button variant="ghost" size="sm" onclick={() => pendingLinks.setPlex(null)}>
						Cancel
					</Button>
				</div>
			{:else}
				<div>
					<Button variant="primary" size="sm" loading={plexPin.isPending} onclick={startPlex}>
						Connect Plex
					</Button>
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
				<p class="text-sm text-muted">
					Until you link it, your plays are not sent there.
					{#if which === 'jellyfin'}The password is swapped for a token and never stored.{/if}
				</p>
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
						Link account
					</AsyncButton>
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
		{#if which === 'navidrome'}
			<NavidromeMusicFoldersCard userId={authStore.user?.id ?? ''} />
		{/if}
	{/if}
</SettingsRow>
