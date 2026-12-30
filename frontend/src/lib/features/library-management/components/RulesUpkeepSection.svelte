<!--
	Library Management > Rules > Section 3: Upkeep.
	Media server refresh toggles (scoped to connected servers) and collapsible
	History and recycle bin retention settings.
-->
<script lang="ts">
	import { ChevronDown } from 'lucide-svelte';

	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import type {
		LibraryManagementProfile,
		LibraryManagementSettings,
		LibraryManagementSettingsResponse
	} from '$lib/features/library-management/queries/types';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import Card from '$lib/ui/Card.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import ToggleSection from '$lib/ui/ToggleSection.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import RecycleBinFolderAccept from './RecycleBinFolderAccept.svelte';
	import { listNames } from './managementProfileLists';

	interface Props {
		draft: LibraryManagementSettings;
		persisted: LibraryManagementSettings | undefined;
		activeProfile: LibraryManagementProfile | null;
		recycleBinWarning: LibraryManagementSettingsResponse['recycle_bin_warning'] | null;
		onPatchDraft: (
			patch: Partial<
				Pick<
					LibraryManagementSettings,
					| 'undo_retention_days'
					| 'preview_retention_hours'
					| 'recycle_retention_days'
					| 'recycle_bin_path'
				>
			>
		) => void;
		onPatchExternalRefresh: (patch: Partial<LibraryManagementSettings['external_refresh']>) => void;
		onSetProfileRefresh: (enabled: boolean) => void;
	}

	let {
		draft,
		persisted,
		activeProfile,
		recycleBinWarning,
		onPatchDraft,
		onPatchExternalRefresh,
		onSetProfileRefresh
	}: Props = $props();

	const integrations = useIntegrationStatus();
	const refreshServers = $derived.by(() => {
		const status = integrations.current;
		const refresh = draft.external_refresh;
		return (
			[
				{ key: 'plex_enabled', label: 'Plex', connected: status.plex },
				{ key: 'jellyfin_enabled', label: 'Jellyfin', connected: status.jellyfin },
				{ key: 'navidrome_enabled', label: 'Navidrome', connected: status.navidrome }
			] as const
		).filter((server) => !status.loaded || server.connected || Boolean(refresh[server.key]));
	});
	const noMediaServer = $derived(
		integrations.current.loaded &&
			!integrations.current.plex &&
			!integrations.current.jellyfin &&
			!integrations.current.navidrome &&
			!draft.external_refresh.enabled
	);
	const refreshDescription = $derived.by(() => {
		const on = refreshServers
			.filter((server) => draft.external_refresh[server.key])
			.map((server) => server.label);
		return on.length > 0 ? `On - refreshes ${listNames(on)}.` : 'On - pick a server below.';
	});

	let historyOpen = $state(false);
	const historyDirty = $derived.by(() => {
		if (!persisted) return false;
		return (
			draft.undo_retention_days !== persisted.undo_retention_days ||
			draft.preview_retention_hours !== persisted.preview_retention_hours ||
			draft.recycle_retention_days !== persisted.recycle_retention_days ||
			(draft.recycle_bin_path ?? '') !== (persisted.recycle_bin_path ?? '')
		);
	});
	const hasBinWarning = $derived(Boolean(recycleBinWarning));
	$effect(() => {
		if (hasBinWarning || historyDirty) historyOpen = true;
	});
	const historySummary = $derived.by(() => {
		const bin = draft.recycle_bin_path ? `, ${draft.recycle_bin_path}` : '';
		return `Undo ${draft.undo_retention_days} days · Previews ${draft.preview_retention_hours}h · Bin ${draft.recycle_retention_days} days${bin}`;
	});
</script>

<section class="space-y-3" aria-labelledby="rules-upkeep-heading">
	<h2
		id="rules-upkeep-heading"
		class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
	>
		Upkeep
	</h2>

	<ToggleSection
		title="Media server refresh"
		summary="Off - media servers stay quiet."
		description={refreshDescription}
		disabled={noMediaServer}
		disabledReason="Connect a media server first"
		fix={{ label: 'Settings', href: settingsHref('jellyfin') }}
		bind:checked={
			() => draft.external_refresh.enabled, (on) => onPatchExternalRefresh({ enabled: on })
		}
	>
		<div class="grid gap-2 sm:grid-cols-3">
			{#each refreshServers as server (server.key)}
				<div class="rounded-field border border-line px-3 py-2">
					<ToggleRow
						label={server.label}
						bind:checked={
							() => draft.external_refresh[server.key],
							(on) => onPatchExternalRefresh({ [server.key]: on })
						}
					/>
				</div>
			{/each}
		</div>
		{#if activeProfile}
			<div class="rounded-field border border-line px-3 py-2">
				<ToggleRow
					label={`Refresh for rule set "${activeProfile.name}"`}
					bind:checked={
						() => activeProfile.notification.refresh_external_servers,
						(on) => onSetProfileRefresh(on)
					}
				/>
			</div>
		{/if}
	</ToggleSection>

	<Card as="section" variant="bordered" padding="none" aria-label="History and recycle bin">
		<details class="group" bind:open={historyOpen}>
			<summary class="flex cursor-pointer list-none items-center justify-between gap-3 px-4 py-3">
				<span class="min-w-0">
					<span class="flex flex-wrap items-center gap-2">
						<span class="text-sm font-semibold text-title">History and recycle bin</span>
						{#if recycleBinWarning}
							<StatusChip size="xs" tone="warning">Needs you</StatusChip>
						{/if}
					</span>
					<span class="mt-0.5 block truncate text-sm text-muted">{historySummary}</span>
				</span>
				<ChevronDown
					class="size-4 shrink-0 text-muted transition-transform group-open:rotate-180"
					aria-hidden="true"
				/>
			</summary>
			<div class="space-y-3 border-t border-line px-4 py-3">
				<div class="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
					<NumberField
						label="Keep undo history (days)"
						min={1}
						max={3650}
						bind:value={
							() => draft.undo_retention_days, (v) => onPatchDraft({ undo_retention_days: v })
						}
					/>
					<NumberField
						label="Keep previews (hours)"
						min={1}
						max={168}
						bind:value={
							() => draft.preview_retention_hours,
							(v) => onPatchDraft({ preview_retention_hours: v })
						}
					/>
					<NumberField
						label="Keep recycle bin files (days)"
						min={1}
						max={3650}
						bind:value={
							() => draft.recycle_retention_days, (v) => onPatchDraft({ recycle_retention_days: v })
						}
					/>
					<TextField
						label="Recycle bin folder (optional)"
						help="Leave empty to use .recycle inside each library folder."
						placeholder="/recycle"
						bind:value={
							() => draft.recycle_bin_path ?? '',
							(value) => onPatchDraft({ recycle_bin_path: value.trim() })
						}
					/>
				</div>

				{#if recycleBinWarning}
					<div
						class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-warning/45 bg-warning/10 p-3 text-xs"
						role="status"
					>
						<div class="min-w-0 flex-1 space-y-1">
							<strong class="text-title">Recycle bin folder needs confirmation</strong>
							<p class="text-muted">{recycleBinWarning.message}</p>
						</div>
						{#if recycleBinWarning.accept_folder}
							<RecycleBinFolderAccept
								path={persisted?.recycle_bin_path || draft.recycle_bin_path}
							/>
						{/if}
					</div>
				{/if}

				<a class="link link-primary text-xs" href={withBasePath('/library/recycle-bin')}>
					Manage in Recycle Bin
				</a>
			</div>
		</details>
	</Card>
</section>
