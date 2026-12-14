import { page } from 'vitest/browser';
import { describe, expect, it, vi, beforeEach, afterEach, onTestFinished } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { createRawSnippet, tick } from 'svelte';

const { routeState, shellModuleState } = vi.hoisted(() => ({
	routeState: { pathname: '/' },
	shellModuleState: {
		playerImports: 0,
		shellFailures: 0,
		playlistFailures: 0,
		discographyFailures: 0
	}
}));
const { batchRequestMock } = vi.hoisted(() => ({ batchRequestMock: vi.fn() }));

vi.mock('$app/environment', () => ({ browser: true, building: false, dev: false }));
vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	beforeNavigate: vi.fn(),
	afterNavigate: vi.fn()
}));
vi.mock('$app/paths', () => ({
	base: '',
	assets: '',
	resolve: vi.fn((_route: string, params: Record<string, string>) => `/${params?.id ?? ''}`),
	resolveRoute: vi.fn((_route: string, params: Record<string, string>) => `/${params?.id ?? ''}`),
	asset: vi.fn((file: string) => file)
}));
vi.mock('$app/state', () => ({
	page: {
		get url() {
			return new URL(routeState.pathname, 'http://localhost');
		}
	}
}));
vi.mock('$app/stores', () => ({
	page: {
		subscribe: vi.fn((cb: (v: unknown) => void) => {
			cb({
				url: new URL('http://localhost/'),
				params: {},
				route: { id: '/' },
				status: 200,
				error: null,
				data: {},
				form: null,
				state: {}
			});
			return () => {};
		})
	}
}));
vi.mock('$lib/stores/library', () => ({
	libraryStore: {
		subscribe: vi.fn((cb: (v: unknown) => void) => {
			cb({
				mbidSet: new Set<string>(),
				requestedSet: new Set<string>(),
				loading: false,
				lastUpdated: null,
				initialized: true
			});
			return () => {};
		}),
		initialize: vi.fn(),
		setSession: vi.fn()
	}
}));
// The shell's session-wide reads answer from fixed state, with no network.
vi.mock('$lib/features/home/queries/home.svelte', () => ({
	getIntegrationStatusQuery: vi.fn(() => ({ data: integrationState })),
	useIntegrationStatus: () => ({ current: integrationState })
}));
vi.mock('$lib/features/settings/queries/AdvancedSettingsReads.svelte', () => ({
	loadAdvancedSettings: vi.fn(() => ({ data: undefined })),
	setDirectRemoteImagesEnabled: vi.fn(),
	directRemoteImages: { current: true }
}));
vi.mock('$lib/features/player/state/nowPlayingSessions.svelte', () => ({
	nowPlayingStore: { sessions: [], start: vi.fn(), stop: vi.fn() }
}));
vi.mock('$lib/features/player/state/nowPlayingReporter.svelte', () => ({
	nowPlayingReporter: { start: vi.fn(), stop: vi.fn() }
}));
const { serverEventsMock } = vi.hoisted(() => ({
	serverEventsMock: { start: vi.fn(), stop: vi.fn(), on: vi.fn(() => () => {}) }
}));
vi.mock('$lib/queries/events/dispatcher', () => ({
	serverEvents: serverEventsMock,
	createEventDispatcher: vi.fn(() => serverEventsMock)
}));
const { muxMock } = vi.hoisted(() => ({
	muxMock: {
		connect: vi.fn(),
		disconnect: vi.fn(),
		on: vi.fn(() => () => {}),
		onConnect: vi.fn(() => () => {}),
		onMissed: vi.fn(() => () => {}),
		serverBack: vi.fn(),
		isConnected: false
	}
}));
vi.mock('$lib/queries/events/MuxEventStream', () => ({
	muxEventStream: muxMock,
	createMuxEventStream: vi.fn(() => muxMock),
	clearStoredMuxCursor: vi.fn()
}));
const { syncStatusMock } = vi.hoisted(() => ({
	syncStatusMock: { connect: vi.fn(), disconnect: vi.fn() }
}));
vi.mock('$lib/stores/syncStatus.svelte', () => ({ syncStatus: syncStatusMock }));
vi.mock('$lib/features/player/state/player.svelte', () => ({
	playerStore: {
		isPlayerVisible: false,
		isPlaying: false,
		nowPlaying: null,
		progress: 0,
		duration: 0,
		volume: 50,
		currentQueueItem: null,
		togglePlay: vi.fn(),
		seekTo: vi.fn(),
		setVolume: vi.fn(),
		restoreSession: vi.fn(() => null)
	}
}));
vi.mock('$lib/features/player/playback/launchYouTubePlayback', () => ({
	launchYouTubePlayback: vi.fn()
}));
vi.mock('$lib/features/player/state/scrobble.svelte', () => ({
	scrobbleManager: { init: vi.fn().mockResolvedValue(undefined) }
}));
vi.mock('$lib/media/lazyImage', () => ({
	cancelPendingImages: vi.fn(),
	lazyImage: vi.fn(() => ({ destroy: vi.fn(), update: vi.fn() })),
	resetLazyImage: vi.fn(),
	swapEagerImage: vi.fn()
}));
vi.mock('$lib/features/downloads/queries/DownloadMutations.svelte', () => ({
	createRequestBatchMutation: () => ({ mutateAsync: batchRequestMock })
}));
vi.mock('$lib/shell/navigationProgress', () => ({
	createNavigationProgressController: vi.fn(() => ({
		start: vi.fn(),
		finish: vi.fn(),
		cleanup: vi.fn()
	}))
}));
vi.mock('$lib/features/player/components/Player.svelte', () => {
	shellModuleState.playerImports += 1;
	const Comp = function () {};
	Comp.prototype = {};
	return { default: Comp };
});
vi.mock('$lib/features/search/components/SearchSuggestions.svelte', () => {
	const Comp = function () {};
	Comp.prototype = {};
	return { default: Comp };
});
vi.mock('$lib/media/icons/YouTubeIcon.svelte', () => {
	const Comp = function () {};
	Comp.prototype = {};
	return { default: Comp };
});
vi.mock('$lib/shell/DownloadsNavBadge.svelte', () => {
	const Comp = function () {};
	Comp.prototype = {};
	return { default: Comp };
});
vi.mock('$lib/shell/PendingApprovalNavBadge.svelte', () => {
	const Comp = function () {};
	Comp.prototype = {};
	return { default: Comp };
});
vi.mock('$lib/shell/lazyComponentLoaders', () => ({
	loadAuthenticatedAppShell: async () => {
		if (shellModuleState.shellFailures > 0) {
			shellModuleState.shellFailures -= 1;
			throw new Error('shell chunk unavailable');
		}
		return (await import('$lib/shell/AuthenticatedAppShell.svelte')).default;
	},
	loadPlaylistModal: async () => {
		if (shellModuleState.playlistFailures > 0) {
			shellModuleState.playlistFailures -= 1;
			throw new Error('playlist chunk unavailable');
		}
		return (await import('$lib/features/playlists/components/AddToPlaylistModal.svelte')).default;
	},
	loadDiscographyModal: async () => {
		if (shellModuleState.discographyFailures > 0) {
			shellModuleState.discographyFailures -= 1;
			throw new Error('discography chunk unavailable');
		}
		return (await import('$lib/features/downloads/components/DiscographyDownloadModal.svelte'))
			.default;
	},
	loadJamDrawer: async () =>
		(await import('$lib/features/jam/components/JamDrawer.svelte')).default,
	loadWhatsNewModal: async () => (await import('$lib/shell/WhatsNewModal.svelte')).default,
	loadPlayer: async () => (await import('$lib/features/player/components/Player.svelte')).default,
	loadPreviewWidget: async () =>
		(await import('$lib/features/discover/components/PreviewWidget.svelte')).default,
	loadSearchDialog: async () =>
		(await import('$lib/features/search/components/SearchDialog.svelte')).default,
	loadMoreNavSheet: async () => (await import('$lib/shell/MoreNavSheet.svelte')).default
}));

import Layout from './+layout.svelte';
import type { components } from '$lib/api/v3/openapi';
import { queryClient } from '$lib/queries/QueryClient';
import { nowPlayingStore } from '$lib/features/player/state/nowPlayingSessions.svelte';
import { nowPlayingReporter } from '$lib/features/player/state/nowPlayingReporter.svelte';
import { authStore, type AuthUser } from '$lib/stores/authStore.svelte';
import { sidebarStore } from '$lib/stores/sidebar.svelte';
import { discographyDownloadStore } from '$lib/features/downloads/state/discographyDownload.svelte';
import { batchDownloadStore } from '$lib/features/downloads/state/batchDownloadStatus.svelte';
import { resetPlaylistModal } from '$lib/features/playlists/state/playlistModal.svelte';
import { fakeApi } from '$lib/test/api';

const NO_SAVED_QUEUE = {
	tracks: [],
	current_index: null,
	position_ms: 0,
	changed_at: 0,
	changed_by: ''
};

type IntegrationState = {
	download_client: boolean;
	library: boolean;
	jellyfin: boolean;
	listenbrainz: boolean;
	youtube: boolean;
	localfiles: boolean;
	lastfm: boolean;
	loaded: boolean;
};

const integrationState: IntegrationState = {
	download_client: false,
	library: true,
	jellyfin: false,
	listenbrainz: false,
	youtube: false,
	localfiles: false,
	lastfm: false,
	loaded: true
};

const childrenSnippet = createRawSnippet(() => ({
	render: () => '<div data-testid="page-content">Page</div>'
}));

async function renderLayout() {
	return await render(Layout, {
		props: { children: childrenSnippet } as Record<string, unknown>
	} as Parameters<typeof render<typeof Layout>>[1]);
}

describe('+layout.svelte sidebar', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		localStorage.clear();
		sidebarStore.show(false);
		queryClient.clear();
		routeState.pathname = '/';
		shellModuleState.shellFailures = 0;
		shellModuleState.playlistFailures = 0;
		shellModuleState.discographyFailures = 0;
		resetPlaylistModal();
		discographyDownloadStore.close();
		batchDownloadStore.clear();
		batchRequestMock.mockReset();
		batchRequestMock.mockResolvedValue({
			success: false,
			requested: 0,
			skipped: 0,
			overflow: 0
		});
		authStore.clear();
		Object.assign(integrationState, {
			download_client: false,
			library: true,
			jellyfin: false,
			listenbrainz: false,
			youtube: false,
			localfiles: false,
			lastfm: false,
			loaded: true
		});
	});

	it('does not load authenticated shell modules on an auth-free route', async () => {
		routeState.pathname = '/login';
		await renderLayout();

		await expect.element(page.getByTestId('page-content')).toBeVisible();
		expect(shellModuleState.playerImports).toBe(0);
	});

	it('shows the labelled admin section with Library Management to an admin only', async () => {
		await page.viewport(1280, 800);
		authStore.setUser(testUser('admin'));
		const admin = await renderLayout();
		await expect.element(page.getByText('Admin', { exact: true })).toBeInTheDocument();
		const link = page
			.getByTestId('app-shell')
			.getByRole('link', { name: 'Library Management', exact: true, includeHidden: true })
			.first();
		await expect.element(link).toBeInTheDocument();
		await expect.element(link).toHaveAttribute('href', '/library/management');
		await expect.element(link).toHaveAttribute('aria-label', 'Library Management');
		admin.unmount();

		authStore.setUser(testUser('user'));
		await renderLayout();
		await expect.element(page.getByText('Admin', { exact: true })).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Library Management' }))
			.not.toBeInTheDocument();
	});

	it('reflects the account sidebar state and saves toggles on #main-drawer', async () => {
		await page.viewport(1280, 800);
		type MyAppearance = components['schemas']['MyAppearance'];
		type AppearanceUpdate = components['schemas']['AppearanceUpdate'];
		let appearance: MyAppearance = {
			theme: 'dark',
			custom_css: { text: '', enabled: true, saved_at: null },
			sidebar_expanded: true,
			track_popularity_flames: 'all',
			site: { css: '', allow_user_css: true },
			stored: true
		};
		const api = fakeApi({
			'GET /api/v3/me/appearance': () => appearance,
			'PUT /api/v3/me/appearance': ({ body }) => {
				const update = body as AppearanceUpdate;
				appearance = {
					...appearance,
					theme: update.theme ?? appearance.theme,
					sidebar_expanded: update.sidebar_expanded ?? appearance.sidebar_expanded
				};
				return appearance;
			},
			'GET /api/v3/admin/problems': { checked_at: 0, problems: [] },
			'GET /api/v3/system/health': { degraded: [] },
			'GET /api/v3/version': { version: '3.2.0', build_date: '', channel: 'stable' },
			'GET /api/v3/version/check-update': {
				check_failed: false,
				comparison_failed: false,
				current_version: '3.2.0',
				latest_version: '3.2.0',
				update_available: false
			},
			'GET /api/v3/version/releases': [],
			'GET /api/v3/download/access': { allowed: false },
			'GET /api/v3/downloads/activity-summary': {
				revision: 0,
				active_count: 0,
				held_count: 0,
				failed_count: 0,
				landed_release_group_mbids: []
			},
			'GET /api/v3/library/activity': { items: [], revisions: {}, work_items: [] },
			'GET /api/v3/library/stats': {
				check_count: 0,
				favorite_albums: 0,
				favorite_artists: 0,
				favorite_tracks: 0,
				format_breakdown: {},
				guess_count: 0,
				local_only_count: 0,
				looks_wrong_count: 0,
				not_found_count: 0,
				review_count: 0,
				total_albums: 0,
				total_artists: 0,
				total_size_bytes: 0,
				total_tracks: 0,
				lossless_tracks: 0,
				your_plays: 0
			},
			'GET /api/v3/following/concerts/unseen-count': { count: 0 },
			'GET /api/v3/following/new-releases/unseen-count': { count: 0 },
			'GET /api/v3/me/section-prefs': { pages: {} },
			'GET /api/v3/me/play-queue': NO_SAVED_QUEUE,
			'GET /api/v3/jam': { jam: null, invites: [] }
		});
		authStore.setUser({ ...testUser('user'), id: 'user-shell-sidebar' });
		await renderLayout();

		await expect
			.element(page.getByRole('checkbox', { name: 'Collapse sidebar', includeHidden: true }))
			.toBeChecked();
		const collapseButton = page.getByRole('button', { name: 'Collapse sidebar' });
		await expect.element(collapseButton).toBeVisible();
		await expect.element(collapseButton).toHaveAttribute('aria-expanded', 'true');
		await expect.element(page.getByRole('button', { name: 'Log out' })).toBeVisible();
		await expect.element(page.getByText('Collapse sidebar', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Log out', { exact: true })).toBeVisible();
		// Rotation stays on the icon only so the visible label text is never mirrored.
		expect(
			getComputedStyle(page.getByText('Collapse sidebar', { exact: true }).element()).transform
		).toBe('none');

		await collapseButton.click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
			.toEqual({ sidebar_expanded: false });
		await expect
			.element(page.getByRole('checkbox', { name: 'Expand sidebar', includeHidden: true }))
			.not.toBeChecked();
		const expandButton = page.getByRole('button', { name: 'Expand sidebar' });
		await expect.element(expandButton).toHaveAttribute('aria-expanded', 'false');
		await expect.element(page.getByText('Expand sidebar', { exact: true })).not.toBeVisible();
		await expect.element(page.getByText('Log out', { exact: true })).not.toBeVisible();
		// Collapsed rail allows tooltip-right overflow instead of clipping footer tooltips.
		const rail = document.querySelector<HTMLElement>('.dn-rail');
		expect(rail).not.toBeNull();
		expect(getComputedStyle(rail!).overflow).toBe('visible');

		await expandButton.click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
			.toEqual({ sidebar_expanded: true });
		await expect
			.element(page.getByRole('checkbox', { name: 'Collapse sidebar', includeHidden: true }))
			.toBeChecked();
		await expect.element(page.getByText('Collapse sidebar', { exact: true })).toBeVisible();
	});

	it('marks Settings active and lets the standalone setup page scroll', async () => {
		await page.viewport(1280, 800);
		const appearance: components['schemas']['MyAppearance'] = {
			theme: 'dark',
			custom_css: { text: '', enabled: true, saved_at: null },
			sidebar_expanded: true,
			track_popularity_flames: 'all',
			site: { css: '', allow_user_css: true },
			stored: true
		};
		fakeApi({
			'GET /api/v3/me/appearance': () => appearance,
			'GET /api/v3/admin/problems': { checked_at: 0, problems: [] },
			'GET /api/v3/system/health': { degraded: [] },
			'GET /api/v3/version': { version: '3.2.0', build_date: '', channel: 'stable' },
			'GET /api/v3/version/check-update': {
				check_failed: false,
				comparison_failed: false,
				current_version: '3.2.0',
				latest_version: '3.3.0',
				update_available: true
			},
			'GET /api/v3/version/releases': [],
			'GET /api/v3/download/access': { allowed: false },
			'GET /api/v3/downloads/activity-summary': {
				revision: 0,
				active_count: 0,
				held_count: 0,
				failed_count: 0,
				landed_release_group_mbids: []
			},
			'GET /api/v3/library/activity': { items: [], revisions: {}, work_items: [] },
			'GET /api/v3/library/stats': {
				check_count: 0,
				favorite_albums: 0,
				favorite_artists: 0,
				favorite_tracks: 0,
				format_breakdown: {},
				guess_count: 0,
				local_only_count: 0,
				looks_wrong_count: 0,
				not_found_count: 0,
				review_count: 0,
				total_albums: 0,
				total_artists: 0,
				total_size_bytes: 0,
				total_tracks: 0,
				lossless_tracks: 0,
				your_plays: 0
			},
			'GET /api/v3/following/concerts/unseen-count': { count: 0 },
			'GET /api/v3/following/new-releases/unseen-count': { count: 0 },
			'GET /api/v3/me/section-prefs': { pages: {} },
			'GET /api/v3/me/play-queue': NO_SAVED_QUEUE,
			'GET /api/v3/jam': { jam: null, invites: [] }
		});
		const prevPath = window.location.pathname;
		window.history.replaceState({}, '', '/settings');
		routeState.pathname = '/settings';
		try {
			authStore.setUser({ ...testUser('admin'), id: 'admin-shell-sidebar' });
			const settings = await renderLayout();

			const settingsLink = page.getByRole('link', { name: /Settings/i }).first();
			await expect.element(settingsLink).toBeVisible();
			await expect.element(settingsLink).toHaveAttribute('aria-current', 'page');
			await expect.element(settingsLink.getByText('Settings', { exact: true })).toBeVisible();
			settings.unmount();

			window.history.replaceState({}, '', '/settings/setup');
			routeState.pathname = '/settings/setup';
			await renderLayout();
			const content = page.getByTestId('page-content');
			await expect.element(content).toBeVisible();
			content.element().style.minHeight = '150vh';
			await expect
				.poll(() => document.scrollingElement?.scrollHeight ?? 0)
				.toBeGreaterThan(window.innerHeight);
		} finally {
			window.history.replaceState({}, '', prevPath);
		}
	});

	it('leaves #main-drawer unchecked on narrow viewports so mobile scrolling is not locked', async () => {
		type MyAppearance = components['schemas']['MyAppearance'];
		const appearance: MyAppearance = {
			theme: 'dark',
			custom_css: { text: '', enabled: true, saved_at: null },
			sidebar_expanded: true,
			track_popularity_flames: 'all',
			site: { css: '', allow_user_css: true },
			stored: true
		};
		const api = fakeApi({
			'GET /api/v3/me/appearance': () => appearance,
			'PUT /api/v3/me/appearance': () => appearance,
			'GET /api/v3/admin/problems': { checked_at: 0, problems: [] },
			'GET /api/v3/system/health': { degraded: [] },
			'GET /api/v3/version': { version: '3.2.0', build_date: '', channel: 'stable' },
			'GET /api/v3/version/check-update': {
				check_failed: false,
				comparison_failed: false,
				current_version: '3.2.0',
				latest_version: '3.2.0',
				update_available: false
			},
			'GET /api/v3/version/releases': [],
			'GET /api/v3/download/access': { allowed: false },
			'GET /api/v3/downloads/activity-summary': {
				revision: 0,
				active_count: 0,
				held_count: 0,
				failed_count: 0,
				landed_release_group_mbids: []
			},
			'GET /api/v3/library/activity': { items: [], revisions: {}, work_items: [] },
			'GET /api/v3/library/stats': {
				check_count: 0,
				favorite_albums: 0,
				favorite_artists: 0,
				favorite_tracks: 0,
				format_breakdown: {},
				guess_count: 0,
				local_only_count: 0,
				looks_wrong_count: 0,
				not_found_count: 0,
				review_count: 0,
				total_albums: 0,
				total_artists: 0,
				total_size_bytes: 0,
				total_tracks: 0,
				lossless_tracks: 0,
				your_plays: 0
			},
			'GET /api/v3/following/concerts/unseen-count': { count: 0 },
			'GET /api/v3/following/new-releases/unseen-count': { count: 0 },
			'GET /api/v3/me/section-prefs': { pages: {} },
			'GET /api/v3/me/play-queue': NO_SAVED_QUEUE,
			'GET /api/v3/jam': { jam: null, invites: [] }
		});
		try {
			await page.viewport(390, 844);
			authStore.setUser({ ...testUser('user'), id: 'user-mobile-sidebar' });
			await renderLayout();
			await expect.element(page.getByTestId('page-content')).toBeVisible();

			await expect.poll(() => sidebarStore.expanded).toBe(true);
			await expect
				.element(page.getByRole('checkbox', { name: 'Collapse sidebar', includeHidden: true }))
				.not.toBeChecked();
			expect(document.querySelector('.dn-rail')).toBeNull();
			expect(getComputedStyle(document.documentElement).overflow).not.toBe('hidden');

			await page.viewport(1280, 800);
			await expect
				.element(page.getByRole('checkbox', { name: 'Collapse sidebar', includeHidden: true }))
				.toBeChecked();
			expect(document.querySelector('.dn-rail')).not.toBeNull();
			expect(api.calls('PUT /api/v3/me/appearance')).toEqual([]);
		} finally {
			await page.viewport(1280, 800);
		}
	});
});

function testUser(role: AuthUser['role'] = 'user'): AuthUser {
	return {
		id: 'user-1',
		display_name: 'Test User',
		role,
		email: null,
		avatar_url: null,
		username: 'testuser',
		username_display: 'testuser',
		providers: ['local']
	};
}

describe('+layout.svelte auth-reactive session state (#155)', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		discographyDownloadStore.close();
		batchDownloadStore.clear();
		batchRequestMock.mockReset();
		batchRequestMock.mockResolvedValue({
			success: false,
			requested: 0,
			skipped: 0,
			overflow: 0
		});
		authStore.clear();
	});

	afterEach(() => {
		discographyDownloadStore.close();
		batchDownloadStore.clear();
		authStore.clear();
	});

	it('starts no session services when unauthenticated', async () => {
		await renderLayout();
		await vi.waitFor(() => expect(syncStatusMock.disconnect).toHaveBeenCalled());
		expect(syncStatusMock.connect).not.toHaveBeenCalled();
		expect(nowPlayingStore.start).not.toHaveBeenCalled();
	});

	it('starts session services when authenticated at mount', async () => {
		authStore.setUser(testUser());
		await renderLayout();
		await vi.waitFor(() => expect(nowPlayingStore.start).toHaveBeenCalled());
		expect(nowPlayingReporter.start).toHaveBeenCalled();
		expect(serverEventsMock.start).toHaveBeenCalledWith({ userId: testUser().id, isAdmin: false });
		await vi.waitFor(() => expect(syncStatusMock.connect).toHaveBeenCalled());
		await vi.waitFor(() => expect(muxMock.connect).toHaveBeenCalled());
		// the dispatcher starts before the mux connects so it sees a
		// disconnected mux and refreshes exactly once via the first open.
		const lastStart = Math.max(
			vi.mocked(serverEventsMock.start).mock.invocationCallOrder[0],
			vi.mocked(nowPlayingStore.start).mock.invocationCallOrder[0]
		);
		expect(lastStart).toBeLessThan(muxMock.connect.mock.invocationCallOrder[0]);

		// Another name, picture or role is the same person: nothing starts over, and a role counts.
		authStore.setUser({ ...testUser('admin'), display_name: 'Renamed' });
		await tick();
		expect(authStore.user?.display_name).toBe('Renamed');
		for (const start of [serverEventsMock.start, nowPlayingStore.start, muxMock.connect]) {
			expect(start).toHaveBeenCalledOnce();
		}
		expect(syncStatusMock.connect).toHaveBeenCalledOnce();
		expect(serverEventsMock.start.mock.calls[0]).toEqual([
			{ userId: testUser().id, isAdmin: true }
		]);

		// The first press lets every deck play before what was pressed claims one.
		const play = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue();
		onTestFinished(() => play.mockRestore());
		const unlocked: number[] = [];
		const onPress = () => unlocked.push(play.mock.calls.length);
		document.body.addEventListener('click', onPress, { once: true });
		await page.getByTestId('page-content').click();
		expect(unlocked).toEqual([2]);
	});

	it('starts session services after a warm in-app login without a remount', async () => {
		await renderLayout();
		await vi.waitFor(() => expect(syncStatusMock.disconnect).toHaveBeenCalled());
		expect(nowPlayingStore.start).not.toHaveBeenCalled();

		authStore.setUser(testUser());
		await vi.waitFor(() => expect(nowPlayingStore.start).toHaveBeenCalled());
	});

	it('stops session services on logout', async () => {
		authStore.setUser(testUser());
		await renderLayout();
		await vi.waitFor(() => expect(nowPlayingStore.start).toHaveBeenCalled());

		authStore.clear();
		await vi.waitFor(() => expect(nowPlayingStore.stop).toHaveBeenCalled());
		expect(nowPlayingReporter.stop).toHaveBeenCalled();
		expect(serverEventsMock.stop).toHaveBeenCalled();
		expect(muxMock.disconnect).toHaveBeenCalled();
	});

	it('clears a pending discography selection when the account changes', async () => {
		authStore.setUser(testUser());
		await renderLayout();
		await vi.waitFor(() => expect(nowPlayingStore.start).toHaveBeenCalled());
		discographyDownloadStore.show('Private Artist', 'artist-a', [
			{ id: 'release-a', title: 'Private Release', requested: true }
		]);
		expect(discographyDownloadStore.open).toBe(true);

		authStore.setUser({ ...testUser(), id: 'user-2', username: 'other-user' });

		await vi.waitFor(() => expect(discographyDownloadStore.open).toBe(false));
		expect(discographyDownloadStore.artistId).toBe('');
		expect(discographyDownloadStore.releases).toEqual([]);
	});

	it('drops batch progress and a deferred discography completion after account switch', async () => {
		let resolveRequest!: (result: {
			success: boolean;
			requested: number;
			skipped: number;
			overflow: number;
		}) => void;
		batchRequestMock.mockReturnValueOnce(
			new Promise((resolve) => {
				resolveRequest = resolve;
			})
		);
		authStore.setUser(testUser());
		await renderLayout();
		await vi.waitFor(() => expect(nowPlayingStore.start).toHaveBeenCalled());
		batchDownloadStore.addJob('Private Artist', 'artist-a', ['release-a']);
		discographyDownloadStore.show('Private Artist', 'artist-a', [
			{ id: 'release-a', title: 'Private Release', type: 'Album' }
		]);
		const submit = page.getByRole('button', { name: 'Download 1 Album' });
		await expect.element(submit).toBeEnabled();
		await submit.click();
		await vi.waitFor(() => expect(batchRequestMock).toHaveBeenCalledOnce());

		authStore.setUser({ ...testUser(), id: 'user-2', username: 'other-user' });
		resolveRequest({ success: true, requested: 1, skipped: 0, overflow: 0 });

		await vi.waitFor(() => expect(batchDownloadStore.jobs).toEqual([]));
		expect(discographyDownloadStore.open).toBe(false);
		expect(discographyDownloadStore.releases).toEqual([]);
	});
});
