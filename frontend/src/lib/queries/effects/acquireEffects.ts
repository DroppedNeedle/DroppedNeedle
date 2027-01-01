// Downloads, requests, search jobs, drop imports, wanted, follows, approvals,
// quarantine, upgrades, import folder, and Lidarr facts.
import { key, userScope } from '$lib/queries/keys';
import { DiscoverQueryKeyFactory } from '$lib/features/discover/queries/DiscoverQueryKeyFactory';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import { FollowQueryKeyFactory } from '$lib/features/following/queries/FollowQueryKeyFactory';
import { LibraryManagementQueryKeyFactory } from '$lib/features/library-management/queries/LibraryManagementQueryKeyFactory';
import { RequestQueryKeyFactory } from '$lib/features/requests/queries/RequestQueryKeyFactory';
import { SettingsQueryKeyFactory } from '$lib/features/settings/queries/SettingsQueryKeyFactory';
import {
	DropImportQueryKeyFactory,
	HomeQueryKeyFactory,
	LidarrImportQueryKeyFactory,
	ProblemsQueryKeyFactory,
	WantedQueryKeyFactory
} from '$lib/queries/featureKeys';
import { cardReads, everyCardReads, type Sweep, type UserId } from './shared';

export const ACQUIRE_EFFECTS = {
	/** The download queue moved: a task, its status, its source or a held file. */
	downloadsChanged: (userId: UserId): Sweep[] => [
		{ key: DownloadQueryKeyFactory.tasksPrefix(userId) },
		...cardReads(userId, ['admin.downloads']),
		{ key: LibraryManagementQueryKeyFactory.audioHealthReplacements() }
	],
	/**
	 * The caller's requests, and their week, past weeks, the albums they kept
	 * from them, new releases and Home's teaser, whose rows read them as their
	 * state.
	 */
	requestsChanged: (userId: UserId): Sweep[] => [
		{ key: RequestQueryKeyFactory.all(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId) },
		{ key: DiscoverQueryKeyFactory.v3.pastWeeks(userId) },
		{ key: DiscoverQueryKeyFactory.v3.found(userId) },
		{ key: DiscoverQueryKeyFactory.v3.newReleases(userId) },
		{ key: HomeQueryKeyFactory.home(userId) },
		...cardReads(userId, ['following.releases'])
	],
	/**
	 * An intermediate download tick moved request status: actively refresh
	 * request lists and mark slow Discover, Home and card views stale without
	 * triggering active refetches on every tick.
	 */
	downloadRequestsChanged: (userId: UserId): Sweep[] => [
		{ key: RequestQueryKeyFactory.all(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId), mark: true },
		{ key: DiscoverQueryKeyFactory.v3.pastWeeks(userId), mark: true },
		{ key: DiscoverQueryKeyFactory.v3.found(userId), mark: true },
		{ key: DiscoverQueryKeyFactory.v3.newReleases(userId), mark: true },
		{ key: HomeQueryKeyFactory.home(userId), mark: true },
		...cardReads(userId, ['following.releases', 'admin.downloads'], { mark: true })
	],
	/** One manual album search moved. */
	searchJobChanged: (userId: UserId, jobId: string): Sweep[] => [
		{ key: DownloadQueryKeyFactory.searchJob(userId, jobId) }
	],
	/** The caller's manual album searches, whichever moved. */
	searchJobsChanged: (userId: UserId): Sweep[] => [
		{ key: key(userScope(userId), DownloadQueryKeyFactory.feature, 'search') }
	],
	/** The caller's drop imports, and the held files they leave. */
	dropImportsChanged: (userId: UserId): Sweep[] => [
		{ everyScope: [DropImportQueryKeyFactory.feature] },
		{ key: DownloadQueryKeyFactory.heldPrefix(userId) }
	],
	/** New releases from followed artists. */
	newReleasesChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.newReleasesUnseen(userId) },
		...cardReads(userId, ['following.releases'])
	],
	/** Concerts for followed artists. */
	concertsChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.concertsUnseen(userId) },
		{ key: FollowQueryKeyFactory.concerts(userId) }
	],
	/** The caller's wanted albums. */
	wantedChanged: (userId: UserId): Sweep[] => [{ key: WantedQueryKeyFactory.list(userId) }],
	/** Whether each download source is ready, and Home's setup prompts that read it. */
	downloadReadinessChanged: (): Sweep[] => [
		{ key: DownloadQueryKeyFactory.clientStatus() },
		{ key: DownloadQueryKeyFactory.sabnzbdStatus() },
		{ key: DownloadQueryKeyFactory.nzbgetStatus() },
		{ key: DownloadQueryKeyFactory.deemixStatus() },
		{ everyScope: [HomeQueryKeyFactory.feature] },
		{ key: ProblemsQueryKeyFactory.list() },
		{ key: LibraryManagementQueryKeyFactory.audioHealthReplacements() }
	],
	/** The Soulseek connection settings. */
	slskdSettingsChanged: (): Sweep[] => [
		{ key: DownloadQueryKeyFactory.clientConfig() },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The Usenet settings: SABnzbd, NZBGet, Prowlarr, the indexers and the search backend. */
	usenetSettingsChanged: (): Sweep[] => [
		{ key: DownloadQueryKeyFactory.sabnzbd() },
		{ key: DownloadQueryKeyFactory.nzbget() },
		{ key: DownloadQueryKeyFactory.prowlarr() },
		{ key: DownloadQueryKeyFactory.indexers() },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The Deemix connection settings. */
	deemixSettingsChanged: (): Sweep[] => [
		{ key: DownloadQueryKeyFactory.deemix() },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The order download sources are tried in. */
	sourcePriorityChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.sourcePriority() }],
	/** The download policy. */
	downloadPolicyChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.policy() }],
	/** The wanted watcher's settings. */
	wantedSettingsChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.wantedSettings() }],
	/** The import folder setting, and so what its status says. */
	importFolderChanged: (userId: UserId): Sweep[] => [
		{ key: SettingsQueryKeyFactory.importFolderStatus(userId) },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** Any download, in the caller's views and the admin's. */
	anyDownloadChanged: (): Sweep[] => [
		{ everyScope: [DownloadQueryKeyFactory.feature] },
		...everyCardReads(['admin.downloads'])
	],
	/** Any request, in the caller's views and the admin's. */
	anyRequestChanged: (): Sweep[] => [{ everyScope: [RequestQueryKeyFactory.feature] }],
	/** The download quarantine. */
	quarantineChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.quarantine() }],
	/** Albums below the quality cutoff. */
	upgradesChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.cutoffUnmet() }],
	/** Auto-download approvals waiting for an admin, their batches and their count. */
	autoDownloadApprovalsChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.adminApprovals(userId) }
	],
	/** The count of approvals waiting for an admin. */
	pendingApprovalsChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.pendingApprovalCount(userId), exact: true }
	],
	/** Request approval rows and grouped approval cards (including library adds). */
	requestApprovalsChanged: (userId: UserId): Sweep[] => [
		{ key: RequestQueryKeyFactory.approvals(userId) },
		{ key: RequestQueryKeyFactory.approvalBatches(userId) }
	],
	/** The artists the caller follows. */
	followedArtistsChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.artists(userId) }
	],
	/** Wanted albums, in every scope. */
	anyWantedChanged: (): Sweep[] => [{ everyScope: [WantedQueryKeyFactory.feature] }],
	/** The Lidarr connection. */
	lidarrSettingsChanged: (): Sweep[] => [{ key: LidarrImportQueryKeyFactory.config() }],
	/** Artists Lidarr offers for import. */
	lidarrCandidatesChanged: (userId: UserId): Sweep[] => [
		{ key: LidarrImportQueryKeyFactory.candidates(userId) }
	],
	/** Follows, new releases and approvals, in every scope. */
	anyFollowChanged: (): Sweep[] => [
		{ everyScope: ['following'] },
		{ everyScope: ['follow'] },
		...everyCardReads(['following.releases'])
	],
	/** The caller's task list itself, not the lists nested under it. */
	downloadTaskListChanged: (userId: UserId): Sweep[] => [
		{ key: DownloadQueryKeyFactory.tasks(userId), exact: true }
	],
	/** The caller's download activity summary. */
	downloadActivityChanged: (userId: UserId): Sweep[] => [
		{ key: DownloadQueryKeyFactory.activity(userId), exact: true }
	],
	/** The caller's held files. */
	heldFilesChanged: (userId: UserId): Sweep[] => [
		{ key: DownloadQueryKeyFactory.heldPrefix(userId) }
	]
};
