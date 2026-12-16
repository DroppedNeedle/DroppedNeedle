<script lang="ts">
	import { settingsBlock } from './settingsLanding';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createSaveLastFmSettingsMutation,
		createVerifyLastFmMutation,
		getLastFmSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { ExternalLink } from 'lucide-svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	// The instance switch and the server's Last.fm app key pair. Users link
	// their own account and pick scrobble toggles in the profile's "Scrobbling
	// & Discovery" card. A user's own key pair, when saved, wins over this one
	// for that user. The secrets come back masked; saving the mask keeps the
	// stored value, and testing the mask tests the stored value.
	const verify = createVerifyLastFmMutation();

	const section = createSettingsSection(
		getLastFmSettingsQuery(),
		createSaveLastFmSettingsMutation(),
		{
			refreshIntegration: true,
			test: async (draft) => {
				if (!draft.api_key) return { passed: false, message: 'Add an API key first.' };
				const result = await verify.mutateAsync(draft);
				return { passed: result.valid, message: result.message };
			}
		}
	);
</script>

<div class="space-y-5">
	<SettingsPaneHeader
		title="Last.fm"
		description="Scrobbling and Now Playing for the whole server."
	/>
	<Card variant="bordered" {@attach settingsBlock('lastfm')}>
		<div class="mt-2 flex flex-col gap-4">
			<div class="rounded-xl border border-info/20 bg-info/5 p-3 text-sm text-muted">
				Save one Last.fm API key and shared secret here so users can link and scrobble from their
				<a href={withBasePath('/profile')} class="link link-primary">profile</a>. Leave these blank
				to let users enter their own.
			</div>

			<QueryBoundary query={section} what="the Last.fm settings">
				{#snippet children(draft)}
					<div class="flex flex-col gap-4">
						<ToggleRow label="Allow Last.fm scrobbling" bind:checked={draft.enabled} />

						<SecretField
							label="API key"
							mask={SECRET_MASK}
							placeholder="Last.fm API key"
							bind:value={draft.api_key}
							error={section.fieldError('api_key', 'API key')}
						/>

						<SecretField
							label="Shared secret"
							mask={SECRET_MASK}
							placeholder="Shared secret"
							bind:value={draft.shared_secret}
							error={section.fieldError('shared_secret', 'Shared secret')}
						/>

						<div class="space-y-1">
							<a
								href="https://www.last.fm/api/account/create"
								target="_blank"
								rel="noopener noreferrer"
								class="flex w-fit items-center gap-1 text-xs text-muted transition-colors hover:text-primary"
							>
								<ExternalLink class="h-3 w-3" /> Create a Last.fm API key
							</a>
							<p class="text-xs text-muted">
								Existing keys scrobble free. Last.fm requires Pro once to create a new key.
							</p>
						</div>

						<SaveBar {...section.bar} testLabel="Test connection" />
					</div>
				{/snippet}
			</QueryBoundary>
		</div>
	</Card>
</div>
