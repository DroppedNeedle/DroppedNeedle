import { readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const srcRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const FORBIDDEN_MOCK =
	/\bvi\.(?:mock|doMock)\(\s*['"](@tanstack\/svelte-query|\$lib\/api\/(?:v3\/)?client|[^'"]*\/queries\/[^'"]*)['"]/;
const NEEDS_BROWSER =
	/\.svelte['"]|['"](?:vitest-browser-svelte|vitest\/browser|\$lib\/test\/render)['"]|\$(?:state|derived|effect)\b|\b(?:document|window|HTMLElement|mount)\b/;

// Shrinking allowlist of pre-existing specs that mock query/API modules.
// New specs must fake HTTP via `$lib/test/api` and render with a real QueryClient.
const LEGACY_MOCK_SPECS = [
	'lib/features/album/components/AlbumCard.svelte.spec.ts',
	'lib/features/album/components/AlbumTrackList.svelte.spec.ts',
	'lib/features/album/components/UnmatchedFilesSection.svelte.spec.ts',
	'lib/features/artist/queries/ArtistQueries.spec.ts',
	'lib/features/discover/queries/DiscoverDemand.svelte.spec.ts',
	'lib/features/discover/state/deckSampler.spec.ts',
	'lib/features/downloads/queries/DownloadQueries.spec.ts',
	'lib/features/downloads/queries/DownloadSSE.spec.ts',
	'lib/features/downloads/queries/downloadActivitySync.spec.ts',
	'lib/features/following/queries/FollowQuery.spec.ts',
	'lib/features/library-management/components/ActivityTab.svelte.spec.ts',
	'lib/features/library-management/components/AlbumGroupingDialog.svelte.spec.ts',
	'lib/features/library-management/components/ArtistIdentityDesk.svelte.spec.ts',
	'lib/features/library-management/components/LibraryManagementPurgeDialog.svelte.spec.ts',
	'lib/features/library-management/components/LibraryRepairPanel.svelte.spec.ts',
	'lib/features/library-management/components/LibraryRootPolicyEditor.svelte.spec.ts',
	'lib/features/library-management/components/ManagementHoldSection.svelte.spec.ts',
	'lib/features/library-management/components/OrganizeTab.svelte.spec.ts',
	'lib/features/library-management/components/PreviewReviewWorkspace.svelte.spec.ts',
	'lib/features/library-management/components/RetagPairCard.svelte.spec.ts',
	'lib/features/library-management/queries/LibraryManagementQueries.spec.ts',
	'lib/features/library/components/ContributionMusicBrainzReview.svelte.spec.ts',
	'lib/features/library/components/TagEditor.svelte.spec.ts',
	'lib/features/library/components/edition/EditionPlate.svelte.spec.ts',
	'lib/features/library/queries/EditionQueries.spec.ts',
	'lib/features/library/queries/LibraryContributionQueries.spec.ts',
	'lib/features/library/queries/LibraryMutations.spec.ts',
	'lib/features/library/queries/LibraryQueries.spec.ts',
	'lib/features/player/playback/launchRadio.spec.ts',
	'lib/features/player/state/player.spec.ts',
	'lib/features/player/state/scrobble.spec.ts',
	'lib/features/player/state/scrobble.svelte.spec.ts',
	'lib/features/profile/components/ProfileConnectApps.svelte.spec.ts',
	'lib/features/profile/queries/ScrobblePreferencesQuery.spec.ts',
	'lib/features/profile/queries/SessionsQuery.spec.ts',
	'lib/features/remote-library/queries/SourcePlaylistMutations.spec.ts',
	'lib/features/requests/components/ActiveTab.svelte.spec.ts',
	'lib/features/requests/queries/RequestMutations.spec.ts',
	'lib/features/settings/components/PluginPanel.svelte.spec.ts',
	'lib/features/settings/components/SettingsCache.svelte.spec.ts',
	'lib/features/settings/components/SettingsDownloadPolicy.svelte.spec.ts',
	'lib/features/settings/components/SettingsLibrary.svelte.spec.ts',
	'lib/features/settings/components/SettingsMusicBrainz.svelte.spec.ts',
	'lib/features/settings/components/SettingsUsers.svelte.spec.ts',
	'lib/features/settings/components/UserQuotaEditor.svelte.spec.ts',
	'lib/features/settings/queries/musicbrainz/MusicBrainzMutations.spec.ts',
	'lib/features/settings/queries/musicbrainz/MusicBrainzQueries.spec.ts',
	'lib/queries/effects.spec.ts',
	'lib/queries/events/dispatcher.spec.ts',
	'lib/shell/ServiceHealthIndicator.svelte.spec.ts',
	'lib/utils/logout.spec.ts',
	'lib/utils/userSessionCleanup.spec.ts',
	'routes/layout-load.spec.ts',
	'routes/layout.svelte.spec.ts',
	'routes/library/contributions/[id]/page.svelte.spec.ts',
	'routes/login/login.svelte.spec.ts',
	'routes/playlists/[id]/page.svelte.spec.ts'
] as const;

const specs = (readdirSync(srcRoot, { recursive: true, encoding: 'utf8' }) as string[])
	.map((entry) => entry.replaceAll('\\', '/'))
	.filter(
		(entry) => /\.(?:spec|test)\.ts$/.test(entry) && entry !== 'lib/test/spec-hygiene.spec.ts'
	)
	.filter((entry) => statSync(join(srcRoot, entry)).isFile())
	.map((path) => ({ path, source: readFileSync(join(srcRoot, path), 'utf8') }));

describe('frontend spec hygiene', () => {
	it('forbids new query/API vi.mock specs and flags stale allowlist entries', () => {
		const allowed = new Set<string>(LEGACY_MOCK_SPECS);
		const offending = specs.filter((s) => FORBIDDEN_MOCK.test(s.source)).map((s) => s.path);
		const offendingSet = new Set(offending);
		expect(offending.filter((path) => !allowed.has(path))).toEqual([]);
		expect(LEGACY_MOCK_SPECS.filter((path) => !offendingSet.has(path))).toEqual([]);
	});

	it('forbids pure-TS *.svelte.spec.ts files that do not use Svelte or DOM', () => {
		const pure = specs
			.filter((s) => /\.svelte\.(?:spec|test)\.ts$/.test(s.path) && !NEEDS_BROWSER.test(s.source))
			.map((s) => s.path);
		expect(pure).toEqual([]);
	});
});
