<script lang="ts">
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createSaveNotificationSettingsMutation,
		getNotificationSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	// The switch for notices and the ntfy server people's topics live on.
	// Each person picks their own topic, Discord webhook and notices on their
	// profile. The token comes back masked; saving the mask keeps it.
	const section = createSettingsSection(
		getNotificationSettingsQuery(),
		createSaveNotificationSettingsMutation()
	);
</script>

<div class="space-y-5">
	<SettingsPaneHeader
		title="Notifications"
		description="Tell people on their phones when a request reaches the library or fails."
	/>
	<Card variant="bordered">
		<div class="mt-2 flex flex-col gap-4">
			<div class="rounded-xl border border-info/20 bg-info/5 p-3 text-sm text-muted">
				Each person chooses an ntfy topic, a Discord webhook or both on their
				<a href={withBasePath('/profile')} class="link link-primary">profile</a>.
			</div>

			<QueryBoundary query={section} what="the notification settings">
				{#snippet children(draft)}
					<div class="flex flex-col gap-4">
						<ToggleRow label="Send notifications" bind:checked={draft.enabled} />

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

						<SaveBar {...section.bar} />
					</div>
				{/snippet}
			</QueryBoundary>
		</div>
	</Card>
</div>
