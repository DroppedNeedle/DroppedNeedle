<script lang="ts">
	import { settingsBlock } from './settingsLanding';
	import { Plus, Smartphone, Trash2 } from 'lucide-svelte';

	import {
		createSaveAppConnectSettingsMutation,
		getAppConnectSettingsQuery
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import type {
		AppConnectAccess,
		AppConnectSettings
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	// The server's limit on listed apps.
	const MAX_APPS = 8;
	const accessOptions: { value: AppConnectAccess; label: string }[] = [
		{ value: 'app_password', label: 'App-password (Subsonic and Jellyfin)' },
		{ value: 'device_session', label: 'Device session (DroppedNeedle API)' }
	];
	const accessHelp: Record<AppConnectAccess, string> = {
		app_password: 'Works with the Subsonic and Jellyfin APIs.',
		device_session: "Uses the DroppedNeedle API with the person's role, admin included."
	};

	const section = createSettingsSection(
		getAppConnectSettingsQuery(),
		createSaveAppConnectSettingsMutation(),
		{
			normalize: (draft: AppConnectSettings) => ({
				clients: draft.clients.map((client) => {
					const deviceAuthorization =
						client.credential_kind === 'device_session' && (client.device_authorization ?? false);
					return {
						client_id: client.client_id.trim(),
						name: client.name.trim(),
						credential_kind: client.credential_kind ?? 'app_password',
						device_authorization: deviceAuthorization,
						in_app_approval: deviceAuthorization && (client.in_app_approval ?? false),
						redirect_uris: client.redirect_uris.map((uri) => uri.trim()).filter(Boolean)
					};
				})
			})
		}
	);
</script>

<Card variant="bordered" {@attach settingsBlock('sign-in-from-apps')}>
	{#snippet header()}
		<CardTitle as="h3" class="text-base">
			<Smartphone class="h-4 w-4" aria-hidden="true" />
			Sign-in from apps
		</CardTitle>
	{/snippet}
	<p class="text-sm text-muted">
		Apps listed here can sign people in through the browser or with a code. Off while the list is
		empty.
	</p>
	<QueryBoundary query={section} what="the app sign-in settings">
		{#snippet children(draft)}
			<fieldset
				disabled={section.saving}
				aria-label="App registrations"
				class="mt-3 flex flex-col gap-4"
			>
				{#each draft.clients as client, index (index)}
					<Card variant="raised" padding="sm">
						<div class="flex flex-col gap-3">
							<div class="grid gap-3 sm:grid-cols-2">
								<TextField label="Client ID" mono bind:value={client.client_id} />
								<TextField label="Name" bind:value={client.name} />
							</div>
							<SelectField
								label="Access type"
								options={accessOptions}
								bind:value={
									() => client.credential_kind ?? 'app_password',
									(value) => (client.credential_kind = value)
								}
								help={accessHelp[client.credential_kind ?? 'app_password']}
							/>
							{#if client.credential_kind === 'device_session'}
								<ToggleRow
									label="Sign in with a code"
									description="Needs an HTTPS public address (Security)."
									reserveControl
									bind:checked={
										() => client.device_authorization ?? false,
										(value) => {
											client.device_authorization = value;
											if (!value) {
												client.in_app_approval = false;
											}
										}
									}
								>
									{#snippet control()}
										{#if client.device_authorization}
											<ToggleRow
												leading
												label="Approve codes in the app"
												bind:checked={
													() => client.in_app_approval ?? false,
													(value) => (client.in_app_approval = value)
												}
											/>
										{/if}
									{/snippet}
								</ToggleRow>
							{/if}
							<TextAreaField
								label="Return addresses"
								help={client.credential_kind === 'device_session' && client.device_authorization
									? 'Optional for apps that only sign in by device code.'
									: 'One per line, matched exactly.'}
								mono
								rows={2}
								value={client.redirect_uris.join('\n')}
								oninput={(text) => (client.redirect_uris = text.split('\n'))}
							/>
							<div>
								<Button
									variant="danger-ghost"
									size="xs"
									icon={Trash2}
									aria-label={`Remove ${client.name || 'this app'}`}
									onclick={() => draft.clients.splice(index, 1)}
								>
									Remove
								</Button>
							</div>
						</div>
					</Card>
				{/each}
				<div>
					<Button
						size="sm"
						icon={Plus}
						disabled={draft.clients.length >= MAX_APPS}
						onclick={() =>
							draft.clients.push({
								client_id: '',
								name: '',
								redirect_uris: [],
								credential_kind: 'app_password'
							})}
					>
						Add app
					</Button>
				</div>
				<SaveBar {...section.bar} />
			</fieldset>
		{/snippet}
	</QueryBoundary>
</Card>
