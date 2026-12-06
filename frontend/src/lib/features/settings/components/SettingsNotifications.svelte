<!--
	The switch for notices and the ntfy server people's topics live on: the
	Notifications row on Settings > Services. Each person picks their own
	topic, Discord webhook and notices on their profile. The token comes back
	masked; saving the mask keeps it.
-->
<script lang="ts">
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createSaveNotificationSettingsMutation,
		getNotificationSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const section = createSettingsSection(
		getNotificationSettingsQuery(),
		createSaveNotificationSettingsMutation()
	);
</script>

<QueryBoundary query={section} what="the notification settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<p class="text-sm text-muted">
				Tell people on their phones when a request reaches the library or fails. Each person chooses
				an ntfy topic, a Discord webhook or both on their
				<a href={profileHref('my-notifications')} class="link link-primary">profile</a>.
			</p>
			<TextField
				label="ntfy server"
				type="url"
				mono
				placeholder="https://ntfy.sh"
				help="ntfy.sh, or your own ntfy server."
				bind:value={draft.ntfy_server}
				error={section.fieldError('ntfy_server', 'ntfy server')}
			/>
			<SecretField
				label="ntfy access token"
				mask={SECRET_MASK}
				placeholder="tk_..."
				help="Only for a server that needs one to publish."
				bind:value={draft.ntfy_token}
				error={section.fieldError('ntfy_token', 'ntfy access token')}
			/>
			<ToggleRow label="Send notifications" bind:checked={draft.enabled} />
			<SaveBar {...section.bar} />
		</div>
	{/snippet}
</QueryBoundary>
