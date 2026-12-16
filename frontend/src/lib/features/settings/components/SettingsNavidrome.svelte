<!--
	The Navidrome connection, setup first: address and sign-in, Test, then
	the switch, locked until a Test passes unless already on. Under it,
	playlist export. The Navidrome row on Settings > Services; the setup guide
	shows it with its own Save. Sync now reads the saved settings, so it waits
	while an edit is unsaved.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createNavidromePlaylistSyncMutation,
		createSaveNavidromeSettingsMutation,
		createVerifyNavidromeMutation,
		getNavidromeSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { ApiError } from '$lib/api/errors';
	import type { components } from '$lib/api/v3/openapi';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { useSuggestion } from './setup/suggest.svelte';

	type NavidromePlaylistSyncResult = components['schemas']['PlaylistSyncResult'];

	const verify = createVerifyNavidromeMutation();

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const section = createSettingsSection(
		getNavidromeSettingsQuery(),
		createSaveNavidromeSettingsMutation(),
		{
			refreshIntegration: true,
			test: async (draft) => {
				if (!draft.navidrome_url || !draft.username || !draft.password) {
					return { passed: false, message: 'Add the URL, username and password first.' };
				}
				const result = await verify.mutateAsync(draft);
				return { passed: result.valid, message: result.message };
			}
		}
	);
	useSuggestion(
		section,
		() => suggested,
		// Switching it on waits for a passed Test, so only the address is filled.
		(draft, url) => {
			if (!draft.navidrome_url.trim()) draft.navidrome_url = url;
		}
	);

	// The switch stays locked until a test passes, unless already on.
	const enableLocked = $derived(!section.testPassed && !section.saved?.enabled);

	const playlistSync = createNavidromePlaylistSyncMutation();
	let syncing = $state(false);
	let syncResult = $state<NavidromePlaylistSyncResult | null>(null);

	async function syncPlaylists() {
		syncing = true;
		syncResult = null;
		try {
			syncResult = await playlistSync.mutateAsync();
		} catch (error) {
			syncResult = {
				success: false,
				message:
					error instanceof ApiError
						? error.message
						: 'Playlist sync failed. Check the DroppedNeedle logs.',
				written: 0,
				unchanged: 0,
				removed: 0,
				removal_failures: 0,
				skipped_empty: 0,
				skipped_not_ours: 0,
				tracks_missing_files: 0,
				tracks_unrepresentable: 0
			};
		} finally {
			syncing = false;
		}
	}
</script>

{#snippet useSwitch(draft: { enabled: boolean })}
	<ToggleRow
		label="Use Navidrome"
		description={enableLocked
			? 'Test the connection first.'
			: 'Play your Navidrome library here, with recently played and favourites.'}
		bind:checked={draft.enabled}
		disabled={enableLocked}
	/>
{/snippet}

<QueryBoundary query={section} what="the Navidrome settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<TextField
				label="Navidrome URL"
				type="url"
				mono
				placeholder="http://navidrome:4533"
				bind:value={draft.navidrome_url}
				error={section.fieldError('navidrome_url', 'Navidrome URL')}
			/>
			<div class="grid gap-4 md:grid-cols-2">
				<TextField
					label="Username"
					placeholder="Your Navidrome username"
					bind:value={draft.username}
					error={section.fieldError('username', 'Username')}
				/>
				<SecretField
					label="Password"
					mask={SECRET_MASK}
					placeholder="Your Navidrome password"
					bind:value={draft.password}
					error={section.fieldError('password', 'Password')}
				/>
			</div>
			{#if section.bar.joined}
				<SaveBar {...section.bar} testLabel="Test connection" />
				{@render useSwitch(draft)}
			{:else}
				{@render useSwitch(draft)}
			{/if}

			<section class="flex flex-col gap-3 rounded-field border border-line p-4">
				<h4 class="dn-set-kicker">Playlist export</h4>
				<ToggleRow
					label="Export playlists to Navidrome"
					description="Writes an .m3u8 file per playlist into a folder Navidrome scans, and keeps it up to date."
					bind:checked={draft.playlist_sync_enabled}
				/>
				{#if draft.playlist_sync_enabled}
					<TextField
						label="Playlist folder"
						mono
						placeholder="/music/playlists"
						help="A folder inside the music library Navidrome scans."
						bind:value={draft.playlist_sync_path}
						error={section.fieldError('playlist_sync_path', 'Playlist folder')}
					/>
					<SelectField
						label="Which playlists"
						bind:value={draft.playlist_sync_scope}
						options={[
							{ value: 'public', label: 'Public playlists only' },
							{ value: 'all', label: 'All playlists' }
						]}
						error={section.fieldError('playlist_sync_scope', 'Which playlists')}
					/>
					{#if draft.playlist_sync_scope === 'all'}
						<p class="flex items-start gap-2 text-sm">
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
							<span>All playlists makes private ones visible to everyone on Navidrome.</span>
						</p>
					{/if}
					<ToggleRow
						label="Remove playlists I delete or hide"
						description="Only files DroppedNeedle exported."
						bind:checked={draft.playlist_sync_remove_deleted}
					/>
					<div class="flex flex-wrap items-center gap-3">
						<Button
							variant="outline"
							size="sm"
							loading={syncing}
							locked={section.dirty
								? 'Save first: Sync now uses the saved settings.'
								: !draft.playlist_sync_path
									? 'Add a playlist folder first.'
									: null}
							onclick={syncPlaylists}
						>
							Sync now
						</Button>
						{#if syncResult}
							<p
								class="min-w-0 flex-1 text-sm"
								class:text-success={syncResult.success}
								class:text-error={!syncResult.success}
								role="status"
							>
								{syncResult.message}
								{#if syncResult.removal_failures}
									Some files couldn't be removed and still show in Navidrome; the next sync tries
									again. Check the folder's permissions if this keeps happening.
								{/if}
							</p>
						{/if}
					</div>
				{/if}
			</section>

			{#if !section.bar.joined}
				<SaveBar {...section.bar} testLabel="Test connection" />
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
