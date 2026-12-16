<script lang="ts">
	import { settingsBlock } from './settingsLanding';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import { CloudDownload } from 'lucide-svelte';

	import { getLidarrImportConfigQuery } from '$lib/features/settings/queries/lidarr-import.svelte';
	import {
		createSaveLidarrConfigMutation,
		createTestLidarrMutation
	} from '$lib/features/settings/queries/lidarr-import.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { fillConnection, useSuggestion } from './setup/suggest.svelte';
	import LidarrImportSyncCard from './LidarrImportSyncCard.svelte';

	const test = createTestLidarrMutation();

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const section = createSettingsSection(
		getLidarrImportConfigQuery(),
		createSaveLidarrConfigMutation(),
		{
			test: async (draft) => {
				const result = await test.mutateAsync(draft);
				return { passed: result.valid, message: result.message };
			}
		}
	);
	useSuggestion(
		section,
		() => suggested,
		(draft, url) => fillConnection(draft, url, false)
	);

	// Locked until a connection is saved. The masked config returns an empty
	// api_key when nothing is stored, so a non-empty pair means configured.
	const unlocked = $derived(
		(section.saved?.url ?? '').trim() !== '' && (section.saved?.api_key ?? '') !== ''
	);
</script>

<section class="space-y-4">
	<SettingsPaneHeader
		title="Lidarr Import"
		description="Sync your monitored Lidarr artists into your follows, so you don't have to re-follow them by hand. Lidarr stays independent - this reads your monitored list, it doesn't manage anything."
	/>

	<Card variant="bordered" padding="none" {@attach settingsBlock('lidarr-import')}>
		<div>
			<div class="flex items-center gap-3 p-4">
				<div class="grid size-12 place-items-center rounded-2xl bg-base-300/60">
					<CloudDownload class="size-6 text-accent" aria-hidden="true" />
				</div>
				<div>
					<h3 class="text-lg font-bold">Connection</h3>
					<p class="text-sm text-muted">
						Save your Lidarr address and API key to unlock artist sync below.
					</p>
				</div>
			</div>

			<QueryBoundary query={section} what="the Lidarr connection">
				{#snippet children(draft)}
					<div class="space-y-4 border-t border-base-300 p-5">
						<TextField
							label="URL"
							mono
							placeholder="http://lidarr:8686"
							help="Your Lidarr address. A plain http:// LAN URL is fine."
							bind:value={draft.url}
							error={section.fieldError('url', 'URL')}
						/>

						<SecretField
							label="API key"
							mask={SECRET_MASK}
							placeholder="Lidarr → Settings → General → Security → API Key"
							bind:value={draft.api_key}
							error={section.fieldError('api_key', 'API key')}
						/>

						<SaveBar {...section.bar} disabled={!draft.url.trim()} />
					</div>
				{/snippet}
			</QueryBoundary>
		</div>
	</Card>

	<LidarrImportSyncCard {unlocked} />
</section>
