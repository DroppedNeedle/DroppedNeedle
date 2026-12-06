<!--
	Where the caller's notices go (a topic on the admin's ntfy server, a
	Discord webhook, or both) and which ones they want. The webhook comes
	back masked; saving the mask keeps it. Test sends to what is saved.
-->
<script lang="ts">
	import {
		createSaveMyNotificationsMutation,
		createTestMyNotificationsMutation,
		getMyNotificationsQuery,
		type TestSendResult
	} from '$lib/features/profile/queries/notifications.svelte';
	import { ApiError } from '$lib/api/errors';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const sendTest = createTestMyNotificationsMutation();

	const said: Record<TestSendResult, string> = {
		sent: 'sent',
		not_set: 'not set',
		refused: 'refused',
		unavailable: 'did not answer'
	};

	const section = createSettingsSection(
		getMyNotificationsQuery(),
		createSaveMyNotificationsMutation(),
		{
			test: async () => {
				try {
					const result = await sendTest.mutateAsync();
					return {
						passed: result.ntfy === 'sent' || result.discord === 'sent',
						message: `ntfy: ${said[result.ntfy]}. Discord: ${said[result.discord]}.`
					};
				} catch (error) {
					const message =
						error instanceof ApiError && error.status === 409
							? error.message
							: 'Could not send a test.';
					return { passed: false, message };
				}
			}
		}
	);
</script>

<QueryBoundary query={section} what="your notification settings">
	{#snippet children(draft)}
		<div class="pf-box flex flex-col gap-4 px-4 py-4">
			{#if !draft.available}
				<p class="text-sm text-muted">
					Notifications are switched off on this server. What you set here is kept for when an admin
					turns them on.
				</p>
			{/if}

			<TextField
				label="ntfy topic"
				mono
				placeholder="a hard-to-guess name"
				help={`Subscribe to this topic on ${draft.ntfy_server || 'the server'} in the ntfy app. Anyone who knows the name can read it.`}
				bind:value={draft.ntfy_topic}
				maxlength={64}
				error={section.fieldError('ntfy_topic', 'ntfy topic')}
			/>

			<SecretField
				label="Discord webhook"
				mask={SECRET_MASK}
				placeholder="https://discord.com/api/webhooks/..."
				help="In Discord: the channel's settings, Integrations, Webhooks, Copy Webhook URL."
				bind:value={draft.discord_webhook}
				error={section.fieldError('discord_webhook', 'Discord webhook')}
			/>

			<ToggleRow label="When a request is in the library" bind:checked={draft.on_request_ready} />
			<ToggleRow label="When a request fails" bind:checked={draft.on_request_failed} />

			<SaveBar {...section.bar} testLabel="Send a test" />
		</div>
	{/snippet}
</QueryBoundary>
