<!--
	One installed plugin: what it is and does, its process and health, its
	settings, and Remove and Update, which act at once (Remove asks first).
	The enable switch and the fields are one form that saves with the
	Settings page, named by the plugin in its bar; a secret field keeps the
	server's mask until it is typed over.
-->
<script lang="ts">
	import { CircleAlert, ExternalLink, RefreshCw, Trash2, TriangleAlert } from 'lucide-svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import {
		createUninstallPluginMutation,
		createUpdatePluginMutation
	} from '$lib/features/settings/queries/plugins/PluginMutations.svelte';
	import { createUpdatePluginFromSourceMutation } from '$lib/features/settings/queries/plugins/PluginInstallMutations.svelte';
	import type { PluginInfo } from '$lib/features/settings/queries/plugins/types';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { humanizeWireValue } from './diagnosticsDisplay';
	import PluginHealthBadge from './PluginHealthBadge.svelte';
	import PluginLibraryFiles from './PluginLibraryFiles.svelte';
	import PluginPanel from './PluginPanel.svelte';

	let { plugin }: { plugin: PluginInfo } = $props();

	const update = createUpdatePluginMutation();
	const uninstall = createUninstallPluginMutation();
	const sourceUpdate = createUpdatePluginFromSourceMutation();

	interface PluginForm {
		enabled: boolean;
		settings: Record<string, string>;
	}

	const formOf = (info: PluginInfo): PluginForm => ({
		enabled: info.enabled,
		settings: { ...info.settings_values }
	});

	const section = createSettingsSection<PluginForm>(
		{
			get data() {
				return formOf(plugin);
			},
			isPending: false,
			isError: false,
			error: null,
			refetch: () => undefined
		},
		{
			mutateAsync: async (form) => formOf(await update.mutateAsync({ name: plugin.name, ...form })),
			get isPending() {
				return update.isPending;
			}
		},
		{ name: () => plugin.display_name }
	);

	let confirmingRemoval = $state(false);
	// The library file list loads only once its section is opened.
	let filesOpen = $state(false);

	const runtimeLabels: Record<string, string> = {
		starting: 'starting',
		running: 'running',
		restarting: 'restarting',
		stopped: 'stopped',
		failed: 'failed'
	};
</script>

{#if section.draft}
	{@const draft = section.draft}
	<article class="py-4 first:pt-0 last:pb-0">
		<div>
			<div class="flex flex-wrap items-start justify-between gap-3">
				<div class="min-w-0">
					<div class="flex items-center gap-2">
						<h4 class="font-semibold">{plugin.display_name}</h4>
						<span class="font-mono text-xs tabular-nums text-muted">v{plugin.version}</span>
						{#if outsideLink(plugin.homepage)}
							<a
								href={outsideLink(plugin.homepage)}
								target="_blank"
								rel="noopener noreferrer"
								class="text-muted hover:text-primary"
								aria-label="Plugin homepage"
							>
								<ExternalLink class="h-3.5 w-3.5" aria-hidden="true" />
							</a>
						{/if}
						{#if outsideLink(plugin.ui_external_url)}
							<a
								href={outsideLink(plugin.ui_external_url)}
								target="_blank"
								rel="noopener noreferrer"
								class="text-muted hover:text-primary"
								aria-label="Plugin site"
							>
								<ExternalLink class="h-3.5 w-3.5" aria-hidden="true" />
							</a>
						{/if}
					</div>
					{#if plugin.description}
						<p class="mt-0.5 text-xs text-muted">{plugin.description}</p>
					{/if}
					<div class="mt-1.5 flex flex-wrap gap-1.5">
						{#each plugin.capabilities ?? [] as capability (capability)}
							<StatusChip
								size="xs"
								tone={(plugin.active_capabilities ?? []).includes(capability) ? 'info' : 'neutral'}
							>
								{humanizeWireValue(capability)}
							</StatusChip>
						{/each}
						{#each plugin.sources ?? [] as source (source)}
							<StatusChip size="xs" tone="info">Source: {humanizeWireValue(source)}</StatusChip>
						{/each}
						{#each plugin.targets ?? [] as target (target)}
							<StatusChip size="xs" tone="success">Target: {humanizeWireValue(target)}</StatusChip>
						{/each}
					</div>
				</div>
				<ToggleRow bare label="Use {plugin.display_name}" bind:checked={draft.enabled} />
			</div>

			{#if plugin.runtime}
				<p class="mt-2 text-xs tabular-nums text-muted">
					Process: {runtimeLabels[plugin.runtime.state] ?? plugin.runtime.state}
					{#if plugin.runtime.restarts > 0}<span aria-hidden="true">&nbsp;·&nbsp;</span>restarted {plugin
							.runtime.restarts}×{/if}
					{#if (plugin.runtime.dropped_events ?? 0) > 0}<span aria-hidden="true">
							&nbsp;·&nbsp;
						</span>{plugin.runtime.dropped_events} events skipped while busy{/if}
				</p>
				{#if plugin.runtime.state === 'running'}
					{@const health = plugin.runtime.health}
					<div class="mt-1.5 flex flex-wrap items-center gap-1.5 text-xs">
						<PluginHealthBadge health={health?.status ?? 'unknown'} />
						{#if health && !health.configured}
							<StatusChip size="xs" tone="neutral">Not configured</StatusChip>
						{/if}
						{#if health?.message}
							<span class="min-w-0 break-words text-muted">{health.message}</span>
						{/if}
					</div>
				{/if}
				{#if plugin.runtime.library_refusal}
					<p class="mt-1 flex items-start gap-1.5 text-xs break-words text-warning">
						<TriangleAlert class="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
						<span>Library write refused: {plugin.runtime.library_refusal}</span>
					</p>
				{/if}
				{#if plugin.runtime.last_error && plugin.runtime.state !== 'running'}
					<div class="alert alert-error mt-2 py-2 text-xs" role="alert">
						<CircleAlert class="h-4 w-4 shrink-0" aria-hidden="true" />
						<span>{plugin.runtime.last_error}</span>
					</div>
				{/if}
			{/if}
			{#if plugin.install}
				<p class="mt-1 text-xs text-muted">
					From {plugin.install.repository}
					{plugin.install.ref_kind === 'branch' && plugin.install.reference === 'HEAD'
						? '(default branch)'
						: `${plugin.install.ref_kind} ${plugin.install.reference}`}<span aria-hidden="true">
						&nbsp;·&nbsp;
					</span>commit <code>{plugin.install.commit.slice(0, 12)}</code>
				</p>
			{/if}

			{#if plugin.error}
				<div class="alert alert-error mt-2 py-2 text-xs" role="alert">
					<CircleAlert class="h-4 w-4 shrink-0" aria-hidden="true" />
					<span>{plugin.error}</span>
				</div>
			{/if}

			{#if plugin.settings_fields?.length}
				<div class="mt-3 grid gap-3 sm:grid-cols-2">
					{#each plugin.settings_fields ?? [] as field (field.key)}
						{#if field.secret}
							<SecretField
								label={field.label}
								mask={SECRET_MASK}
								help={field.help ?? undefined}
								bind:value={draft.settings[field.key]}
							/>
						{:else}
							<TextField
								label={field.label}
								help={field.help ?? undefined}
								bind:value={draft.settings[field.key]}
							/>
						{/if}
					{/each}
				</div>
			{/if}
			{#if authStore.isAdmin && plugin.enabled && plugin.ui_entry && !plugin.error}
				<details class="dn-set-details mt-3">
					<summary>Plugin panel</summary>
					<div class="mt-2">
						<PluginPanel pluginName={plugin.name} displayName={plugin.display_name} />
					</div>
				</details>
			{/if}

			{#if authStore.isAdmin && plugin.capabilities?.includes('library_writer')}
				<details
					class="dn-set-details mt-3"
					ontoggle={(event) => (filesOpen = event.currentTarget.open)}
				>
					<summary>Library files</summary>
					{#if filesOpen}
						<div class="mt-2">
							<PluginLibraryFiles pluginName={plugin.name} />
						</div>
					{/if}
				</details>
			{/if}

			<div class="mt-3 flex items-center justify-end gap-2">
				<IconButton
					label="Remove {plugin.display_name}"
					icon={Trash2}
					variant="danger-ghost"
					size="xs"
					shape="square"
					onclick={() => (confirmingRemoval = true)}
				/>
				{#if plugin.install}
					<Button
						variant="ghost"
						size="xs"
						icon={RefreshCw}
						aria-label="Update {plugin.display_name} from GitHub"
						onclick={() => sourceUpdate.mutate(plugin.name)}
						disabled={sourceUpdate.isPending}
					>
						Update
					</Button>
				{/if}
				{#if !section.bar.joined}
					<Button variant="primary" size="xs" onclick={section.save} disabled={section.saving}>
						{section.saving ? 'Saving…' : 'Save'}
					</Button>
				{/if}
			</div>
		</div>
	</article>
{/if}

<ConfirmDialog
	bind:open={confirmingRemoval}
	title="Remove {plugin.display_name}?"
	message="It stops and its folder is deleted. Its settings are kept."
	confirmLabel="Remove"
	tone="danger"
	pending={uninstall.isPending}
	onconfirm={() => uninstall.mutateAsync(plugin.name)}
/>
