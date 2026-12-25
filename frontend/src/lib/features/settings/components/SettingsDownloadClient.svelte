<!--
	The slskd connection, setup first: the address and key, where its
	downloads land, Test, then the switch that turns it on. On Settings >
	Sources it is the slskd row's body and saves with the page; in
	the setup guide it has its own Save.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import { CircleCheck, FolderTree, Info, TriangleAlert } from 'lucide-svelte';

	import {
		getDownloadClientConfigQuery,
		getDownloadClientStatusQuery,
		createSaveDownloadClientConfigMutation,
		createTestDownloadClientMutation
	} from '$lib/features/downloads/queries/DownloadClientQueries.svelte';
	import type { DownloadClientConfig } from '$lib/features/downloads/queries/DownloadClientQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { docsUrl } from '$lib/ui/docsUrl';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { fillConnection, useSuggestion } from './setup/suggest.svelte';

	const statusQuery = getDownloadClientStatusQuery();
	const test = createTestDownloadClientMutation();

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const section = createSettingsSection(
		getDownloadClientConfigQuery(),
		createSaveDownloadClientConfigMutation(),
		{
			test: async (draft) => {
				if (!draft.url.trim()) return { passed: false, message: 'Add the URL first.' };
				const result = await test.mutateAsync(draft);
				return {
					passed: result.valid,
					message: result.valid
						? `Connected${result.version ? ` · v${result.version}` : ''}`
						: result.message
				};
			}
		}
	);
	useSuggestion(
		section,
		() => suggested,
		(draft, url) => fillConnection(draft, url, true)
	);

	const mount = $derived(statusQuery.data?.mount);
	const mountAdvisory = $derived(statusQuery.data?.mount_advisory);
	const slskdDownloadsDir = $derived(statusQuery.data?.slskd_downloads_dir);

	// Mirror of the backend join (mount + sanitised subpath): the folder DroppedNeedle
	// actually looks in. Live from the form so typing updates it.
	function joinSubpath(mountPath: string, subpath: string): string {
		const parts = subpath
			.split(/[\\/]/)
			.map((p) => p.trim())
			.filter((p) => p && p !== '.' && p !== '..');
		return parts.length ? `${mountPath.replace(/\/+$/, '')}/${parts.join('/')}` : mountPath;
	}

	function trimSubpathToRelative(draft: DownloadClientConfig): void {
		const mountBase = mount?.path?.replace(/\/+$/, '') ?? '';
		let rest = (draft.downloads_subpath ?? '').replace(/\\/g, '/');
		if (mountBase && rest.includes(mountBase)) {
			rest = rest.slice(rest.indexOf(mountBase) + mountBase.length);
		}
		draft.downloads_subpath = rest
			.split('/')
			.map((p) => p.trim())
			.filter((p) => p && p !== '.' && p !== '..')
			.join('/');
	}

	const MOUNT_REASONS: Record<string, string> = {
		not_set: 'No slskd downloads folder is mounted into DroppedNeedle.',
		missing: "The mounted downloads folder doesn't exist.",
		not_writable:
			'The downloads mount is read-only - imports must remove source files after they are placed.'
	};
</script>

{#snippet note(icon: typeof Info, tone: 'warning' | 'info', body: Snippet)}
	{@const Icon = icon}
	<p class="flex items-start gap-2 text-sm">
		<Icon
			class="mt-0.5 size-4 shrink-0 {tone === 'warning' ? 'text-warning' : 'text-info'}"
			aria-hidden="true"
		/>
		<span class="min-w-0">{@render body()}</span>
	</p>
{/snippet}

<QueryBoundary query={section} what="the Soulseek settings">
	{#snippet loading()}
		<div class="skeleton h-28 w-full rounded-box"></div>
	{/snippet}
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<TextField
				label="slskd URL"
				mono
				bind:value={draft.url}
				placeholder="http://slskd:5030"
				error={section.fieldError('url', 'slskd URL')}
			/>
			<SecretField
				label="API key"
				mask={SECRET_MASK}
				bind:value={draft.api_key}
				placeholder="slskd API key"
				error={section.fieldError('api_key', 'API key')}
			/>

			<p class="text-sm text-muted">
				DroppedNeedle only talks to your own slskd, over its local API, and never joins or shares on
				the Soulseek network itself. You run slskd, and you are responsible for it and what it
				shares.
			</p>

			<Card variant="note" tone="warning" padding="sm">
				<p class="flex items-start gap-2 text-sm">
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
					<span>
						<span class="font-semibold">Share files in slskd.</span> Soulseek bans people who only
						download: set shared folders in <code>slskd.yml</code> so you can keep downloading.
					</span>
				</p>
			</Card>

			<Card variant="bordered" padding="md" as="section">
				<div class="flex flex-col gap-3">
					<h4 class="dn-set-kicker">
						<FolderTree class="size-4 text-muted" aria-hidden="true" /> Downloads mount
					</h4>
					{#if mount?.path}
						<p class="text-xs text-muted">
							DroppedNeedle looks in
							<code data-testid="effective-downloads-path">
								{joinSubpath(mount.path, draft.downloads_subpath ?? '')}
							</code>. The mount comes from <code>SLSKD_DOWNLOADS_PATH</code> in docker-compose; recreate
							the container after changing it.
						</p>
					{/if}
					<!-- The subfolder stays editable before the first mount check has run. -->
					{#if (mount?.ok && mountAdvisory) || !mount}
						{#if mountAdvisory}
							{#snippet advisory()}
								{mountAdvisory}
								{#if mount?.path}<code class="block">{mount.path}</code>{/if}
							{/snippet}
							{@render note(TriangleAlert, 'warning', advisory)}
						{/if}
						<TextField
							label="Downloads subfolder"
							mono
							placeholder="downloads/slskd/complete"
							help={slskdDownloadsDir
								? `Inside the mount, where slskd saves finished downloads. slskd saves to ${slskdDownloadsDir}.`
								: 'Inside the mount, where slskd saves finished downloads.'}
							bind:value={draft.downloads_subpath}
							error={section.fieldError('downloads_subpath', 'Downloads subfolder')}
						/>
						{#if slskdDownloadsDir && slskdDownloadsDir === mount?.path && !draft.downloads_subpath?.trim()}
							<p class="text-xs text-success">
								Leave this empty. Your mount already points where slskd saves.
							</p>
						{/if}
						{#if draft.downloads_subpath?.trim().startsWith('/')}
							<div class="flex flex-wrap items-center gap-2 text-xs">
								<TriangleAlert class="size-4 shrink-0 text-warning" aria-hidden="true" />
								<span class="min-w-0 flex-1">
									This looks like a full path. Type only the part after the mount, or leave it
									empty.
								</span>
								<Button size="xs" onclick={() => trimSubpathToRelative(draft)}>
									Trim to relative
								</Button>
							</div>
						{/if}
					{:else if mount?.ok && mount.move_supported}
						<p class="flex items-center gap-2 text-sm text-success">
							<CircleCheck class="size-4" aria-hidden="true" />
							Fast move available
							{#if mount.path}<code class="text-muted">{mount.path}</code>{/if}
						</p>
					{:else if mount?.reason === 'different_mount' || mount?.reason === 'different_filesystem'}
						{#snippet copies()}
							Downloads and the library are on separate mounts, so each file is copied into the
							library and the download removed after. That is slower and briefly needs room for
							both. For fast moves, put both under one shared parent mount.
							{#if mount?.path}<code class="block text-muted">{mount.path}</code>{/if}
						{/snippet}
						{@render note(Info, 'info', copies)}
					{:else if mount?.reason === 'stat_error'}
						{#snippet unknown()}
							The downloads path is writable, but whether a fast move works couldn't be checked.
							Imports try a move first and copy when needed.
						{/snippet}
						{@render note(Info, 'info', unknown)}
					{:else if mount?.ok}
						{#snippet ready()}
							The downloads path is ready. Add a library folder so fast moves can be checked.
						{/snippet}
						{@render note(Info, 'info', ready)}
					{:else if mount}
						{#snippet unreachable()}
							DroppedNeedle can't reach slskd's downloads folder, so finished downloads won't
							import.
							{MOUNT_REASONS[mount?.reason ?? ''] ?? mount?.reason}
							<a
								class="link"
								href={outsideLink(docsUrl('download-clients', 'slskd'))}
								target="_blank"
								rel="noopener noreferrer"
							>
								How to set it up
							</a>
						{/snippet}
						{@render note(TriangleAlert, 'warning', unreachable)}
					{/if}
				</div>
			</Card>

			<TextField
				label="Incomplete folder (optional)"
				mono
				placeholder="/data/slskd/incomplete"
				help="Where slskd keeps unfinished downloads. Lets DroppedNeedle retry files that stopped part way."
				bind:value={draft.slskd_incomplete_mount}
				error={section.fieldError('slskd_incomplete_mount', 'Incomplete folder')}
			/>

			{#if section.bar.joined}
				<SaveBar {...section.bar} testLabel="Test connection" />
				<ToggleRow label="Use slskd" bind:checked={draft.enabled} />
			{:else}
				<ToggleRow label="Use slskd" bind:checked={draft.enabled} />
				<SaveBar {...section.bar} testLabel="Test connection" />
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
