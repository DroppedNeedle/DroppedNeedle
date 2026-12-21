<!--
	Profile > Scrobbling > Scrobble servers: the admin-listed
	ListenBrainz-compatible servers. Hidden while none are configured, and
	shows the roster error if it cannot load. Each linked server has its
	scrobble switch, status and Disconnect; an unreadable token offers
	relinking; a server off on the admin side shows "Off on this server" and
	Disconnect; each unlinked one a token field and Link. The switch saves at
	once.
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import {
		createLinkScrobbleServerMutation,
		createToggleScrobbleServerMutation,
		createUnlinkScrobbleServerMutation,
		getMyScrobbleServersQuery,
		type MyScrobbleServer
	} from '$lib/features/profile/queries/scrobble-servers.svelte';
	import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { guardUnsaved } from '$lib/ui/settingsSection.svelte';
	import { SERVER_UNCHECKED_NOTE, serverProblemText, serverStatusLine } from './scrobbleWords';

	const servers = getMyScrobbleServersQuery();
	const linkMutation = createLinkScrobbleServerMutation();
	const toggleMutation = createToggleScrobbleServerMutation();
	const unlinkMutation = createUnlinkScrobbleServerMutation();

	let tokens = $state<Record<string, string>>({});
	let errors = $state<Record<string, string>>({});
	let shownToggles = $state<Record<string, boolean>>({});
	let linkingId = $state<string | null>(null);
	let togglingId = $state<string | null>(null);
	let unlinkingId = $state<string | null>(null);

	const roster = $derived(servers.data ?? []);
	const linked = $derived(roster.filter((server) => server.linked));
	const scrobblingNames = $derived(
		roster
			.filter((server) => server.linked && server.scrobbling && server.server_on)
			.map((server) => server.name)
	);
	const hasProblem = $derived(
		roster.some(
			(server) =>
				server.problem === 'token_refused' ||
				server.problem === 'token_unreadable' ||
				server.problem === 'address_changed' ||
				server.problem === 'address_wrong'
		)
	);
	const chip = $derived(
		hasProblem
			? ({ label: 'Needs you', tone: 'warning' } as const)
			: linked.length > 0
				? ({ label: 'Linked', tone: 'success' } as const)
				: ({ label: 'Not linked', tone: 'neutral' } as const)
	);
	const quiet = $derived(
		scrobblingNames.length > 0
			? `scrobbling to ${scrobblingNames.join(', ')}`
			: linked.length > 0
				? 'not scrobbling'
				: 'not linked'
	);

	const tokenOf = (id: string) => tokens[id] ?? '';
	const setToken = (id: string, value: string) => {
		tokens = { ...tokens, [id]: value };
	};
	const isChecked = (server: MyScrobbleServer) => shownToggles[server.id] ?? server.scrobbling;
	const errorOf = (id: string) => errors[id] ?? null;
	const setError = (id: string, message: string | null) => {
		if (message === null) {
			const { [id]: _removed, ...rest } = errors;
			errors = rest;
		} else {
			errors = { ...errors, [id]: message };
		}
	};
	const failure = (e: unknown, fallback: string) => (e instanceof ApiError ? e.message : fallback);

	function discard() {
		tokens = {};
		errors = {};
	}
	guardUnsaved({
		get dirty() {
			return Object.values(tokens).some((token) => token.length > 0);
		},
		discard
	});

	async function link(server: MyScrobbleServer) {
		const token = tokenOf(server.id).trim();
		if (!token) return;
		setError(server.id, null);
		linkingId = server.id;
		try {
			await linkMutation.mutateAsync({ id: server.id, user_token: token });
			setToken(server.id, '');
			await scrobbleManager.refreshSettings();
		} catch (e) {
			setError(server.id, failure(e, 'Could not verify that token.'));
		} finally {
			linkingId = null;
		}
	}

	async function setScrobbling(server: MyScrobbleServer, next: boolean) {
		setError(server.id, null);
		shownToggles = { ...shownToggles, [server.id]: next };
		togglingId = server.id;
		try {
			await toggleMutation.mutateAsync({ id: server.id, scrobbling: next });
			await scrobbleManager.refreshSettings();
		} catch (e) {
			setError(server.id, failure(e, "Couldn't change scrobbling to that server."));
		} finally {
			const { [server.id]: _removed, ...rest } = shownToggles;
			shownToggles = rest;
			togglingId = null;
		}
	}

	async function unlink(server: MyScrobbleServer) {
		setError(server.id, null);
		unlinkingId = server.id;
		try {
			await unlinkMutation.mutateAsync(server.id);
			await scrobbleManager.refreshSettings();
		} catch (e) {
			setError(server.id, failure(e, 'Could not disconnect that server.'));
		} finally {
			unlinkingId = null;
		}
	}
</script>

{#if (servers.data && servers.data.length > 0) || servers.isError}
	<SettingsRow
		block="my-scrobble-servers"
		chip={servers.isError ? { label: 'Not loaded', tone: 'error' } : chip}
	>
		{#snippet value()}
			{#if servers.isError}
				<SettingsValue failed />
			{:else}
				<SettingsValue
					text={linked.length > 0
						? `${linked.length} of ${roster.length} linked`
						: `${roster.length} ${roster.length === 1 ? 'server' : 'servers'}`}
					{quiet}
				/>
			{/if}
		{/snippet}
		{#if servers.isError}
			<ServiceErrorState
				error={servers.error}
				what="Your scrobble servers"
				onretry={() => void servers.refetch()}
			/>
		{:else}
			<div class="flex flex-col">
				{#each roster as server (server.id)}
					<div class="border-t border-line py-3 first:border-t-0 first:pt-0 last:pb-0">
						{#if !server.server_on}
							<p class="text-sm text-muted">Off on this server</p>
							<div class="mt-2">
								<Button
									variant="outline"
									size="sm"
									loading={unlinkingId === server.id}
									onclick={() => void unlink(server)}
								>
									Disconnect
								</Button>
							</div>
						{:else if server.linked && server.problem !== 'token_unreadable'}
							<ToggleRow
								label={`Scrobble to ${server.name}`}
								description={serverStatusLine(server)}
								disabled={togglingId === server.id}
								bind:checked={
									() => isChecked(server), (on: boolean) => void setScrobbling(server, on)
								}
							/>
							{#if !server.confirmed && !server.problem}
								<p class="mt-1 text-sm text-muted">{SERVER_UNCHECKED_NOTE}</p>
							{/if}
							<div class="mt-2">
								<Button
									variant="outline"
									size="sm"
									loading={unlinkingId === server.id}
									onclick={() => void unlink(server)}
								>
									Disconnect
								</Button>
							</div>
						{:else}
							{#if server.problem}
								<p class="mb-2 text-sm text-warning" role="status">
									{serverProblemText(server.problem)}
								</p>
							{/if}
							<form
								class="flex max-w-xl flex-col gap-2 sm:flex-row sm:items-end"
								onsubmit={(event) => {
									event.preventDefault();
									void link(server);
								}}
							>
								<div class="min-w-0 flex-1">
									<SecretField
										label={`${server.name} API token`}
										autocomplete="off"
										bind:value={
											() => tokenOf(server.id), (next: string) => setToken(server.id, next)
										}
									/>
								</div>
								<AsyncButton
									type="submit"
									variant="outline"
									size="sm"
									pending={linkingId === server.id}
									disabled={!tokenOf(server.id).trim()}
								>
									Link
								</AsyncButton>
							</form>
							{#if server.linked}
								<div class="mt-2">
									<Button
										variant="outline"
										size="sm"
										loading={unlinkingId === server.id}
										onclick={() => void unlink(server)}
									>
										Disconnect
									</Button>
								</div>
							{/if}
						{/if}
						{#if errorOf(server.id)}
							<p class="mt-2 text-sm text-error" role="alert">{errorOf(server.id)}</p>
						{/if}
					</div>
				{/each}
			</div>
		{/if}
	</SettingsRow>
{/if}
