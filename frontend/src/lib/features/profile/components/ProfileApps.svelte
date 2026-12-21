<!--
	Profile > Apps and sharing as folded rows: the person's app-passwords,
	how to connect an app, whether their apps list other people's public
	playlists or their own saved smart playlists read-only, then the share
	links they have given out. An address for an API that is off is not shown
	as if it worked; an admin gets the link to turn it on.
-->
<script lang="ts">
	import { Copy } from 'lucide-svelte';
	import { getApiUrl } from '$lib/api/api-utils';
	import {
		APP_PASSWORD_CAP,
		createSaveMyConnectAppsMutation,
		getAppPasswordsQuery,
		getConnectAppsSettingsQuery,
		getMyConnectAppsQuery,
		type MyConnectApps
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import { formatShareDate, getMySharesQuery } from '$lib/features/profile/queries/shares.svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Field from '$lib/ui/Field.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import AppPasswords from './AppPasswords.svelte';
	import ProfileShareLinks from './ProfileShareLinks.svelte';

	createProfileSection('apps');

	const settings = getConnectAppsSettingsQuery();
	const passwords = getAppPasswordsQuery();
	const choices = getMyConnectAppsQuery();
	const saveChoices = createSaveMyConnectAppsMutation();
	const shares = getMySharesQuery();

	const username = $derived(authStore.user?.username ?? '');
	const protocols = $derived([
		{
			label: 'OpenSubsonic',
			on: settings.data?.subsonic_enabled ?? false,
			url: new URL(getApiUrl('/subsonic'), window.location.origin).toString(),
			clients: 'Symfonium, Feishin, Arpeggi'
		},
		{
			label: 'Jellyfin',
			on: settings.data?.jellyfin_enabled ?? false,
			url: new URL(getApiUrl('/jellyfin'), window.location.origin).toString(),
			clients: 'Finamp, Jellify, Manet'
		}
	]);
	const on = $derived(protocols.filter((p) => p.on));
	const off = $derived(protocols.filter((p) => !p.on));

	const count = $derived(passwords.data?.length);
	const shareList = $derived(shares.data?.shares ?? []);
	const showShares = $derived(Boolean(shares.data?.can_share) || shareList.length > 0);
	const nextEnd = $derived(
		shareList
			.map((share) => share.expires_at)
			.filter((end): end is number => end != null)
			.sort((a, b) => a - b)[0]
	);

	// The switch just moved shows while it saves; a failed save goes back.
	// Both switches stay disabled while a save is pending so a save can
	// never send a stale value of the other switch.
	let chosen = $state<Partial<MyConnectApps> | null>(null);
	const current = $derived<MyConnectApps>({
		include_public_playlists: choices.data?.include_public_playlists ?? false,
		include_smart_playlists: choices.data?.include_smart_playlists ?? true,
		...(chosen ?? {})
	});
	async function save(patch: Partial<MyConnectApps>) {
		chosen = { ...(chosen ?? {}), ...patch };
		try {
			await saveChoices.mutateAsync({ ...current });
		} catch {
			toastStore.show({
				message: "Couldn't change which playlists your apps list.",
				type: 'error'
			});
		} finally {
			chosen = null;
		}
	}

	async function copy(text: string) {
		try {
			await navigator.clipboard.writeText(text);
			toastStore.show({ message: 'Copied', type: 'success' });
		} catch {
			toastStore.show({ message: 'Could not copy', type: 'error' });
		}
	}

	const failed = (query: { data?: unknown; isError: boolean }) => !query.data && query.isError;
</script>

<div class="dn-set-rows">
	<SettingsRow block="my-app-passwords">
		{#snippet value()}
			{#if count === undefined}
				<SettingsValue loading={!passwords.isError} failed={passwords.isError} />
			{:else if count === 0}
				<SettingsValue quiet="None yet" />
			{:else}
				<SettingsValue text="{count} in use" quiet="of {APP_PASSWORD_CAP}" />
			{/if}
		{/snippet}
		<AppPasswords />
	</SettingsRow>
	<SettingsRow
		block="connect-app"
		chip={settings.data && on.length === 0 ? { label: 'Off', tone: 'neutral' } : null}
	>
		{#snippet value()}
			{#if !settings.data}
				<SettingsValue loading={!settings.isError} failed={failed(settings)} />
			{:else if on.length === 0}
				<SettingsValue quiet="Music apps are off on this server" />
			{:else}
				<SettingsValue
					text={on.map((p) => p.label).join(' and ')}
					quiet={off.length > 0
						? `${off.map((p) => p.label).join(' and ')} apps are off`
						: undefined}
				/>
			{/if}
		{/snippet}
		{#each on as protocol (protocol.label)}
			<div class="flex max-w-xl flex-col gap-2">
				<Field label="{protocol.label} server address">
					{#snippet children(control)}
						<div class="join w-full">
							<Input
								{...control}
								label="{protocol.label} server address"
								mono
								class="join-item flex-1"
								readonly
								value={protocol.url}
							/>
							<IconButton
								label="Copy {protocol.label} address"
								icon={Copy}
								variant="neutral"
								shape="square"
								class="join-item"
								onclick={() => copy(protocol.url)}
							/>
						</div>
					{/snippet}
				</Field>
				<p class="text-sm text-muted">
					Username <span class="font-mono text-base-content">{username || 'your username'}</span>,
					with an app-password as the password. Works with {protocol.clients}.
				</p>
			</div>
		{/each}
		{#each off as protocol (protocol.label)}
			<p class="text-sm text-muted">
				{protocol.label} apps are off on this server.
				{#if authStore.isAdmin}
					<a class="link" href={settingsHref('music-apps')}>Turn them on in Settings</a>
				{:else}
					An admin can turn them on in Settings.
				{/if}
			</p>
		{/each}
	</SettingsRow>
	<SettingsRow block="public-playlists" note="Show public playlists from others in your apps.">
		{#snippet control()}
			<ToggleRow
				bare
				label="Other people's playlists"
				disabled={!choices.data || saveChoices.isPending}
				bind:checked={
					() => current.include_public_playlists,
					(include) => void save({ include_public_playlists: include })
				}
			/>
		{/snippet}
	</SettingsRow>
	<SettingsRow block="smart-playlists" note="Show your smart playlists in your apps, read-only.">
		{#snippet control()}
			<ToggleRow
				bare
				label="Smart playlists"
				disabled={!choices.data || saveChoices.isPending}
				bind:checked={
					() => current.include_smart_playlists,
					(include) => void save({ include_smart_playlists: include })
				}
			/>
		{/snippet}
	</SettingsRow>
</div>

{#if showShares}
	<div class="dn-set-rows">
		<SettingsRow block="my-share-links">
			{#snippet value()}
				{#if shareList.length === 0}
					<SettingsValue quiet="None" />
				{:else}
					<SettingsValue
						text="{shareList.length} active"
						quiet={nextEnd ? `next ends ${formatShareDate(nextEnd)}` : undefined}
					/>
				{/if}
			{/snippet}
			<ProfileShareLinks />
		</SettingsRow>
	</div>
{/if}

<p class="text-sm text-muted">Choices save by themselves, for you only.</p>
