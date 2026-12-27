<!--
	Settings > Apps and keys as folded rows with one save for the page: the
	music app protocols, every person's app-passwords, apps that may sign
	people in, API keys and the Wrapped API key. Music apps is a form over
	the Connect Apps record, whose share link fields are on Sign-in and
	access and go back as last read. Revoking and creating keys act at once.
-->
<script lang="ts">
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import { Trash2 } from 'lucide-svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { getApiKeysQuery } from '$lib/features/settings/queries/apiKeys.svelte';
	import {
		createAdminRevokeAppPasswordMutation,
		getAdminAppPasswordsQuery,
		getAppConnectSettingsQuery,
		type AdminAppPasswordView
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import { getWrappedSettingsQuery } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import SettingsApiKeys from './SettingsApiKeys.svelte';
	import SettingsAppConnect from './SettingsAppConnect.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import SettingsWrapped from './SettingsWrapped.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import { createConnectAppsForm, MUSIC_APPS_FIELDS } from './splitRecords.svelte';

	const page = createSettingsPage('apps');
	const apps = createConnectAppsForm(MUSIC_APPS_FIELDS);
	const rosterQuery = getAdminAppPasswordsQuery();
	const appConnectQuery = getAppConnectSettingsQuery();
	const keysQuery = getApiKeysQuery();
	const wrappedQuery = getWrappedSettingsQuery();
	const adminRevoke = createAdminRevokeAppPasswordMutation();
	const phone = new MediaQuery('max-width: 639px');

	let pendingRevoke = $state<AdminAppPasswordView | null>(null);

	async function confirmRevoke() {
		const target = pendingRevoke;
		if (!target) return;
		try {
			await adminRevoke.mutateAsync({ id: target.id, userId: target.user_id });
			toastStore.show({ message: `Revoked "${target.name}"`, type: 'success' });
		} catch (error) {
			toastStore.fromError(error, 'Could not revoke app-password');
		} finally {
			pendingRevoke = null;
		}
	}

	function formatDate(unixSeconds: number | null | undefined): string {
		if (!unixSeconds) return 'Never';
		return new Date(unixSeconds * 1000).toLocaleDateString();
	}

	const plural = (count: number, one: string, many = `${one}s`) =>
		`${count.toLocaleString()} ${count === 1 ? one : many}`;
	const saved = $derived(apps.saved);
	const protocols = $derived(
		saved && [
			{ label: 'OpenSubsonic', on: saved.subsonic_enabled },
			{ label: 'Jellyfin-compatible', on: saved.jellyfin_enabled },
			{ label: 'Transcoding', on: saved.transcoding_enabled }
		]
	);
	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="apps" />

	<div class="dn-set-rows">
		<SettingsRow block="music-apps" chip={!saved && apps.isError ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!saved && !apps.isError}
					failed={!saved && apps.isError}
					pills={protocols || undefined}
				/>
			{/snippet}
			<QueryBoundary query={apps} what="the music app settings">
				{#snippet children(draft)}
					<p class="text-sm text-muted">
						For everyone on this server. Each person makes their own app-password in
						<a href={profileHref('my-app-passwords')} class="link link-primary">Profile</a>.
					</p>
					<ToggleRow
						label="OpenSubsonic API"
						description="Tested with Symfonium, Feishin and Arpeggi."
						bind:checked={draft.subsonic_enabled}
					/>
					<ToggleRow
						label="Jellyfin-compatible API"
						description="Tested with Finamp, Jellify and Manet."
						bind:checked={draft.jellyfin_enabled}
					/>
					<ToggleRow label="On-the-fly transcoding" bind:checked={draft.transcoding_enabled} />
					{#if draft.transcoding_enabled}
						<div class="grid gap-4 sm:grid-cols-2">
							<SelectField
								label="Default format"
								bind:value={draft.transcode_default_format}
								options={[
									{ value: 'mp3', label: 'MP3' },
									{ value: 'opus', label: 'Opus' }
								]}
								error={apps.fieldError('transcode_default_format', 'Default format')}
							/>
							<NumberField
								label="Max bitrate (kbps)"
								min={32}
								max={1411}
								bind:value={draft.transcode_max_bitrate_kbps}
								error={apps.fieldError('transcode_max_bitrate_kbps', 'Max bitrate (kbps)')}
							/>
						</div>
					{/if}
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
		<SettingsRow
			block="app-passwords"
			chip={!rosterQuery.data && rosterQuery.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!rosterQuery.data && !rosterQuery.isError}
					failed={!rosterQuery.data && rosterQuery.isError}
					text={rosterQuery.data?.length
						? `${plural(rosterQuery.data.length, 'app-password')} in use`
						: 'None yet'}
				/>
			{/snippet}
			<p class="text-sm text-muted">
				Everyone's, for oversight. Revoke any of them; the secret is never shown after it is made.
			</p>
			<QueryBoundary
				query={rosterQuery}
				what="the app-password list"
				isEmpty={(data) => data.length === 0}
			>
				{#snippet empty()}
					<p class="text-sm text-muted">No app-passwords have been created yet.</p>
				{/snippet}
				{#snippet children(roster)}
					{#if phone.current}
						<ul class="dn-app-pw__list">
							{#each roster as pw (pw.id)}
								<li class="dn-app-pw__row">
									<div class="min-w-0 flex-1 space-y-0.5">
										<p class="truncate text-sm font-medium">{pw.name}</p>
										<p class="truncate text-xs text-muted">
											{pw.owner_display_name}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>@{pw.owner_username}
										</p>
										<p class="font-mono text-xs tabular-nums text-muted">
											Created {formatDate(pw.created_at)}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>Used {formatDate(pw.last_used_at)}
										</p>
										{#if pw.last_client}
											<p class="truncate text-xs text-muted">Client: {pw.last_client}</p>
										{/if}
									</div>
									<Button
										variant="danger-ghost"
										size="sm"
										icon={Trash2}
										class="shrink-0 max-sm:min-h-11 pointer-coarse:min-h-11"
										aria-label={`Revoke ${pw.name} for ${pw.owner_username}`}
										onclick={() => (pendingRevoke = pw)}
									>
										Revoke
									</Button>
								</li>
							{/each}
						</ul>
					{:else}
						<div class="overflow-x-auto">
							<table class="table table-sm">
								<thead>
									<tr>
										<th>Owner</th>
										<th>Name</th>
										<th>Created</th>
										<th>Last used</th>
										<th>Last client</th>
										<th class="text-right">Action</th>
									</tr>
								</thead>
								<tbody>
									{#each roster as pw (pw.id)}
										<tr>
											<td>
												<span class="font-medium">{pw.owner_display_name}</span>
												<span class="block text-xs text-muted">@{pw.owner_username}</span>
											</td>
											<td class="font-medium">{pw.name}</td>
											<td class="font-mono text-xs tabular-nums">{formatDate(pw.created_at)}</td>
											<td class="font-mono text-xs tabular-nums">{formatDate(pw.last_used_at)}</td>
											<td>{pw.last_client ?? '-'}</td>
											<td class="text-right">
												<Button
													variant="danger-ghost"
													size="xs"
													icon={Trash2}
													aria-label={`Revoke ${pw.name} for ${pw.owner_username}`}
													onclick={() => (pendingRevoke = pw)}
												>
													Revoke
												</Button>
											</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{/if}
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow block="sign-in-from-apps">
			{#snippet value()}
				{@const clients = appConnectQuery.data?.clients}
				<SettingsValue
					loading={!clients && !appConnectQuery.isError}
					failed={!clients && appConnectQuery.isError}
					text={clients?.length ? plural(clients.length, 'app') : 'Off'}
					quiet={clients?.length ? clients.map((client) => client.name).join(', ') : undefined}
				/>
			{/snippet}
			<SettingsAppConnect />
		</SettingsRow>
		<SettingsRow block="api-keys">
			{#snippet value()}
				{@const keys = keysQuery.data?.keys}
				<SettingsValue
					loading={!keys && !keysQuery.isError}
					failed={!keys && keysQuery.isError}
					text={keys?.length ? plural(keys.length, 'key') : 'None yet'}
				/>
			{/snippet}
			<SettingsApiKeys />
		</SettingsRow>
		<SettingsRow block="wrapped-api">
			{#snippet value()}
				<SettingsValue
					loading={!wrappedQuery.data && !wrappedQuery.isError}
					failed={!wrappedQuery.data && wrappedQuery.isError}
					text={wrappedQuery.data?.api_key ? 'Key set' : 'Off'}
				/>
			{/snippet}
			<SettingsWrapped />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>

<ConfirmDialog
	bind:open={
		() => pendingRevoke !== null,
		(open) => {
			if (!open) pendingRevoke = null;
		}
	}
	title={`Revoke "${pendingRevoke?.name ?? ''}" for ${pendingRevoke?.owner_display_name ?? ''}?`}
	message="This disconnects their app immediately; they can create a new one in Profile > Apps and sharing."
	confirmLabel="Revoke"
	tone="danger"
	pending={adminRevoke.isPending}
	onconfirm={confirmRevoke}
/>

<style>
	.dn-app-pw__list {
		display: grid;
		margin: 0;
		padding: 0;
		list-style: none;
		border-top: 1px solid var(--dn-line);
	}
	.dn-app-pw__row {
		display: flex;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.75rem;
		padding: 0.625rem 0;
		border-bottom: 1px solid var(--dn-line);
	}
</style>
