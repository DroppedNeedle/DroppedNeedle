// The custom CSS editor: a save applies the sheet and Undo puts the last one
// back; a refused part is marked on its own line and cannot be saved; a
// saved version comes back into the editor without being saved again.
import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { page } from 'vitest/browser';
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

let stored: MyAppearance;
let saves: CssSave[];
let themes: CssTheme[];
let themeSeq: number;
let api: FakeApi;

function themeSummary(theme: CssTheme): components['schemas']['CssThemeSummary'] {
	return {
		id: theme.id,
		name: theme.name,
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
			const theme: CssTheme = {
				id: `theme-${++themeSeq}`,
				name: create.name.trim(),
				css: create.css,
				revision: 1,
				content_hash: 'fake-hash',
				created_at: Date.now(),
				updated_at: Date.now()
			};
			themes = [...themes, theme];
			return theme;
		},
		'PUT /api/v3/me/appearance/css-themes/{theme_id}': ({ params, body }) => {
			const update = body as CssThemeUpdate;
			const theme = themes.find((candidate) => candidate.id === params.theme_id);
			if (!theme) return themeNotFound();
			const next: CssTheme = {
				...theme,
				name: update.name?.trim() ?? theme.name,
				css: update.css ?? theme.css,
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

async function saveCurrentAsTheme(name: string): Promise<void> {
	await page.getByRole('button', { name: 'Save current CSS as theme' }).click();
	const dialog = page.getByRole('dialog', { name: 'Save current CSS as a theme' });
	await dialog.getByRole('textbox', { name: 'Theme name' }).fill(name);
	await dialog.getByRole('button', { name: 'Save theme' }).click();
}

describe('CSS themes', () => {
	it('shows the empty state and cannot save an empty sheet', async () => {
		await expect.element(page.getByText('No CSS themes yet.')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Save current CSS as theme' }))
			.toBeDisabled();
	});

	it('creates a theme from the saved CSS and applying it updates the editor', async () => {
		await saveCss(':root { --dn-theme-a: 1px; }');
		await saveCurrentAsTheme('Alpha');
		await expect.element(page.getByText('Alpha')).toBeVisible();
		expect(api.calls('POST /api/v3/me/appearance/css-themes').map((call) => call.body)).toEqual([
			{ name: 'Alpha', css: ':root { --dn-theme-a: 1px; }' }
		]);

		await saveCss(':root { --dn-theme-b: 2px; }');
		await page.getByRole('button', { name: 'Apply Alpha' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/appearance/css-themes/{theme_id}/apply').length)
			.toBe(1);
		await expect.element(page.getByText('CSS theme applied.')).toBeVisible();
		await expect.element(editor()).toHaveTextContent(':root { --dn-theme-a: 1px; }');
		await expect.poll(() => token('--dn-theme-a')).toBe('1px');
	});

	it('blocks applying while the CSS editor holds unsaved edits', async () => {
		await saveCss(':root { --dn-theme-a: 1px; }');
		await saveCurrentAsTheme('Alpha');
		await expect.element(page.getByText('Alpha')).toBeVisible();

		await editor().fill(':root { --dn-theme-draft: 9px; }');
		await page.getByRole('button', { name: 'Apply Alpha' }).click();
		await expect
			.element(page.getByText('Save or cancel your unsaved CSS changes before applying a theme.'))
			.toBeVisible();
		expect(api.calls('POST /api/v3/me/appearance/css-themes/{theme_id}/apply')).toEqual([]);

		await page.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Apply Alpha' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/appearance/css-themes/{theme_id}/apply').length)
			.toBe(1);
	});

	it('renames a theme in place', async () => {
		await saveCss(':root { --dn-theme-a: 1px; }');
		await saveCurrentAsTheme('Alpha');
		await page.getByRole('button', { name: 'Rename Alpha' }).click();
		const dialog = page.getByRole('dialog', { name: 'Rename CSS theme' });
		await dialog.getByRole('textbox', { name: 'Theme name' }).fill('Beta');
		await dialog.getByRole('button', { name: 'Save name' }).click();

		await expect.element(page.getByText('Beta')).toBeVisible();
		await expect.element(page.getByText('Alpha')).not.toBeInTheDocument();
		const renames = api.calls('PUT /api/v3/me/appearance/css-themes/{theme_id}');
		expect(renames.map((call) => call.body)).toEqual([{ name: 'Beta' }]);
		expect(renames[0].params).toEqual({ theme_id: 'theme-1' });
	});

	it('deletes a theme only after confirming', async () => {
		await saveCss(':root { --dn-theme-a: 1px; }');
		await saveCurrentAsTheme('Alpha');
		await page.getByRole('button', { name: 'Delete Alpha' }).click();
		const dialog = page.getByRole('dialog', { name: 'Delete this CSS theme?' });
		await expect
			.element(dialog.getByText('Delete "Alpha"? Your current CSS stays as it is.'))
			.toBeVisible();
		await dialog.getByRole('button', { name: 'Delete theme' }).click();

		await expect.element(page.getByText('No CSS themes yet.')).toBeVisible();
		expect(api.calls('DELETE /api/v3/me/appearance/css-themes/{theme_id}')).toHaveLength(1);
		expect(themes).toEqual([]);
	});

	it('shows the refusal when the saved sheet is refused as a theme', async () => {
		stored = {
			...stored,
			custom_css: { text: 'b { background: url(x.png); }', enabled: true, saved_at: Date.now() }
		};
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.mine('user-css')
		});
		await expect
			.element(page.getByRole('button', { name: 'Save current CSS as theme' }))
			.toBeEnabled();
		await saveCurrentAsTheme('Bad');
		const dialog = page.getByRole('dialog', { name: 'Save current CSS as a theme' });
		await expect.element(dialog.getByText('Not allowed: url().')).toBeVisible();
		expect(themes).toEqual([]);
	});

	it('turned off: saving and applying are disabled, renaming stays', async () => {
		await saveCss(':root { --dn-theme-a: 1px; }');
		await saveCurrentAsTheme('Alpha');
		await expect.element(page.getByText('Alpha')).toBeVisible();

		stored = {
			...stored,
			site: { css: '', allow_user_css: false, direct_remote_images: true }
		};
		await queryClient.invalidateQueries({
			queryKey: AppearanceQueryKeyFactory.mine('user-css')
		});
		await expect.element(page.getByText('You can rename or delete your themes')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Save current CSS as theme' }))
			.toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Apply Alpha' })).toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Rename Alpha' })).toBeEnabled();
	});
});
