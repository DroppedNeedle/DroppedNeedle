<script lang="ts">
	import { settingsBlock } from './settingsLanding';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import {
		createSaveJellyfinSettingsMutation,
		createVerifyJellyfinMutation,
		getJellyfinSettingsQuery,
		type JellyfinVerifyResult
	} from '$lib/features/settings/queries/JellyfinSettingsQueries.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { useSuggestion } from './setup/suggest.svelte';

	const verify = createVerifyJellyfinMutation();
	let users = $state<JellyfinVerifyResult['users']>([]);

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const section = createSettingsSection(
		getJellyfinSettingsQuery(),
		createSaveJellyfinSettingsMutation(),
		{
			refreshIntegration: true,
			test: async (draft) => {
				users = [];
				if (!draft.jellyfin_url || !draft.api_key) {
					return { passed: false, message: 'Add the URL and API key first.' };
				}
				const result = await verify.mutateAsync(draft);
				users = result.users;
				if (result.success && !draft.user_id && users.length > 0) draft.user_id = users[0].id;
				return { passed: result.success, message: result.message };
			}
		}
	);
	useSuggestion(
		section,
		() => suggested,
		// Switching it on waits for a passed Test, so only the address is filled.
		(draft, url) => {
			if (!draft.jellyfin_url.trim()) draft.jellyfin_url = url;
		}
	);

	// The switches stay locked until a test passes, unless already on.
	const enableLocked = $derived(!section.testPassed && !section.saved?.enabled);
	const loginLocked = $derived(!section.testPassed && !section.saved?.login_enabled);
</script>

<div class="space-y-5">
	<SettingsPaneHeader
		title="Jellyfin"
		description="Recently played and favorites from your server."
	/>
	<Card variant="bordered" as="section" {@attach settingsBlock('jellyfin')}>
		<QueryBoundary query={section} what="the Jellyfin settings">
			{#snippet children(draft)}
				<div class="mt-2 flex flex-col gap-5">
					<TextField
						label="Jellyfin URL"
						type="url"
						mono
						placeholder="http://jellyfin:8096"
						bind:value={draft.jellyfin_url}
						error={section.fieldError('jellyfin_url', 'Jellyfin URL')}
					/>
					<div class="grid gap-4 md:grid-cols-2">
						<SecretField
							label="API key"
							mask={SECRET_MASK}
							placeholder="Your Jellyfin API key"
							help="Dashboard → API Keys → Create"
							bind:value={draft.api_key}
							error={section.fieldError('api_key', 'API key')}
						/>
						{#if users.length > 0}
							<SelectField
								label="User"
								bind:value={draft.user_id}
								options={users.map((user) => ({ value: user.id, label: user.name }))}
								error={section.fieldError('user_id', 'User')}
							/>
						{:else}
							<TextField
								label="User ID"
								mono
								placeholder="Test to pick a user"
								help="Test the connection to choose from a list."
								bind:value={draft.user_id}
								error={section.fieldError('user_id', 'User ID')}
							/>
						{/if}
					</div>

					<div class="flex flex-col gap-4 border-t border-base-300 pt-5">
						<ToggleRow
							label="Use Jellyfin"
							description={enableLocked
								? 'Test the connection first.'
								: 'Show recently played and favorite artists on Home.'}
							bind:checked={draft.enabled}
							disabled={enableLocked}
						/>
						<ToggleRow
							label="Sign in with Jellyfin"
							description={loginLocked
								? 'Test the connection first.'
								: 'People sign in with their Jellyfin account.'}
							bind:checked={draft.login_enabled}
							disabled={loginLocked}
						/>
					</div>

					<SaveBar {...section.bar} testLabel="Test connection" />
				</div>
			{/snippet}
		</QueryBoundary>
	</Card>
</div>
