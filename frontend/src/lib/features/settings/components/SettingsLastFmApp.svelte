<!--
	The server's Last.fm app key and its switch: the Last.fm row on Settings >
	Services. People link their own account on their profile.
-->
<script lang="ts">
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createSaveLastFmSettingsMutation,
		createVerifyLastFmMutation,
		getLastFmSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { ExternalLink } from 'lucide-svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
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

<QueryBoundary query={section} what="the Last.fm settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<p class="text-sm text-muted">
				One key for everyone, so people can link Last.fm on their
				<a href={profileHref('my-lastfm')} class="link link-primary">profile</a>. Leave it empty and
				each person adds their own.
			</p>
			<div class="grid gap-4 md:grid-cols-2">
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
			</div>
			<p class="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted">
				<a
					href={outsideLink('https://www.last.fm/api/account/create')}
					target="_blank"
					rel="noopener noreferrer"
					class="inline-flex items-center gap-1 hover:text-title"
				>
					<ExternalLink class="size-3" aria-hidden="true" /> Create a Last.fm API key
				</a>
				<span>Existing keys scrobble free. Last.fm requires Pro once to create a new key.</span>
			</p>
			{#if section.bar.joined}
				<SaveBar {...section.bar} testLabel="Test connection" />
				<ToggleRow label="Allow Last.fm scrobbling" bind:checked={draft.enabled} />
			{:else}
				<ToggleRow label="Allow Last.fm scrobbling" bind:checked={draft.enabled} />
				<SaveBar {...section.bar} testLabel="Test connection" />
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
