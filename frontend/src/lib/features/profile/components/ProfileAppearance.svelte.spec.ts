// The custom CSS editor: a save applies the sheet and Undo puts the last one
// back; a refused part is marked on its own line and cannot be saved; a
// saved version comes back into the editor without being saved again.
import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import type { components } from '$lib/api/v3/openapi';
import { AppearanceQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { MAX_CUSTOM_CSS } from '$lib/stores/customCss.svelte';
import { apiError, fakeApi, type FakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import ProfileAppearanceTestHarness from './ProfileAppearanceTestHarness.svelte';

type MyAppearance = components['schemas']['MyAppearance'];
type AppearanceUpdate = components['schemas']['AppearanceUpdate'];
type CssSave = components['schemas']['CssSave'];
type CssTheme = components['schemas']['CssTheme'];
type CssThemeCreate = components['schemas']['CssThemeCreate'];
type CssThemeUpdate = components['schemas']['CssThemeUpdate'];
type SharedCssThemeSummary = components['schemas']['SharedCssThemeSummary'];

/** A shared theme as the fake server holds it: the summary fields plus the sheet Apply and Fork read. */
interface SharedThemeFixture {
	id: string;
	name: string;
	css: string;
	revision: number;
	content_hash: string;
	created_at: number;
	updated_at: number;
	owner_display_name: string;
}
type CssThemeFork = components['schemas']['CssThemeFork'];

let stored: MyAppearance;
let saves: CssSave[];
let themes: CssTheme[];
let shared: SharedThemeFixture[];
let themeSeq: number;
let api: FakeApi;

function themeSummary(theme: CssTheme): components['schemas']['CssThemeSummary'] {
	return {
		id: theme.id,
		name: theme.name,
		revision: theme.revision,
		updated_at: theme.updated_at,
		length: theme.css.length,
		visibility: theme.visibility,
		disabled: theme.disabled
	};
}

function sharedSummary(theme: SharedThemeFixture): SharedCssThemeSummary {
	return {
		id: theme.id,
		name: theme.name,
		owner_display_name: theme.owner_display_name,
		revision: theme.revision,
		updated_at: theme.updated_at,
		length: theme.css.length
	};
}

function themeNotFound() {
	return apiError(404, 'CSS_THEME_NOT_FOUND', 'No CSS theme with that id.');
}

function token(name: string): string {
	return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

function editor() {
	return page.getByRole('textbox', { name: 'CSS rules' });
}

/** The text of each line the editor marks as refused. */
function markedLines(): string[] {
	const root = document.querySelector('.code-host')?.shadowRoot;
	return [...(root?.querySelectorAll('.cm-line') ?? [])]
		.filter((line) => line.querySelector('.cm-lintRange-error'))
		.map((line) => line.textContent ?? '');
}

beforeEach(async () => {
	localStorage.clear();
	stored = {
		theme: 'dark',
		track_popularity_flames: 'all',
		custom_css: { text: '', enabled: true, saved_at: null },
		sidebar_expanded: false,
		site: { css: '', allow_user_css: true, direct_remote_images: true },
		stored: true
	};
	saves = [{ id: 1, css: ':root { --dn-spec-old: 3px; }', saved_at: Date.now() - 60_000 }];
	themes = [];
	shared = [];
	themeSeq = 0;
	api = fakeApi({
		'GET /api/v3/me/appearance': () => stored,
		'PUT /api/v3/me/appearance': ({ body }) => {
			const update = body as AppearanceUpdate;
			stored = {
				...stored,
				track_popularity_flames: update.track_popularity_flames ?? stored.track_popularity_flames,
				custom_css: {
					...stored.custom_css,
					text: update.custom_css?.text ?? stored.custom_css.text,
					enabled: update.custom_css?.enabled ?? stored.custom_css.enabled,
					saved_at: Date.now()
				}
			};
			return stored;
		},
		'GET /api/v3/me/appearance/css-saves': () => saves,
		'GET /api/v3/me/appearance/css-themes': () => themes.map(themeSummary),
		'GET /api/v3/me/appearance/css-themes/{theme_id}': ({ params }) =>
			themes.find((theme) => theme.id === params.theme_id) ?? themeNotFound(),
		'POST /api/v3/me/appearance/css-themes': ({ body }) => {
			const create = body as CssThemeCreate;
			if (create.css.includes('url(')) {
				return apiError(400, 'CUSTOM_CSS_REFUSED', 'This CSS uses something that is not allowed.', {
					problems: [{ what: 'function:url', line: 1 }]
				});
			}
			const name = create.name.trim();
			if (themes.some((candidate) => candidate.name.toLowerCase() === name.toLowerCase())) {
				return apiError(409, 'CSS_THEME_NAME_TAKEN', 'You already have a theme with that name.');
			}
			const theme: CssTheme = {
				id: `theme-${++themeSeq}`,
				name,
				css: create.css,
				revision: 1,
				content_hash: 'fake-hash',
				created_at: Date.now(),
				updated_at: Date.now(),
				visibility: 'private',
				disabled: false
			};
			themes = [...themes, theme];
			return theme;
		},
		'PUT /api/v3/me/appearance/css-themes/{theme_id}': ({ params, body }) => {
			const update = body as CssThemeUpdate;
			const theme = themes.find((candidate) => candidate.id === params.theme_id);
			if (!theme) return themeNotFound();
			if (update.visibility === 'shared' && theme.disabled) {
				return apiError(
					409,
					'CSS_THEME_DISABLED',
					'An admin has disabled this theme, so it cannot be shared again.'
				);
			}
			const next: CssTheme = {
				...theme,
				name: update.name?.trim() ?? theme.name,
				css: update.css ?? theme.css,
				visibility: update.visibility ?? theme.visibility,
				revision:
					update.css !== undefined && update.css !== theme.css
						? theme.revision + 1
						: theme.revision,
				updated_at: Date.now()
			};
			themes = themes.map((candidate) => (candidate.id === theme.id ? next : candidate));
			return next;
		},
		'DELETE /api/v3/me/appearance/css-themes/{theme_id}': ({ params }) => {
			if (!themes.some((theme) => theme.id === params.theme_id)) return themeNotFound();
			themes = themes.filter((theme) => theme.id !== params.theme_id);
			return { success: true };
		},
		'POST /api/v3/me/appearance/css-themes/{theme_id}/apply': ({ params }) => {
			const theme = themes.find((candidate) => candidate.id === params.theme_id);
			if (!theme) return themeNotFound();
			stored = {
				...stored,
				stored: true,
				custom_css: { text: theme.css, enabled: true, saved_at: Date.now() }
			};
			return stored;
		},
		'GET /api/v3/me/appearance/shared-css-themes': () => shared.map(sharedSummary),
		'POST /api/v3/me/appearance/shared-css-themes/{theme_id}/apply': ({ params }) => {
			const theme = shared.find((candidate) => candidate.id === params.theme_id);
			if (!theme) return themeNotFound();
			if (!stored.site.allow_user_css) {
				return apiError(403, 'CUSTOM_CSS_TURNED_OFF', 'Custom CSS is turned off.');
			}
			stored = {
				...stored,
				stored: true,
				custom_css: { text: theme.css, enabled: true, saved_at: Date.now() }
			};
			return stored;
		},
		'POST /api/v3/me/appearance/shared-css-themes/{theme_id}/fork': ({ params, body }) => {
			const theme = shared.find((candidate) => candidate.id === params.theme_id);
			if (!theme) return themeNotFound();
			const fork = body as CssThemeFork;
			const name = (fork.name ?? theme.name).trim();
			if (themes.some((candidate) => candidate.name.toLowerCase() === name.toLowerCase())) {
				return apiError(409, 'CSS_THEME_NAME_TAKEN', 'You already have a theme with that name.');
			}
			if (!stored.site.allow_user_css) {
				return apiError(403, 'CUSTOM_CSS_TURNED_OFF', 'Custom CSS is turned off.');
			}
			const forked: CssTheme = {
				id: `theme-${++themeSeq}`,
				name,
				css: theme.css,
				revision: 1,
				content_hash: theme.content_hash,
				created_at: Date.now(),
				updated_at: Date.now(),
				visibility: 'private',
				disabled: false
			};
			themes = [...themes, forked];
			return forked;
		}
	});
	authStore.setUser({
		id: 'user-css',
		display_name: 'user-css',
		role: 'user',
		email: null,
		avatar_url: null,
		username: null,
		username_display: null,
		providers: []
	});
	flushSync();
	await renderWithQuery(ProfileAppearanceTestHarness, {}, { client: queryClient });
	await expect.element(editor()).toBeVisible();
});

afterEach(async () => {
	await clearUserSessionState();
	flushSync();
});

describe('custom CSS editor', () => {
	it('applies a saved sheet and Undo puts the previous one back', async () => {
		await editor().fill(':root { --dn-spec-e: 2px; }');
		await expect.element(page.getByText('Previewing unsaved changes.')).toBeVisible();
		expect(token('--dn-spec-e')).toBe('2px');

		await page.getByRole('button', { name: 'Save', exact: true }).click();
		await expect.element(page.getByText('CSS saved.')).toBeVisible();
		expect(api.calls('PUT /api/v3/me/appearance').map((call) => call.body)).toEqual([
			{ custom_css: { text: ':root { --dn-spec-e: 2px; }' } }
		]);
		await expect.poll(() => token('--dn-spec-e')).toBe('2px');

		await page.getByRole('button', { name: 'Undo' }).click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
			.toEqual({ custom_css: { text: '' } });
		await expect.poll(() => token('--dn-spec-e')).toBe('');
		await expect.element(page.getByText(`0 / ${MAX_CUSTOM_CSS.toLocaleString()}`)).toBeVisible();
	});

	it('marks a refused part on its own line and does not save or apply it', async () => {
		await editor().fill(':root { --dn-spec-r: 1px; }\nb { background: url(x.png); }');
		await expect.element(page.getByText('Not allowed: url().')).toBeVisible();
		await expect.poll(markedLines).toEqual(['b { background: url(x.png); }']);
		await expect.element(page.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
		expect(token('--dn-spec-r')).toBe('');
		expect(api.calls('PUT /api/v3/me/appearance')).toEqual([]);
	});

	it('restores a saved version into the editor without saving it', async () => {
		await page.getByRole('tab', { name: 'History' }).click();
		await page.getByRole('button', { name: /^Restore the save from/ }).click();

		await expect.element(editor()).toHaveTextContent(':root { --dn-spec-old: 3px; }');
		await expect.poll(() => token('--dn-spec-old')).toBe('3px');
		expect(api.calls('PUT /api/v3/me/appearance')).toEqual([]);
	});
});

it('saves the album flames choice on pick and says what it shows', async () => {
	const choice = page.getByRole('radiogroup', { name: 'Popular tracks' });
	await expect.element(choice.getByRole('radio', { name: 'All flames' })).toBeChecked();
	await expect
		.element(page.getByText('Widely played: far above the rest of its album'))
		.toBeVisible();

	await choice.getByText('Off').click();
	await expect
		.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
		.toEqual({ track_popularity_flames: 'off' });
	await expect.element(page.getByText('No flames on album pages.')).toBeVisible();
	await expect.element(page.getByText('Not saved to your account.')).not.toBeInTheDocument();
});

async function saveCss(text: string): Promise<void> {
	await editor().fill(text);
	await page.getByRole('button', { name: 'Save', exact: true }).click();
	await expect.element(page.getByText('CSS saved.')).toBeVisible();
}

describe('CSS themes', () => {
	it('saves a draft via Enter, confirms discarding unsaved edits on Apply, and Undo restores CSS and enabled state', async () => {
		const saveAsTheme = page.getByRole('button', { name: 'Save as theme' });
		await expect.element(saveAsTheme).toBeDisabled();

		// Turn Use my CSS off and save an initial sheet so Undo verifies both text and enabled.
		stored = {
			...stored,
			custom_css: { text: ':root { --dn-theme-old: 9px; }', enabled: false, saved_at: Date.now() }
		};
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.mine('user-css')
		});
		await expect.element(page.getByRole('checkbox', { name: 'Use my CSS' })).not.toBeChecked();

		await editor().fill(':root { --dn-theme-a: 1px; }');
		await saveAsTheme.click();
		const createDialog = page.getByRole('dialog', { name: 'Save CSS theme' });
		const nameInput = createDialog.getByRole('textbox', { name: 'Theme name' });
		await nameInput.fill('Alpha');
		await userEvent.keyboard('{Enter}');

		const themeList = page.getByRole('list', { name: 'Saved CSS themes' });
		await expect
			.element(page.getByRole('tab', { name: /^Themes\b/ }))
			.toHaveAttribute('aria-selected', 'true');
		await expect.element(themeList.getByText('Alpha', { exact: true })).toBeVisible();
		expect(api.calls('POST /api/v3/me/appearance/css-themes').map((call) => call.body)).toEqual([
			{ name: 'Alpha', css: ':root { --dn-theme-a: 1px; }' }
		]);

		// Submitting a duplicate name shows an error; Cancel and reopening clears input and error.
		await saveAsTheme.click();
		await nameInput.fill('Alpha');
		await userEvent.keyboard('{Enter}');
		await expect
			.element(createDialog.getByText('You already have a theme with that name.'))
			.toBeVisible();
		await createDialog.getByRole('button', { name: 'Cancel' }).click();
		await saveAsTheme.click();
		await expect.element(nameInput).toHaveValue('');
		await expect
			.element(createDialog.getByText('You already have a theme with that name.'))
			.not.toBeInTheDocument();
		await createDialog.getByRole('button', { name: 'Cancel' }).click();

		// Keep unsaved edits in the editor so Apply asks before replacing them.
		await editor().fill(':root { --dn-theme-draft: 5px; }');
		await page.getByRole('button', { name: 'Apply Alpha' }).click();
		const discardDialog = page.getByRole('dialog', { name: 'Discard unsaved CSS?' });
		await expect.element(discardDialog).toBeVisible();
		expect(api.calls('POST /api/v3/me/appearance/css-themes/{theme_id}/apply')).toEqual([]);

		await discardDialog.getByRole('button', { name: 'Discard and apply' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/appearance/css-themes/{theme_id}/apply').length)
			.toBe(1);
		await expect.element(page.getByText('Applied "Alpha".')).toBeVisible();
		await expect.element(editor()).toHaveTextContent(':root { --dn-theme-a: 1px; }');
		await expect.poll(() => token('--dn-theme-a')).toBe('1px');
		await expect.element(page.getByRole('checkbox', { name: 'Use my CSS' })).toBeChecked();

		await page.getByRole('button', { name: 'Undo' }).click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
			.toEqual({ custom_css: { text: ':root { --dn-theme-old: 9px; }', enabled: false } });
		await expect.poll(() => token('--dn-theme-a')).toBe('');
		await expect.element(page.getByRole('checkbox', { name: 'Use my CSS' })).not.toBeChecked();
	});

	it('updates, renames via Enter, enforces allow_user_css off, and deletes while keeping active CSS', async () => {
		await saveCss(':root { --dn-theme-a: 1px; }');
		await page.getByRole('button', { name: 'Save as theme' }).click();
		const createDialog = page.getByRole('dialog', { name: 'Save CSS theme' });
		const createInput = createDialog.getByRole('textbox', { name: 'Theme name' });
		await createInput.fill('Alpha');
		await userEvent.keyboard('{Enter}');
		const themeList = page.getByRole('list', { name: 'Saved CSS themes' });
		await expect.element(themeList.getByText('Alpha', { exact: true })).toBeVisible();

		await editor().fill(':root { --dn-theme-b: 2px; }');
		await page.getByLabelText('Actions for Alpha').click();
		await page.getByRole('menuitem', { name: 'Update with current CSS' }).click();
		const updateDialog = page.getByRole('dialog', { name: 'Update CSS theme?' });
		await updateDialog.getByRole('button', { name: 'Update theme' }).click();
		await expect.element(page.getByText('Updated "Alpha".')).toBeVisible();

		await page.getByLabelText('Actions for Alpha').click();
		await page.getByRole('menuitem', { name: 'Rename' }).click();
		const renameDialog = page.getByRole('dialog', { name: 'Rename CSS theme' });
		const renameInput = renameDialog.getByRole('textbox', { name: 'Theme name' });
		await renameInput.fill('Beta');
		await userEvent.keyboard('{Enter}');
		await expect.element(themeList.getByText('Beta', { exact: true })).toBeVisible();
		await expect.element(themeList.getByText('Alpha', { exact: true })).not.toBeInTheDocument();

		expect(
			api.calls('PUT /api/v3/me/appearance/css-themes/{theme_id}').map((call) => call.body)
		).toEqual([{ css: ':root { --dn-theme-b: 2px; }' }, { name: 'Beta' }]);

		// When user CSS is turned off, Save/Apply/Update disable while Rename/Delete stay usable.
		stored = {
			...stored,
			site: { css: '', allow_user_css: false, direct_remote_images: true }
		};
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.mine('user-css')
		});
		await expect.element(page.getByRole('button', { name: 'Save as theme' })).toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Apply Beta' })).toBeDisabled();
		await page.getByLabelText('Actions for Beta').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Update with current CSS' }))
			.toBeDisabled();
		await expect.element(page.getByRole('menuitem', { name: 'Rename' })).toBeEnabled();
		await page.getByRole('menuitem', { name: 'Delete' }).click();

		const deleteDialog = page.getByRole('dialog', { name: 'Delete CSS theme?' });
		await expect
			.element(
				deleteDialog.getByText('Delete "Beta"? Your current CSS and save history will not change.')
			)
			.toBeVisible();
		await deleteDialog.getByRole('button', { name: 'Delete', exact: true }).click();
		await expect.element(page.getByText('No themes saved yet.')).toBeVisible();
		expect(api.calls('DELETE /api/v3/me/appearance/css-themes/{theme_id}')).toHaveLength(1);
		expect(stored.custom_css.text).toBe(':root { --dn-theme-a: 1px; }');
	});

	it('shares and unshares a theme from its menu, marking Shared and Disabled', async () => {
		themes = [
			{
				id: 'theme-own',
				name: 'Alpha',
				css: ':root { --dn-theme-a: 1px; }',
				revision: 1,
				content_hash: 'fake-hash',
				created_at: Date.now() - 60_000,
				updated_at: Date.now() - 60_000,
				visibility: 'private',
				disabled: false
			}
		];
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.cssThemes('user-css')
		});
		await page.getByRole('tab', { name: /^Themes\b/ }).click();
		const themeList = page.getByRole('list', { name: 'Saved CSS themes' });
		await expect.element(themeList.getByText('Alpha', { exact: true })).toBeVisible();

		await page.getByLabelText('Actions for Alpha').click();
		await page.getByRole('menuitem', { name: 'Share' }).click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance/css-themes/{theme_id}').at(-1)?.body)
			.toEqual({ visibility: 'shared' });
		await expect.element(themeList.getByText('Shared', { exact: true })).toBeVisible();

		await page.getByLabelText('Actions for Alpha').click();
		await page.getByRole('menuitem', { name: 'Unshare' }).click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance/css-themes/{theme_id}').at(-1)?.body)
			.toEqual({ visibility: 'private' });
		await expect.element(themeList.getByText('Shared', { exact: true })).not.toBeInTheDocument();

		// An admin-disabled theme still unshares and renames, but its Share
		// item is off while it is private.
		themes = themes.map((theme) => ({ ...theme, visibility: 'shared' as const, disabled: true }));
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.cssThemes('user-css')
		});
		await expect.element(themeList.getByText('Disabled', { exact: true })).toBeVisible();
		await page.getByLabelText('Actions for Alpha').click();
		await expect.element(page.getByRole('menuitem', { name: 'Unshare' })).toBeEnabled();
		await page.getByRole('menuitem', { name: 'Unshare' }).click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance/css-themes/{theme_id}').at(-1)?.body)
			.toEqual({ visibility: 'private' });
		await page.getByLabelText('Actions for Alpha').click();
		await expect.element(page.getByRole('menuitem', { name: 'Share' })).toBeDisabled();
	});

	it('applies a shared theme after confirming unsaved edits, and forks it under a chosen name', async () => {
		shared = [
			{
				id: 'shared-1',
				name: 'House Panels',
				css: ':root { --dn-shared: 4px; }',
				revision: 3,
				content_hash: 'shared-hash',
				created_at: Date.now() - 120_000,
				updated_at: Date.now() - 60_000,
				owner_display_name: 'ada'
			}
		];
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.sharedCssThemes('user-css')
		});
		await page.getByRole('tab', { name: /^Themes\b/ }).click();
		const sharedList = page.getByRole('list', { name: 'Shared CSS themes' });
		await expect.element(sharedList.getByText('House Panels', { exact: true })).toBeVisible();
		await expect.element(sharedList.getByText(/ada/)).toBeVisible();

		await editor().fill(':root { --dn-draft: 9px; }');
		await page.getByRole('button', { name: 'Apply shared House Panels' }).click();
		const discardDialog = page.getByRole('dialog', { name: 'Discard unsaved CSS?' });
		await expect
			.element(
				discardDialog.getByText(
					'Applying "House Panels" replaces your unsaved edits in the editor.'
				)
			)
			.toBeVisible();
		expect(api.calls('POST /api/v3/me/appearance/shared-css-themes/{theme_id}/apply')).toEqual([]);
		await discardDialog.getByRole('button', { name: 'Discard and apply' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/appearance/shared-css-themes/{theme_id}/apply').length)
			.toBe(1);
		await expect.element(page.getByText('Applied "House Panels".')).toBeVisible();
		await expect.poll(() => token('--dn-shared')).toBe('4px');

		await page.getByRole('button', { name: 'Fork House Panels' }).click();
		const forkDialog = page.getByRole('dialog', { name: 'Fork shared CSS theme' });
		const forkInput = forkDialog.getByRole('textbox', { name: 'Theme name' });
		await expect.element(forkInput).toHaveValue('House Panels');
		await forkInput.fill('My Panels');
		await forkDialog.getByRole('button', { name: 'Fork theme' }).click();
		await expect.element(page.getByText('Forked as "My Panels".')).toBeVisible();
		expect(
			api
				.calls('POST /api/v3/me/appearance/shared-css-themes/{theme_id}/fork')
				.map((call) => call.body)
		).toEqual([{ name: 'My Panels' }]);
		const themeList = page.getByRole('list', { name: 'Saved CSS themes' });
		await expect.element(themeList.getByText('My Panels', { exact: true })).toBeVisible();

		// Forking again under the same folded name refuses in the dialog.
		await page.getByRole('button', { name: 'Fork House Panels' }).click();
		await forkInput.fill('my panels');
		await forkDialog.getByRole('button', { name: 'Fork theme' }).click();
		await expect
			.element(forkDialog.getByText('You already have a theme with that name.'))
			.toBeVisible();
	});

	it('disables shared Apply and Fork while custom CSS is turned off', async () => {
		shared = [
			{
				id: 'shared-1',
				name: 'House Panels',
				css: ':root { --dn-shared: 4px; }',
				revision: 1,
				content_hash: 'shared-hash',
				created_at: Date.now() - 60_000,
				updated_at: Date.now() - 60_000,
				owner_display_name: 'ada'
			}
		];
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.sharedCssThemes('user-css')
		});
		stored = {
			...stored,
			site: { css: '', allow_user_css: false, direct_remote_images: true }
		};
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.mine('user-css')
		});
		await page.getByRole('tab', { name: /^Themes\b/ }).click();
		await expect
			.element(page.getByRole('button', { name: 'Apply shared House Panels' }))
			.toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Fork House Panels' })).toBeDisabled();
		expect(api.calls('POST /api/v3/me/appearance/shared-css-themes/{theme_id}/apply')).toEqual([]);
		expect(api.calls('POST /api/v3/me/appearance/shared-css-themes/{theme_id}/fork')).toEqual([]);
	});
});
