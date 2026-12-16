<!--
	One installed plugin: what it is and does, its process and health, its
	settings with Save, and Remove and Update. The enable switch and the
	fields are one draft under the leave guard; a secret field keeps the
	server's mask until it is typed over.
-->
<script lang="ts">
	import { CircleAlert, ExternalLink, RefreshCw, Trash2 } from 'lucide-svelte';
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
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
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
		}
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
	<Card variant="bordered" padding="md">
		<div>
			<div class="flex flex-wrap items-start justify-between gap-3">
				<div class="min-w-0">
					<div class="flex items-center gap-2">
						<h3 class="font-semibold">{plugin.display_name}</h3>
						<span class="text-xs text-muted">v{plugin.version}</span>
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
					<div class="mt-1.5 flex flex-wrap gap-1">
						{#each plugin.capabilities ?? [] as capability (capability)}
							<span
								class="badge badge-sm {(plugin.active_capabilities ?? []).includes(capability)
									? 'badge-primary badge-outline'
									: 'badge-ghost'}"
							>
								{capability}
							</span>
						{/each}
						{#each plugin.sources ?? [] as source (source)}
							<span class="badge badge-sm badge-info badge-outline">src:{source}</span>
						{/each}
						{#each plugin.targets ?? [] as target (target)}
							<span class="badge badge-sm badge-success badge-outline">dst:{target}</span>
						{/each}
					</div>
				</div>
				<label class="flex cursor-pointer items-center gap-2">
					<span class="text-xs text-muted">Enabled</span>
					<input
						type="checkbox"
						class="toggle toggle-primary toggle-sm"
						bind:checked={draft.enabled}
					/>
				</label>
			</div>

			{#if plugin.runtime}
				<p class="mt-2 text-xs text-muted">
					Process: {runtimeLabels[plugin.runtime.state] ?? plugin.runtime.state}
					{#if plugin.runtime.restarts > 0}
						· restarted {plugin.runtime.restarts}×
					{/if}
					{#if (plugin.runtime.dropped_events ?? 0) > 0}
						· {plugin.runtime.dropped_events} events skipped while busy
					{/if}
				</p>
				{#if plugin.runtime.state === 'running'}
					{@const health = plugin.runtime.health}
					<div class="mt-1.5 flex flex-wrap items-center gap-1.5 text-xs">
						<PluginHealthBadge health={health?.status ?? 'unknown'} />
						{#if health && !health.configured}
							<span class="badge badge-ghost badge-sm">Not configured</span>
						{/if}
						{#if health?.message}
							<span class="min-w-0 break-words text-muted">{health.message}</span>
						{/if}
					</div>
				{/if}
				{#if plugin.runtime.library_refusal}
					<p class="mt-1 text-xs break-words text-warning">
						Library write refused: {plugin.runtime.library_refusal}
					</p>
				{/if}
				{#if plugin.runtime.last_error && plugin.runtime.state !== 'running'}
					<div
						class="mt-1 flex items-center gap-2 rounded-lg bg-error/10 px-3 py-2 text-xs text-error"
					>
						<CircleAlert class="h-4 w-4 shrink-0" aria-hidden="true" />
						{plugin.runtime.last_error}
					</div>
				{/if}
			{/if}
			{#if plugin.install}
				<p class="mt-1 text-xs text-muted">
					From {plugin.install.repository}
					{plugin.install.ref_kind === 'branch' && plugin.install.reference === 'HEAD'
						? '(default branch)'
						: `${plugin.install.ref_kind} ${plugin.install.reference}`}
					· commit <code>{plugin.install.commit.slice(0, 12)}</code>
				</p>
			{/if}

			{#if plugin.error}
				<div
					class="mt-2 flex items-center gap-2 rounded-lg bg-error/10 px-3 py-2 text-xs text-error"
				>
					<CircleAlert class="h-4 w-4 shrink-0" aria-hidden="true" />
					{plugin.error}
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
				<details class="mt-3 rounded-xl border border-base-content/10 p-3">
					<summary class="cursor-pointer text-xs font-semibold text-muted"> Plugin panel </summary>
					<div class="mt-2">
						<PluginPanel pluginName={plugin.name} displayName={plugin.display_name} />
					</div>
				</details>
			{/if}

			{#if authStore.isAdmin && plugin.capabilities?.includes('library_writer')}
				<details
					class="mt-3 rounded-xl border border-base-content/10 p-3"
					ontoggle={(event) => (filesOpen = event.currentTarget.open)}
				>
					<summary class="cursor-pointer text-xs font-semibold text-muted"> Library files </summary>
					{#if filesOpen}
						<div class="mt-2">
							<PluginLibraryFiles pluginName={plugin.name} />
						</div>
					{/if}
				</details>
			{/if}

			<div class="mt-3 flex items-center justify-end gap-2">
				{#if confirmingRemoval}
					<span class="text-xs text-muted">Remove this plugin?</span>
					<Button
						variant="ghost"
						size="xs"
						onclick={() => (confirmingRemoval = false)}
						disabled={uninstall.isPending}
					>
						Cancel
					</Button>
					<Button
						variant="danger"
						size="xs"
						onclick={() => {
							uninstall.mutate(plugin.name);
							confirmingRemoval = false;
						}}
						disabled={uninstall.isPending}
					>
						Remove
					</Button>
				{:else}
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
					<Button variant="primary" size="xs" onclick={section.save} disabled={section.saving}>
						{section.saving ? 'Saving…' : 'Save'}
					</Button>
				{/if}
			</div>
		</div>
	</Card>
{/if}
