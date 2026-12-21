<script lang="ts" module>
	import type { AdvancedSettings as Advanced } from './advanced-settings-types';

	// The advanced record's fields this page edits; Storage edits the rest.
	const IMAGE_FIELDS: readonly (keyof Advanced)[] = [
		'audiodb_enabled',
		'audiodb_api_key',
		'audiodb_name_search_fallback',
		'direct_remote_images_enabled',
		'prefer_local_cover_art'
	];
</script>

<!--
	Settings > Metadata as folded rows with one save for the page: where music
	facts come from (MusicBrainz, AcoustID) and where pictures and lyrics come
	from. Two stored records reach other pages: the AcoustID keys are part of
	the library form, and Artist images and Local covers first are part of the
	advanced record, whose retention fields are on Storage. Each form here
	saves only what changed here over the record read again.
-->
<script lang="ts">
	import {
		createSaveAdvancedSettingsMutation,
		getAdvancedSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import {
		createSaveLyricsSettingsMutation,
		createTestLyricsSettingsMutation,
		getLyricsSettingsQuery,
		type LyricsSettings
	} from '$lib/features/settings/queries/LyricsSettingsQueries.svelte';
	import { getMusicBrainzSettingsQuery } from '$lib/features/settings/queries/musicbrainz/MusicBrainzQueries.svelte';
	import type { MusicBrainzSourceMode } from '$lib/features/settings/queries/musicbrainz/types';
	import { createSettingsSection, readAgain } from '$lib/ui/settingsSection.svelte';
	import type { AdvancedSettings } from './advanced-settings-types';
	import { ACOUSTID_FIELDS, createLibraryCard } from './libraryCard.svelte';
	import LibrarySaveConfirm from './LibrarySaveConfirm.svelte';
	import SettingsAudioDB from './SettingsAudioDB.svelte';
	import SettingsLibraryCard from './SettingsLibraryCard.svelte';
	import SettingsMusicBrainz from './SettingsMusicBrainz.svelte';
	import SettingsOnlineLyrics from './SettingsOnlineLyrics.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsSwitch from './SettingsSwitch.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { acoustidNeed } from './settingsNeeds.svelte';
	import { createSettingsPage } from './settingsPage.svelte';

	const page = createSettingsPage('metadata');
	const acoustid = createLibraryCard(ACOUSTID_FIELDS);
	const musicbrainzQuery = getMusicBrainzSettingsQuery();
	const advancedQuery = getAdvancedSettingsQuery();
	const images = createSettingsSection<AdvancedSettings>(
		advancedQuery,
		createSaveAdvancedSettingsMutation(),
		{
			split: {
				owns: (field) => IMAGE_FIELDS.includes(field as keyof AdvancedSettings),
				read: () => readAgain(() => advancedQuery.refetch())
			},
			rowOf: (field) => (field === 'prefer_local_cover_art' ? 'local-covers' : 'artist-images')
		}
	);
	const cleanLyrics = (draft: LyricsSettings): LyricsSettings => {
		const trimmed = draft.base_url?.trim() ?? '';
		return { enabled: draft.enabled, base_url: trimmed || null };
	};
	const lyricsQuery = getLyricsSettingsQuery();
	const testLyrics = createTestLyricsSettingsMutation();
	const lyrics = createSettingsSection<LyricsSettings>(
		lyricsQuery,
		createSaveLyricsSettingsMutation(),
		{
			normalize: cleanLyrics,
			test: async (draft) => {
				const result = await testLyrics.mutateAsync(cleanLyrics(draft));
				return { passed: result.valid, message: result.message };
			},
			rowOf: () => 'online-lyrics'
		}
	);

	const SOURCE_NAMES: Record<MusicBrainzSourceMode, string> = {
		brainzmash: 'BrainzMash',
		official: 'Official MusicBrainz',
		mirror: 'Your mirror',
		community: 'Community server'
	};

	const library = $derived(acoustid.currentSettings);
	const acoustidAsk = $derived(library ? acoustidNeed(library) : null);
	const source = $derived.by(() => {
		const mb = musicbrainzQuery.data;
		if (!mb) return null;
		const chosen = mb.selected_source_mode ?? mb.source_mode;
		const where =
			mb.source_mode === 'brainzmash' || mb.source_mode === 'official'
				? null
				: (mb.api_url ?? null);
		return {
			text: SOURCE_NAMES[mb.source_mode],
			quiet:
				chosen !== mb.source_mode
					? `${SOURCE_NAMES[chosen]} chosen, not in use yet`
					: (where ?? `${mb.rate_limit} ${mb.rate_limit === 1 ? 'request' : 'requests'} a second`),
			waiting: chosen !== mb.source_mode
		};
	});
	const advanced = $derived(advancedQuery.data);
	const lyricsData = $derived(lyricsQuery.data);
	const lyricsSummary = $derived.by(() => {
		if (!lyricsData) return null;
		if (lyricsData.enabled) {
			return { text: 'LRCLIB', quiet: lyricsData.base_url || 'lrclib.net' };
		}
		return {
			text: 'Off',
			quiet: lyricsData.base_url ? `Library Management uses ${lyricsData.base_url}` : undefined
		};
	});

	const NEEDS_YOU = { label: 'Needs you', tone: 'warning' } as const;
	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="metadata" />

	<div class="dn-set-rows">
		<SettingsRow
			block="musicbrainz-source"
			chip={source?.waiting ? NEEDS_YOU : !source && musicbrainzQuery.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!source}
					failed={!source && musicbrainzQuery.isError}
					text={source?.text}
					quiet={source?.quiet}
				/>
			{/snippet}
			<SettingsMusicBrainz />
		</SettingsRow>
		<SettingsRow
			block="acoustid"
			chip={acoustidAsk
				? NEEDS_YOU
				: !library && acoustid.settingsQuery.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!library}
					failed={!library && acoustid.settingsQuery.isError}
					text={acoustidAsk ?? 'Application and user keys set'}
				/>
			{/snippet}
			<SettingsLibraryCard card={acoustid} part="acoustid" />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow
			block="artist-images"
			chip={!advanced && advancedQuery.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!advanced}
					failed={!advanced && advancedQuery.isError}
					text={advanced?.audiodb_enabled ? 'TheAudioDB' : 'Off'}
					quiet={advanced?.audiodb_enabled
						? advanced.direct_remote_images_enabled
							? 'loaded straight by the browser'
							: 'sent through DroppedNeedle'
						: undefined}
				/>
			{/snippet}
			<SettingsAudioDB section={images} />
		</SettingsRow>
		<SettingsRow block="local-covers" note="Your own art before online covers.">
			{#snippet control()}
				<SettingsSwitch
					section={images}
					field="prefer_local_cover_art"
					label="Local covers first"
				/>
			{/snippet}
		</SettingsRow>
		<SettingsRow
			block="online-lyrics"
			chip={!lyricsData && lyricsQuery.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!lyricsSummary}
					failed={!lyricsSummary && lyricsQuery.isError}
					text={lyricsSummary?.text}
					quiet={lyricsSummary?.quiet}
				/>
			{/snippet}
			<SettingsOnlineLyrics section={lyrics} />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>

<LibrarySaveConfirm card={acoustid} />
