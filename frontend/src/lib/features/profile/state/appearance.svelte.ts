// The signed-in person's appearance, from their account: the theme, the
// site's CSS and their own, and the one-time move of what this browser kept
// before both lived on the account.
import { sha256 } from '@noble/hashes/sha2.js';
import { bytesToHex } from '@noble/hashes/utils.js';
import { untrack } from 'svelte';
import { ApiError } from '$lib/api/errors';
import {
	createImportAppearanceMutation,
	createSaveAppearanceMutation,
	getMyAppearanceQuery,
	takeFetchedAppearance,
	type AppearanceImported,
	type AppearanceUpdate,
	type MyAppearance,
	type ThemeChoice
} from '$lib/features/profile/queries/appearance.svelte';
import type { TrackPopularityFlames } from '$lib/media/trackPopularity';
import { AppearanceQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { customCssStore } from '$lib/stores/customCss.svelte';
import { setSidebarOwner, sidebarOwner, sidebarStore } from '$lib/stores/sidebar.svelte';
import { setThemeOwner, THEME_STORAGE_KEY, themeOwner, themeStore } from '$lib/stores/theme.svelte';
import { toastStore } from '$lib/stores/toast';

// The key the browser-only version kept a person's CSS under, read once to
// move it to their account.
const OLD_KEY_PREFIX = 'droppedneedle_custom_css:';
const THEMES: readonly ThemeChoice[] = ['system', 'light', 'dark', 'midnight'];
// The owner tag is SHA-256 of this prefix and the account id, so the id itself
// is never kept in the browser.
const OWNER_TAG_PREFIX = 'droppedneedle theme owner:';

function readOldCss(userId: string): string {
	try {
		return localStorage.getItem(`${OLD_KEY_PREFIX}${userId}`) ?? '';
	} catch {
		return '';
	}
}

function removeOldCss(userId: string): void {
	try {
		localStorage.removeItem(`${OLD_KEY_PREFIX}${userId}`);
	} catch {
		// Storage refused: the account holds the sheet, so a leftover copy is harmless.
	}
}

function readLocalTheme(): ThemeChoice | null {
	try {
		const raw = localStorage.getItem(THEME_STORAGE_KEY);
		return THEMES.find((theme) => theme === raw) ?? null;
	} catch {
		return null;
	}
}

function ownerTag(userId: string): string {
	return bytesToHex(sha256(new TextEncoder().encode(OWNER_TAG_PREFIX + userId)));
}

// Whether this browser's theme copy belongs to the account with this tag, or
// no account has claimed it yet.
function ownsBrowserTheme(tag: string): boolean {
	const owner = themeOwner();
	return owner === null || owner === tag;
}

// Whether this browser's sidebar copy belongs to the account with this tag.
function ownsBrowserSidebar(tag: string): boolean {
	return sidebarOwner() === tag;
}

// Whether images may load straight from their outside host: the site's
// choice, which every person's appearance carries. Null while the signed-in
// account has not answered, so an image with an outside address waits rather
// than reach that host first. Signed out, or when the account can't be read,
// images go through this server.
let directRemote = $state<boolean | null>(false);

/** The site's direct remote images choice, read by every image without per-image observers. */
export const directRemoteImages = {
	get current() {
		return directRemote;
	}
};

function isRefusal(error: unknown): boolean {
	return error instanceof ApiError && (error.status === 400 || error.status === 403);
}

/** Claim this browser's theme copy for the signed-in person. */
function claimThemeCopy(): void {
	const userId = authStore.user?.id;
	if (userId) setThemeOwner(ownerTag(userId));
}

/** Claim this browser's sidebar copy for the signed-in person. */
function claimSidebarCopy(): void {
	const userId = authStore.user?.id;
	if (userId) setSidebarOwner(ownerTag(userId));
}

// A quick appearance save with no answer by then fails, so the saves behind it go on.
const QUICK_SAVE_TIMEOUT_MS = 15_000;

type AppearanceSend = (update: AppearanceUpdate) => Promise<unknown>;

interface QuickUpdate {
	theme?: ThemeChoice;
	sidebar_expanded?: boolean;
	track_popularity_flames?: TrackPopularityFlames;
}

/** Quick appearance changes to store on the account, and the account they were made for. */
interface PendingSave {
	update: QuickUpdate;
	userId: string | undefined;
	send: AppearanceSend;
}

// Quick appearance saves (theme and sidebar) reach the account one at a time,
// in order. `sending` is the save on its way; `waiting` merges the newest
// choices made since, so concurrent theme + sidebar clicks never race or
// overwrite each other in the persisted query cache.
let sending: PendingSave | null = null;
let waiting: PendingSave | null = null;

/** Whether a theme choice of this account is on its way or waiting. */
function themeSavePending(userId: string): boolean {
	return (
		(sending?.userId === userId && sending.update.theme !== undefined) ||
		(waiting?.userId === userId && waiting.update.theme !== undefined)
	);
}

/** Whether a sidebar toggle of this account is on its way or waiting. */
function sidebarSavePending(userId: string): boolean {
	return (
		(sending?.userId === userId && sending.update.sidebar_expanded !== undefined) ||
		(waiting?.userId === userId && waiting.update.sidebar_expanded !== undefined)
	);
}

/** Drop fields already stored by `sent` so matching choices are not sent twice. */
function dropAlreadyStored(sent: PendingSave): void {
	if (!waiting || waiting.userId !== sent.userId) return;
	const next: QuickUpdate = { ...waiting.update };
	if (sent.update.theme !== undefined && next.theme === sent.update.theme) {
		delete next.theme;
	}
	if (
		sent.update.sidebar_expanded !== undefined &&
		next.sidebar_expanded === sent.update.sidebar_expanded
	) {
		delete next.sidebar_expanded;
	}
	if (
		sent.update.track_popularity_flames !== undefined &&
		next.track_popularity_flames === sent.update.track_popularity_flames
	) {
		delete next.track_popularity_flames;
	}
	if (Object.keys(next).length === 0) {
		waiting = null;
	} else {
		waiting = { ...waiting, update: next };
	}
}

// The account whose newest album flames choice failed to save, if any; the
// choice shows its own line for it instead of a toast. Keyed by account, so
// it never shows for the next one to sign in.
let flamesFailedFor = $state<string | null>(null);

/** Whether the signed-in account's newest album flames choice failed to save. */
export function flamesSaveFailed(): boolean {
	return flamesFailedFor !== null && flamesFailedFor === authStore.user?.id;
}

function saveFailureMessage(update: QuickUpdate): string | null {
	const others = update.theme !== undefined || update.sidebar_expanded !== undefined;
	if (!others) return null;
	if (update.theme !== undefined && update.sidebar_expanded !== undefined) {
		return 'Appearance not saved to your account.';
	}
	if (update.sidebar_expanded !== undefined) {
		return 'Sidebar state not saved to your account.';
	}
	return 'Theme not saved to your account.';
}

async function sendWaiting(): Promise<void> {
	while (waiting) {
		const save = waiting;
		waiting = null;
		// A choice made for a different account, or for nobody, is dropped.
		if (save.userId !== authStore.user?.id) continue;
		sending = save;
		let stored = false;
		try {
			await save.send(save.update);
			stored = true;
		} catch (error) {
			const message = saveFailureMessage(save.update);
			if (message) toastStore.fromError(error, message);
		}
		if (save.update.track_popularity_flames !== undefined) {
			flamesFailedFor = stored ? null : (save.userId ?? null);
		}
		sending = null;
		// The account holds these choices already, so copies waiting behind them are dropped.
		if (stored) dropAlreadyStored(save);
	}
}

function enqueueQuickSave(update: QuickUpdate, send: AppearanceSend): void {
	const userId = authStore.user?.id;
	if (waiting && waiting.userId === userId) {
		waiting = {
			update: { ...waiting.update, ...update },
			userId,
			send
		};
	} else {
		waiting = { update, userId, send };
	}
	if (!sending) void sendWaiting();
}

/**
 * The theme saver for the component being set up. `saveTheme(next)` shows
 * `next` at once, claims this browser's copy and saves `next` to the account,
 * after any save made before it. A failed save shows an error and keeps
 * `next` on screen.
 */
export function createThemeSaver(): (next: ThemeChoice) => void {
	const save = createSaveAppearanceMutation(QUICK_SAVE_TIMEOUT_MS);
	return (next) => {
		themeStore.set(next);
		claimThemeCopy();
		enqueueQuickSave({ theme: next }, (update) => save.mutateAsync(update));
	};
}

/**
 * The desktop sidebar saver for the component being set up. `saveSidebar(expanded)`
 * updates the sidebar at once, claims this browser's copy and saves `expanded`
 * to the account through the shared quick-save queue.
 */
export function createSidebarSaver(): (expanded: boolean) => void {
	const save = createSaveAppearanceMutation(QUICK_SAVE_TIMEOUT_MS);
	return (expanded) => {
		sidebarStore.set(expanded);
		claimSidebarCopy();
		enqueueQuickSave({ sidebar_expanded: expanded }, (update) => save.mutateAsync(update));
	};
}

/**
 * The album flames saver for the component being set up. `saveFlames(next)`
 * saves `next` to the account through the shared quick-save queue; a failed
 * save shows in `flamesSaveFailed`.
 */
export function createFlamesSaver(): (next: TrackPopularityFlames) => void {
	const save = createSaveAppearanceMutation(QUICK_SAVE_TIMEOUT_MS);
	return (next) => {
		enqueueQuickSave({ track_popularity_flames: next }, (update) => save.mutateAsync(update));
	};
}

// The account's own theme wins. Otherwise an unclaimed copy becomes this
// account's, and another account's copy is replaced by the default, claimed
// for this account. Nothing is saved for either. An account answer does not
// touch the screen while this person's theme save is pending: that save decides it.
function applyTheme(theme: ThemeChoice | null, tag: string, userId: string): void {
	if (themeSavePending(userId)) return;
	if (theme) {
		themeStore.set(theme);
		setThemeOwner(tag);
	} else if (!ownsBrowserTheme(tag)) {
		themeStore.set('dark');
		setThemeOwner(tag);
	} else if (readLocalTheme()) {
		setThemeOwner(tag);
	}
}

// The account's sidebar state wins once answered, unless a toggle by this
// account is still pending.
function applySidebar(expanded: boolean, tag: string, userId: string): void {
	if (sidebarSavePending(userId)) return;
	sidebarStore.set(expanded);
	setSidebarOwner(tag);
}

/**
 * The account and this browser's theme follow the signed-in user, and the
 * site's and their own CSS apply. The first answer after mount moves what this
 * browser kept up to the account, once: the theme when the account has no row
 * yet, and the sheet unless the account has one of its own. Call once from the
 * signed-in shell's script.
 */
export function applyAppearance(): void {
	const query = getMyAppearanceQuery();
	const importer = createImportAppearanceMutation();
	const sheetSaver = createSaveAppearanceMutation();
	const mountedAt = Date.now();
	directRemote = null;
	$effect(() => () => {
		directRemote = false;
	});
	// The users this page already tried to move, so a refusal is not retried on every answer.
	const moveTried: string[] = [];

	/** Puts the browser's sheet on the account by PUT. Its copy goes once the account holds it. */
	async function saveSheet(userId: string, text: string): Promise<void> {
		try {
			const saved = await sheetSaver.mutateAsync({ custom_css: { text } });
			if (saved.custom_css.text.trim()) removeOldCss(userId);
		} catch {
			// A refused or failed save keeps the browser's copy for the next load.
		}
	}

	/**
	 * Moves what this browser kept up to the account. The theme goes only into an
	 * account with no row yet. While there is no row, the sheet goes in with the
	 * import; once there is one, it goes by PUT. A copy is removed only after the
	 * account answers holding its sheet, and a sheet the account has of its own wins.
	 */
	async function moveFromBrowser(
		userId: string,
		answer: MyAppearance,
		browserTheme: ThemeChoice | null
	): Promise<void> {
		const theme = answer.stored ? null : browserTheme;
		const text = readOldCss(userId);
		const sheet = text.trim() ? text : null;
		// The account's own sheet wins: the copy goes, and nothing is uploaded.
		if (sheet && answer.custom_css.text.trim()) {
			removeOldCss(userId);
			return;
		}
		if (!answer.stored) {
			if (!theme && !sheet) return;
			const update: AppearanceUpdate = {};
			if (theme) update.theme = theme;
			if (sheet) update.custom_css = { text };
			let imported: AppearanceImported;
			try {
				imported = await importer.mutateAsync(update);
			} catch (error) {
				// A refused sheet stays in this browser; the theme still moves on its own.
				if (isRefusal(error) && theme && sheet) {
					await importer.mutateAsync({ theme }).catch(() => undefined);
				}
				return;
			}
			if (!sheet) return;
			if (imported.custom_css.text.trim()) {
				removeOldCss(userId);
				return;
			}
			// Written but still blank: keep the copy. Otherwise the account has a row
			// with no sheet, and the sheet goes by PUT.
			if (imported.imported) return;
		}
		if (sheet) await saveSheet(userId, text);
	}

	$effect(() => {
		const userId = authStore.user?.id;
		if (!userId) return;
		// A real change of user takes the last one's sheets off.
		return () => customCssStore.hide();
	});

	// Once the user is known, another account's copy is not shown as theirs,
	// before the account has answered.
	$effect(() => {
		const userId = authStore.user?.id;
		if (!userId) return;
		untrack(() => {
			const tag = ownerTag(userId);
			if (!ownsBrowserTheme(tag)) themeStore.show('dark');
			if (!ownsBrowserSidebar(tag)) sidebarStore.show(false);
		});
	});

	$effect(() => {
		const userId = authStore.user?.id;
		// Read for their changes only: the answer is read below by the user's
		// own key, so a moment where the query still holds the last user's
		// answer never applies it.
		void query.data;
		void query.dataUpdatedAt;
		const failed = query.isError;
		if (!userId) return;
		untrack(() => {
			const appearance = queryClient.getQueryData<MyAppearance>(
				AppearanceQueryKeyFactory.mine(userId)
			);
			// a copy saved in the browser before the choice existed waits for the account
			directRemote = appearance?.site.direct_remote_images ?? (failed ? false : null);
			if (!appearance) return;
			customCssStore.showFor(userId, appearance);
			const tag = ownerTag(userId);
			// Read before the theme is applied, since applying replaces another
			// account's copy. That copy is never moved to this account.
			const browserTheme = ownsBrowserTheme(tag) ? readLocalTheme() : null;
			applyTheme(appearance.theme ?? null, tag, userId);
			applySidebar(Boolean(appearance.sidebar_expanded), tag, userId);
			const fetched = takeFetchedAppearance();
			if (
				fetched &&
				fetched.userId === userId &&
				fetched.fetchedAt >= mountedAt &&
				!moveTried.includes(userId)
			) {
				moveTried.push(userId);
				void moveFromBrowser(userId, fetched.answer, browserTheme);
			}
		});
	});
}
