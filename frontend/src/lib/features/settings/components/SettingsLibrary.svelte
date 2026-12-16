<!--
	Settings > Library as folded rows with one save for the page. Each row's
	value comes from a read the page makes anyway; its body is drawn when it
	first opens. The library form spans four rows (Folders, File naming, On
	import, AcoustID) and asks before a save that affects folders or files.
-->
<script lang="ts">
	import { ArrowRight } from 'lucide-svelte';
	import {
		getLibraryRestorableRootsQuery,
		getRemovedLibraryRootsQuery
	} from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import { SCAN_FREQUENCY_OPTIONS } from '$lib/features/library-management/components/scanFrequency';
	import {
		getAdvancedSettingsQuery,
		createSaveAdvancedSettingsMutation,
		getImportFolderSettingsQuery,
		getImportFolderStatusQuery,
		getLibraryWatcherSettingsQuery,
		getSoundAnalysisSettingsQuery,
		getSoundAnalysisStatusQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import {
		createSaveLyricsSettingsMutation,
		getLyricsSettingsQuery
	} from '$lib/features/settings/queries/LyricsSettingsQueries.svelte';
	import {
		getLibraryScanScheduleQuery,
		getLibraryStatsQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import { getDownloadPolicyQuery } from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { formatBytes } from '$lib/utils/formatting';
	import { describeImportFolder } from './importFolderStatus';
	import LibraryFolderChanges from './LibraryFolderChanges.svelte';
	import LibrarySaveConfirm from './LibrarySaveConfirm.svelte';
	import { createLibraryCard } from './libraryCard.svelte';
	import { removedFolders } from './removedFolders';
	import SettingsImportFolder from './SettingsImportFolder.svelte';
	import SettingsLibraryCard from './SettingsLibraryCard.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsScanning from './SettingsScanning.svelte';
	import SettingsSoundAnalysis from './SettingsSoundAnalysis.svelte';
	import SettingsStorageCap from './SettingsStorageCap.svelte';
	import SettingsSwitch from './SettingsSwitch.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import { describeSoundState, waitingLine } from './soundAnalysisStatus';

	const page = createSettingsPage('library');
	const library = createLibraryCard();
	const admin = () => authStore.isAdmin;

	const statsQuery = getLibraryStatsQuery();
	const scheduleQuery = getLibraryScanScheduleQuery();
	const watcherQuery = getLibraryWatcherSettingsQuery(admin);
	const importQuery = getImportFolderSettingsQuery(admin);
	const importStatusQuery = getImportFolderStatusQuery();
	const policyQuery = getDownloadPolicyQuery(admin);
	const soundQuery = getSoundAnalysisSettingsQuery(admin);
	const soundStatusQuery = getSoundAnalysisStatusQuery();
	const removedQuery = getRemovedLibraryRootsQuery(admin);
	const restorableQuery = getLibraryRestorableRootsQuery(admin);

	const settings = $derived(library.currentSettings);
	const tracks = $derived(statsQuery.data?.total_tracks);
	const removed = $derived(
		removedFolders(
			removedQuery.data?.removed_roots ?? [],
			restorableQuery.data?.restorable_roots ?? []
		)
	);
	// What on the Folders row waits on the person, first first.
	const foldersNeed = $derived.by(() => {
		if (!settings) return null;
		if (settings.reconciliation_required) return 'Changes waiting to be applied';
		if (removed.length > 0) {
			return removed.length === 1
				? 'A removed folder is still in the catalog'
				: `${removed.length} removed folders are still in the catalog`;
		}
		return settings.warnings[0] ?? null;
	});
	const scanEvery = $derived.by(() => {
		const schedule = scheduleQuery.data;
		if (!schedule) return null;
		if (schedule.scan_frequency === 'daily') return `Daily at ${schedule.daily_scan_time}`;
		return (
			SCAN_FREQUENCY_OPTIONS.find((option) => option.value === schedule.scan_frequency)?.label ??
			schedule.scan_frequency
		);
	});
	const importChip = $derived(
		importStatusQuery.data && importStatusQuery.data.state !== 'off'
			? describeImportFolder(importStatusQuery.data)
			: null
	);
	const usedBytes = $derived(statsQuery.data?.total_size_bytes ?? 0);
	const usedGb = $derived(usedBytes / 1024 ** 3);
	const capGb = $derived(policyQuery.data?.max_library_size_gb ?? 0);
	const capPercent = $derived(capGb > 0 ? Math.min(100, (usedGb / capGb) * 100) : 0);
	const soundChip = $derived(
		soundStatusQuery.data && soundStatusQuery.data.state !== 'off'
			? describeSoundState(soundStatusQuery.data.state)
			: null
	);
	const acoustidNeed = $derived.by(() => {
		if (!settings) return null;
		if (!settings.acoustid_api_key)
			return "No application key, so music with no tags isn't identified";
		if (!settings.acoustid_user_key) return 'Add your user key. Needed from 1 January 2027';
		return null;
	});

	const NEEDS_YOU = { label: 'Needs you', tone: 'warning' } as const;
	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;
	const libraryFailed = $derived(!settings && library.settingsQuery.isError);
	const plural = (count: number, one: string, many = `${one}s`) =>
		`${count.toLocaleString()} ${count === 1 ? one : many}`;
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader title="Library" description="Your folders, and how new files are filed.">
		{#snippet actions()}
			<Button
				variant="paper"
				size="sm"
				href={withBasePath('/library/management?tab=rules')}
				icon={ArrowRight}
				iconPosition="end"
			>
				Library Management
			</Button>
		{/snippet}
	</SettingsPaneHeader>

	<div class="dn-set-rows">
		<SettingsRow
			block="library-folders"
			chip={foldersNeed
				? NEEDS_YOU
				: !settings && library.settingsQuery.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				{#if settings && !foldersNeed && !settings.enabled}
					<SettingsValue text="Off" quiet={plural(settings.library_roots.length, 'folder')} />
				{:else}
					<SettingsValue
						loading={!settings}
						failed={libraryFailed}
						text={foldersNeed ?? plural(settings?.library_roots.length ?? 0, 'folder')}
						quiet={foldersNeed || tracks === undefined ? undefined : plural(tracks, 'track')}
					/>
				{/if}
			{/snippet}
			<LibraryFolderChanges {library} />
			<SettingsLibraryCard card={library} part="folders" />
		</SettingsRow>
		<SettingsRow block="scanning" chip={!scanEvery && scheduleQuery.isError ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!scanEvery}
					failed={!scanEvery && scheduleQuery.isError}
					text={scanEvery ?? ''}
					quiet={settings && !settings.enabled
						? 'paused, the library is off'
						: watcherQuery.data?.enabled
							? 'and when files change'
							: undefined}
				/>
			{/snippet}
			<SettingsScanning {library} />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow block="file-naming">
			{#snippet value()}
				<SettingsValue
					loading={!settings}
					failed={libraryFailed}
					mono
					text={settings?.naming_example ?? settings?.naming_script}
				/>
			{/snippet}
			<SettingsLibraryCard card={library} part="naming" />
		</SettingsRow>
		<SettingsRow block="on-import">
			{#snippet value()}
				<SettingsValue
					loading={!settings}
					failed={libraryFailed}
					pills={settings && [
						{ label: 'Tags', on: settings.import_write_tags ?? true },
						{ label: 'Embedded cover', on: settings.import_embed_artwork ?? false },
						{ label: 'Cover file', on: settings.import_external_cover ?? false },
						{ label: 'Sidecar files', on: settings.import_move_sidecars ?? true }
					]}
				/>
			{/snippet}
			<SettingsLibraryCard card={library} part="on-import" />
		</SettingsRow>
		<SettingsRow
			block="import-folder"
			chip={importChip ?? (!importQuery.data && importQuery.isError ? NOT_LOADED : null)}
		>
			{#snippet value()}
				{@const path = importQuery.data?.path.trim()}
				<SettingsValue
					loading={!importQuery.data}
					failed={!importQuery.data && importQuery.isError}
					mono={Boolean(path)}
					text={path || 'Not set'}
					quiet={importStatusQuery.data?.overlap_path
						? `overlaps ${importStatusQuery.data.overlap_path}`
						: undefined}
				/>
			{/snippet}
			<SettingsImportFolder />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow
			block="storage-cap"
			chip={capGb > 0 && capPercent >= 100
				? { label: 'Full', tone: 'warning' }
				: !policyQuery.data && policyQuery.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!policyQuery.data || !statsQuery.data}
					failed={!policyQuery.data && policyQuery.isError}
					text={capGb > 0
						? `${formatBytes(usedBytes)} of ${capGb.toLocaleString()} GB`
						: `${formatBytes(usedBytes)} used`}
					quiet={capGb === 0 ? 'no cap' : capPercent >= 100 ? 'new downloads wait' : undefined}
					percent={capGb > 0 ? capPercent : undefined}
					tone={capPercent >= 100 ? 'error' : capPercent >= 85 ? 'warning' : 'success'}
				/>
			{/snippet}
			<SettingsStorageCap />
		</SettingsRow>
		<SettingsRow
			block="sound-analysis"
			chip={soundChip && soundQuery.data?.sound_analysis_enabled
				? soundChip
				: !soundQuery.data && soundQuery.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				{@const status = soundStatusQuery.data}
				{@const waits = status ? waitingLine(status) : null}
				<SettingsValue
					loading={!soundQuery.data}
					failed={!soundQuery.data && soundQuery.isError}
					text={!soundQuery.data?.sound_analysis_enabled
						? 'Off'
						: waits
							? waits
							: status && status.tracks > 0
								? `${status.analysed.toLocaleString()} of ${plural(status.tracks, 'track')}`
								: 'On'}
					percent={soundQuery.data?.sound_analysis_enabled && !waits && status && status.tracks > 0
						? (status.analysed / status.tracks) * 100
						: undefined}
				/>
			{/snippet}
			<SettingsSoundAnalysis />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow block="acoustid" chip={acoustidNeed ? NEEDS_YOU : null}>
			{#snippet value()}
				<SettingsValue
					loading={!settings}
					failed={libraryFailed}
					text={acoustidNeed ?? 'Application and user keys set'}
				/>
			{/snippet}
			<SettingsLibraryCard card={library} part="acoustid" />
		</SettingsRow>
		<SettingsRow block="local-covers" note="Your own art before online covers.">
			{#snippet control()}
				<SettingsSwitch
					read={getAdvancedSettingsQuery}
					save={createSaveAdvancedSettingsMutation}
					field="prefer_local_cover_art"
					label="Local covers first"
				/>
			{/snippet}
		</SettingsRow>
		<SettingsRow block="online-lyrics" note="Asks LRCLIB when a track has none.">
			{#snippet control()}
				<SettingsSwitch
					read={getLyricsSettingsQuery}
					save={createSaveLyricsSettingsMutation}
					field="enabled"
					label="Online lyrics"
				/>
			{/snippet}
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>

<LibrarySaveConfirm card={library} />
