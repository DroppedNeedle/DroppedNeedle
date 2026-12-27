<!--
	YouTube: the YouTube row on Settings > Services. Its switch turns on links
	and search, which need no key; with it on, the optional API part finds
	links by itself once its key passes Test.
-->
<script lang="ts">
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createSaveYouTubeSettingsMutation,
		createVerifyYouTubeMutation,
		getYouTubeSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const verify = createVerifyYouTubeMutation();

	const section = createSettingsSection(
		getYouTubeSettingsQuery(),
		createSaveYouTubeSettingsMutation(),
		{
			refreshIntegration: true,
			test: async (draft) => {
				if (!draft.api_key) return { passed: false, message: 'Add an API key first.' };
				const result = await verify.mutateAsync(draft);
				return { passed: result.valid, message: result.message };
			}
		}
	);

	// The API switch stays locked until a test passes, unless already on.
	const apiLocked = $derived(!section.testPassed && !section.saved?.api_enabled);
</script>

<QueryBoundary query={section} what="the YouTube settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<ToggleRow
				label="Use YouTube"
				description="Links on album pages and YouTube search. No key needed."
				bind:checked={draft.enabled}
			/>
			{#if draft.enabled}
				<section class="flex flex-col gap-3 border-t border-line pt-4">
					<h4 class="dn-set-kicker">YouTube API (optional)</h4>
					<p class="text-sm text-muted">
						Finds album and track links by itself. A free key comes from the
						<a
							href={outsideLink(
								'https://console.cloud.google.com/apis/library/youtube.googleapis.com'
							)}
							target="_blank"
							rel="noopener noreferrer"
							class="link link-primary"
						>
							Google Cloud Console
						</a>.
					</p>
					<SecretField
						label="YouTube API key"
						mask={SECRET_MASK}
						placeholder="Your YouTube Data API v3 key"
						bind:value={draft.api_key}
						error={section.fieldError('api_key', 'YouTube API key')}
					/>
					{#if section.bar.joined}<SaveBar {...section.bar} testLabel="Test key" />{/if}
					<ToggleRow
						label="Find links automatically"
						description={apiLocked
							? 'Test the key first.'
							: 'About 100 lookups a day are free. Default 80.'}
						bind:checked={draft.api_enabled}
						disabled={apiLocked}
						reserveControl
					>
						{#snippet control()}
							{#if draft.api_enabled}
								<span class="text-xs text-muted">Lookups a day</span>
								<div class="w-28 shrink-0">
									<NumberField
										bare
										size="sm"
										label="Lookups a day"
										min={1}
										max={10000}
										bind:value={draft.daily_quota_limit}
										error={section.fieldError('daily_quota_limit', 'Lookups a day')}
									/>
								</div>
							{/if}
							{#if section.fieldError('daily_quota_limit', 'Lookups a day')}
								<p class="w-full text-sm text-error" role="alert">
									{section.fieldError('daily_quota_limit', 'Lookups a day')}
								</p>
							{/if}
						{/snippet}
					</ToggleRow>
				</section>
			{:else if section.fieldError('api_key', 'YouTube API key') || section.fieldError('daily_quota_limit', 'Lookups a day')}
				<p class="text-sm text-error" role="alert">
					{section.fieldError('api_key', 'YouTube API key') ??
						section.fieldError('daily_quota_limit', 'Lookups a day')}
				</p>
			{/if}
			{#if !section.bar.joined}<SaveBar {...section.bar} testLabel="Test key" />{/if}
		</div>
	{/snippet}
</QueryBoundary>
