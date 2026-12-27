<!--
	Settings > Services > Notifications: shared ntfy server setup and the
	instance-wide master switch, joined to the Services page bar. Setup-first
	order: ntfy server fields, Test ntfy server, then Allow notifications.
	Switching ntfy_server to a different host shows a 1px amber warning note
	before saving.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import {
		createSaveNotificationSettingsMutation,
		createTestNtfyServerMutation,
		getNotificationSettingsQuery,
		type NotificationSettings
	} from '$lib/features/notifications/queries/notifications.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { ntfyOriginKey } from './deliveryWords';

	const saveRaw = createSaveNotificationSettingsMutation();
	const probe = createTestNtfyServerMutation();

	const saveAdapter = {
		get isPending() {
			return saveRaw.isPending;
		},
		mutateAsync: async (body: NotificationSettings): Promise<NotificationSettings> => {
			const saved = await saveRaw.mutateAsync(body);
			if (saved.paused_user_ntfy_count > 0) {
				const n = saved.paused_user_ntfy_count;
				toastStore.show({
					message: `Paused ntfy notifications for ${n} ${n === 1 ? 'person' : 'people'} after changing the ntfy server.`,
					type: 'warning'
				});
			}
			return saved.settings;
		}
	};

	const section = createSettingsSection(getNotificationSettingsQuery(), saveAdapter, {
		test: async (draft) => {
			const server = draft.ntfy_server.trim();
			if (!server) {
				return { passed: false, message: 'Enter an ntfy server address first.' };
			}
			try {
				const result = await probe.mutateAsync({
					ntfy_server: server,
					ntfy_allow_lan: draft.ntfy_allow_lan,
					ntfy_token: draft.ntfy_token
				});
				return { passed: result.ok, message: result.message };
			} catch (error) {
				if (error instanceof ApiError && error.status === 429) {
					return { passed: false, message: 'Wait a few seconds before sending another test.' };
				}
				throw error;
			}
		}
	});

	const hostChanged = $derived.by(() => {
		const savedServer = section.saved?.ntfy_server?.trim() ?? '';
		const draftServer = section.draft?.ntfy_server?.trim() ?? '';
		if (!savedServer) return false;
		return ntfyOriginKey(savedServer) !== ntfyOriginKey(draftServer);
	});
</script>

<QueryBoundary query={section} what="the notification settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<div class="grid gap-4 md:grid-cols-2">
				<TextField
					label="ntfy server"
					type="url"
					mono
					placeholder="https://ntfy.sh"
					help="Leave blank if you only use Discord or generic webhooks."
					bind:value={draft.ntfy_server}
					error={section.fieldError('ntfy_server', 'ntfy server')}
				/>
				{#if draft.ntfy_server.trim() || draft.ntfy_token || section.fieldError('ntfy_token', 'ntfy access token')}
					<SecretField
						label="ntfy access token"
						mask={SECRET_MASK}
						placeholder="tk_... (optional)"
						help="Sent as a Bearer token when your ntfy server requires auth."
						bind:value={draft.ntfy_token}
						error={section.fieldError('ntfy_token', 'ntfy access token')}
					/>
				{/if}
			</div>

			{#if draft.ntfy_server.trim()}
				<ToggleRow
					label="Allow private / LAN server"
					description="Allow a self-hosted ntfy server on your local network or over plain http://."
					bind:checked={draft.ntfy_allow_lan}
				/>
			{/if}

			{#if hostChanged}
				<Card variant="note" tone="warning" padding="sm">
					<div class="flex items-start gap-2.5">
						<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
						<p class="text-sm">
							Changing the ntfy server requires clearing or re-entering any saved access token
							before saving or testing, pauses every person's ntfy topic, and drops unsent ntfy
							alerts.
						</p>
					</div>
				</Card>
			{/if}

			{#if section.bar.joined}
				<SaveBar
					{...section.bar}
					disabled={section.bar.disabled || !draft.ntfy_server.trim()}
					testLabel="Test ntfy server"
				/>
				<ToggleRow
					label="Allow notifications"
					description="Send outbound ntfy, Discord, and webhook alerts across the server."
					bind:checked={draft.enabled}
				/>
			{:else}
				<ToggleRow
					label="Allow notifications"
					description="Send outbound ntfy, Discord, and webhook alerts across the server."
					bind:checked={draft.enabled}
				/>
				<SaveBar {...section.bar} testLabel="Test ntfy server" />
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
