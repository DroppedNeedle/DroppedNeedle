// Auth/users, Connect Apps, appearance/CSS themes, layouts/personalization,
// custom cards/feeds, notifications, plugins, backups, API keys, and remote sources.
import { AuthQueryKeyFactory } from '$lib/features/auth/queries/AuthQueryKeyFactory';
import { RemoteQueryKeyFactory } from '$lib/features/remote-library/queries/RemoteQueryKeyFactory';
import type { RemoteSource } from '$lib/features/remote-library/queries/types';
import { SettingsQueryKeyFactory } from '$lib/features/settings/queries/SettingsQueryKeyFactory';
import { PluginQueryKeyFactory } from '$lib/features/settings/queries/plugins/PluginQueryKeyFactory';
import {
	AppearanceQueryKeyFactory,
	CardQueryKeyFactory,
	ConnectAppsQueryKeyFactory,
	HomeQueryKeyFactory,
	LayoutQueryKeyFactory,
	NotificationQueryKeyFactory,
	ProblemsQueryKeyFactory,
	ProfileQueryKeyFactory,
	SessionsQueryKeyFactory,
	SystemQueryKeyFactory
} from '$lib/queries/featureKeys';
import type { Sweep, UserId } from './shared';

export const SHELL_AND_ADMIN_EFFECTS = {
	/** The admin's list of accounts. */
	usersChanged: (userId: UserId): Sweep[] => [{ key: AuthQueryKeyFactory.adminUsers(userId) }],
	/** Sign-in providers and password policy (`GET /api/v3/auth/providers`). */
	authProvidersChanged: (): Sweep[] => [{ key: AuthQueryKeyFactory.providers() }],
	/** Accounts a media server offers for import. */
	userImportCandidatesChanged: (userId: UserId, provider: string): Sweep[] => [
		{ key: AuthQueryKeyFactory.importCandidates(userId, provider) }
	],
	/** One account's quota. */
	userQuotaChanged: (accountId: string): Sweep[] => [
		{ key: AuthQueryKeyFactory.userQuota(accountId) }
	],
	/** The caller's app passwords. */
	appPasswordsChanged: (userId: string): Sweep[] => [
		{ key: ConnectAppsQueryKeyFactory.appPasswords(userId) }
	],
	/** The caller's share links. */
	sharesChanged: (userId: string): Sweep[] => [{ key: ConnectAppsQueryKeyFactory.shares(userId) }],
	/** Every account's app passwords, as the admin sees them. */
	appPasswordRosterChanged: (): Sweep[] => [
		{ key: ConnectAppsQueryKeyFactory.adminAppPasswords() }
	],
	/** The connect-apps settings, whether the web player's tracks are converted, and who may share. */
	connectAppsSettingsChanged: (): Sweep[] => [
		{ key: ConnectAppsQueryKeyFactory.settings() },
		{ key: ConnectAppsQueryKeyFactory.conversion() },
		{ everyScope: [ConnectAppsQueryKeyFactory.feature, 'shares'] }
	],
	/** The apps that may sign in through the browser. */
	appConnectSettingsChanged: (): Sweep[] => [{ key: ConnectAppsQueryKeyFactory.appConnect() }],
	/**
	 * The caller's kept CSS saves (their own appearance row is updated in place
	 * by `keepAnswer`, so `mine` is not refetched here).
	 */
	myAppearanceChanged: (userId: UserId): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.cssSaves(userId) }
	],
	/** The caller's named CSS themes and the admin moderation list. */
	cssThemesChanged: (userId: UserId): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.cssThemes(userId) },
		{ key: AppearanceQueryKeyFactory.adminCssThemes() }
	],
	/** The admin moderation list, reviews, and the caller's own and shared theme lists. */
	adminCssThemesChanged: (userId: UserId): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.adminCssThemes() },
		{ key: AppearanceQueryKeyFactory.sharedCssThemes(userId) },
		{ key: AppearanceQueryKeyFactory.cssThemes(userId) }
	],
	/** The site CSS or its switch, which every person's appearance carries. */
	siteAppearanceChanged: (): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.site() },
		{ everyScope: [AppearanceQueryKeyFactory.feature, 'mine'] }
	],
	/** One account's custom CSS, as the admin sees it. */
	userCustomCssChanged: (accountId: string): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.userCustomCss(accountId) }
	],
	/** The caller's own Connect Apps choices. */
	myConnectAppsChanged: (userId: string): Sweep[] => [
		{ key: ConnectAppsQueryKeyFactory.mine(userId) }
	],
	/** Home, in every scope. */
	homeChanged: (): Sweep[] => [{ everyScope: [HomeQueryKeyFactory.feature] }],
	/**
	 * A page's board moved: the caller's own or the house layout was saved or
	 * reset. The caller's board, the house layout and, for Home, the page,
	 * whose server build skips the widgets the board leaves off.
	 */
	layoutChanged: (userId: UserId, page: string): Sweep[] => [
		{ key: LayoutQueryKeyFactory.me(userId, page) },
		{ key: LayoutQueryKeyFactory.shared(page) },
		...(page === 'home' ? [{ key: HomeQueryKeyFactory.home(userId) }] : [])
	],
	/**
	 * The admins' personalization mode or code cards policy changed: which board
	 * everyone sees, who may arrange it, and which code cards run, so every
	 * board, Home, and custom card query refreshes with it.
	 */
	personalizationChanged: (): Sweep[] => [
		{ key: LayoutQueryKeyFactory.personalization() },
		{ everyScope: [LayoutQueryKeyFactory.feature] },
		{ everyScope: [HomeQueryKeyFactory.feature, 'page'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'list'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'plugin-routes'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'feeds'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'feed-data'] },
		{ key: CardQueryKeyFactory.settings() },
		{ key: CardQueryKeyFactory.usage() }
	],
	/** The caller's custom card library changed (created, updated, deleted, duplicated or imported). */
	cardsChanged: (userId: UserId): Sweep[] => [
		{ key: CardQueryKeyFactory.lists(userId) },
		{ key: CardQueryKeyFactory.usage() },
		{ key: LayoutQueryKeyFactory.me(userId, 'home') }
	],
	/** A shared house custom card changed: refresh every card list, admin usage, and board layouts. */
	houseCardsChanged: (): Sweep[] => [
		{ everyScope: [CardQueryKeyFactory.feature, 'list'] },
		{ key: CardQueryKeyFactory.usage() },
		{ everyScope: [LayoutQueryKeyFactory.feature] }
	],
	/** One card's caller-private KV state changed. */
	cardStateChanged: (userId: UserId, cardId: string): Sweep[] => [
		{ key: CardQueryKeyFactory.state(userId, cardId) }
	],
	/** Admin-configured named card feeds changed (created, updated, or deleted). */
	cardFeedsChanged: (): Sweep[] => [
		{ key: CardQueryKeyFactory.adminFeeds() },
		{ everyScope: [CardQueryKeyFactory.feature, 'feeds'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'feed-data'] }
	],
	/** Installed plugins, in every scope, and their card-callable routes. */
	pluginsChanged: (): Sweep[] => [
		{ everyScope: [PluginQueryKeyFactory.feature] },
		{ everyScope: [CardQueryKeyFactory.feature, 'plugin-routes'] }
	],
	/** Files one plugin added. */
	pluginFilesChanged: (name: string): Sweep[] => [{ key: PluginQueryKeyFactory.files(name) }],
	/** One account's profile. */
	profileChanged: (userId: string): Sweep[] => [{ key: ProfileQueryKeyFactory.profile(userId) }],
	/** Instance-wide notification settings saved: refresh Settings and every caller's Profile notifications row. */
	notificationSettingsSaved: (): Sweep[] => [
		{ everyScope: [NotificationQueryKeyFactory.feature, 'settings'] },
		{ everyScope: [NotificationQueryKeyFactory.feature, 'mine'] },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** Admin notification targets created, edited or removed. */
	adminNotificationsChanged: (): Sweep[] => [{ key: NotificationQueryKeyFactory.adminTargets() }],
	/** One person's own notification targets or event switches changed. */
	myNotificationsChanged: (userId: UserId): Sweep[] => [
		{ key: NotificationQueryKeyFactory.mine(userId) }
	],
	/** Everything shown for one of the caller's media servers. */
	remoteSourceChanged: (userId: UserId, source: RemoteSource): Sweep[] => [
		{ key: RemoteQueryKeyFactory.source(userId, source) }
	],
	/** The caller's signed-in sessions. */
	sessionsChanged: (userId: UserId): Sweep[] => [{ key: SessionsQueryKeyFactory.list(userId) }],
	/** Admin API keys were created or revoked. */
	apiKeysChanged: (): Sweep[] => [{ key: SettingsQueryKeyFactory.apiKeys() }],
	/** The database backups and their checks. */
	backupsChanged: (): Sweep[] => [
		{ key: SystemQueryKeyFactory.backups() },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The metadata cache's sizes. */
	cacheStatsChanged: (userId: UserId): Sweep[] => [
		{ key: SettingsQueryKeyFactory.cacheStats(userId) }
	],
	/** The unheld songs retention dry-run preview. */
	unheldPreviewChanged: (userId: UserId): Sweep[] => [
		{ key: SettingsQueryKeyFactory.unheldPreviewPrefix(userId) }
	],
	/** Which services are set up, as the setup dots read it. */
	integrationStatusChanged: (userId: UserId): Sweep[] => [
		{ key: HomeQueryKeyFactory.integrationStatus(userId) }
	]
};
