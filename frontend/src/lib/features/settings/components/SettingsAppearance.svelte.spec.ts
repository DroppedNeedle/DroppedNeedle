// The site appearance tab: a save sends the site CSS, a save the server
// refuses marks the lines the server named, and the switch for people's own
// CSS saves with the section.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import type { components } from '$lib/api/v3/openapi';
import { queryClient } from '$lib/queries/QueryClient';
import { apiError, fakeApi, type FakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SettingsAppearance from './SettingsAppearance.svelte';

type Appearance = components['schemas']['Appearance'];
type AdminCssTheme = components['schemas']['AdminCssTheme'];
type AdminCssThemeSummary = components['schemas']['AdminCssThemeSummary'];

let stored: Appearance;
let refusedLine: number | null;
let adminThemes: AdminCssTheme[];
let api: FakeApi;

function adminSummary(theme: AdminCssTheme): AdminCssThemeSummary {
	return {
		id: theme.id,
		name: theme.name,
		owner_display_name: theme.owner_display_name,
		revision: theme.revision,
		updated_at: theme.updated_at,
		disabled: theme.disabled,
		length: theme.css.length
	};
}

function adminNotFound() {
	return apiError(404, 'CSS_THEME_NOT_FOUND', 'No shared theme has that id.');
}

function editor() {
	return page.getByRole('textbox', { name: 'Site CSS' });
}

/** The text of each line the editor marks as refused. */
function markedLines(): string[] {
	const root = document.querySelector('.code-host')?.shadowRoot;
	return [...(root?.querySelectorAll('.cm-line') ?? [])]
		.filter((line) => line.querySelector('.cm-lintRange-error'))
		.map((line) => line.textContent ?? '');
}

beforeEach(async () => {
	stored = { site_css: '', allow_user_css: true };
	refusedLine = null;
	adminThemes = [];
	api = fakeApi({
		'GET /api/v3/settings/appearance': () => stored,
		'PUT /api/v3/settings/appearance': ({ body }) => {
			if (refusedLine !== null) {
				return apiError(400, 'CUSTOM_CSS_REFUSED', 'Refused', {
					problems: [{ what: 'import', line: refusedLine }]
				});
			}
			stored = body as Appearance;
			return stored;
		},
		'GET /api/v3/admin/css-themes': () => adminThemes.map(adminSummary),
		'GET /api/v3/admin/css-themes/{theme_id}': ({ params }) =>
			adminThemes.find((theme) => theme.id === params.theme_id) ?? adminNotFound(),
		'POST /api/v3/admin/css-themes/{theme_id}/disable': ({ params }) => {
			const theme = adminThemes.find((candidate) => candidate.id === params.theme_id);
			if (!theme) return adminNotFound();
			const next = { ...theme, disabled: true, updated_at: Date.now() };
			adminThemes = adminThemes.map((candidate) => (candidate.id === theme.id ? next : candidate));
			return next;
		},
		'POST /api/v3/admin/css-themes/{theme_id}/enable': ({ params }) => {
			const theme = adminThemes.find((candidate) => candidate.id === params.theme_id);
			if (!theme) return adminNotFound();
			const next = { ...theme, disabled: false, updated_at: Date.now() };
			adminThemes = adminThemes.map((candidate) => (candidate.id === theme.id ? next : candidate));
			return next;
		},
		'DELETE /api/v3/admin/css-themes/{theme_id}': ({ params }) => {
			if (!adminThemes.some((theme) => theme.id === params.theme_id)) return adminNotFound();
			adminThemes = adminThemes.filter((theme) => theme.id !== params.theme_id);
			return { success: true };
		}
	});
	await renderWithQuery(SettingsAppearance, {}, { client: queryClient });
	await expect.element(editor()).toBeVisible();
});

afterEach(() => {
	queryClient.clear();
});

describe('site appearance', () => {
	it('saves the site CSS', async () => {
		await editor().fill(':root { --dn-title: red; }');
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect.element(page.getByText('Saved.')).toBeVisible();
		expect(api.calls('PUT /api/v3/settings/appearance').map((call) => call.body)).toEqual([
			{ site_css: ':root { --dn-title: red; }', allow_user_css: true }
		]);
	});

	it('marks the lines a refused save names', async () => {
		const save = page.getByRole('button', { name: 'Save', exact: true });
		await editor().fill('a { color: red; }\nb { color: blue; }');

		refusedLine = 2;
		await save.click();
		await expect.element(page.getByText('Not allowed: @import.')).toBeVisible();
		await expect.poll(markedLines).toEqual(['b { color: blue; }']);

		// The same text, answered on another line: the marks follow the answer.
		refusedLine = 1;
		await save.click();
		await expect.poll(markedLines).toEqual(['a { color: red; }']);
		expect(stored.site_css).toBe('');
	});

	it("saves the switch for people's own CSS", async () => {
		await page.getByRole('checkbox', { name: 'Let people add their own CSS' }).click();
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect.element(page.getByText('Saved.')).toBeVisible();
		expect(api.calls('PUT /api/v3/settings/appearance').map((call) => call.body)).toEqual([
			{ site_css: '', allow_user_css: false }
		]);
	});
});

describe('shared CSS themes, for admins', () => {
	it('reviews in a modal and confirms disable, re-enable, and delete', async () => {
		adminThemes = [
			{
				id: 'admin-1',
				name: 'House Panels',
				css: ':root { --dn-admin: 1px; }',
				revision: 2,
				content_hash: 'hash-1',
				created_at: Date.now() - 120_000,
				updated_at: Date.now() - 60_000,
				owner_display_name: 'ada',
				disabled: false
			},
			{
				id: 'admin-2',
				name: 'Old Panels',
				css: ':root { --dn-admin-old: 2px; }',
				revision: 1,
				content_hash: 'hash-2',
				created_at: Date.now() - 120_000,
				updated_at: Date.now() - 60_000,
				owner_display_name: 'No display name',
				disabled: true
			}
		];
		await queryClient.invalidateQueries();
		const list = page.getByRole('list', { name: 'Shared CSS themes' });
		await expect.element(list.getByText('House Panels', { exact: true })).toBeVisible();
		await expect.element(list.getByText(/No display name/)).toBeVisible();
		await expect.element(list.getByText('Disabled', { exact: true })).toBeVisible();

		await page.getByRole('button', { name: 'Review House Panels' }).click();
		const modal = page.getByRole('dialog', { name: 'Review "House Panels"' });
		await expect.element(modal.getByText(':root { --dn-admin: 1px; }')).toBeVisible();
		await modal.getByRole('button', { name: 'Close', exact: true }).first().click();
		await expect.element(modal).not.toBeInTheDocument();

		await page.getByRole('button', { name: 'Disable House Panels' }).click();
		const disableDialog = page.getByRole('dialog', { name: 'Disable shared CSS theme?' });
		expect(api.calls('POST /api/v3/admin/css-themes/{theme_id}/disable')).toEqual([]);
		await disableDialog.getByRole('button', { name: 'Disable', exact: true }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/admin/css-themes/{theme_id}/disable').length)
			.toBe(1);
		await expect
			.element(page.getByRole('button', { name: 'Re-enable House Panels' }))
			.toBeVisible();

		await page.getByRole('button', { name: 'Re-enable House Panels' }).click();
		const enableDialog = page.getByRole('dialog', { name: 'Re-enable shared CSS theme?' });
		expect(api.calls('POST /api/v3/admin/css-themes/{theme_id}/enable')).toEqual([]);
		await enableDialog.getByRole('button', { name: 'Re-enable', exact: true }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/admin/css-themes/{theme_id}/enable').length)
			.toBe(1);
		await expect.element(page.getByRole('button', { name: 'Disable House Panels' })).toBeVisible();

		await page.getByRole('button', { name: 'Delete House Panels' }).click();
		const deleteDialog = page.getByRole('dialog', { name: 'Delete shared CSS theme?' });
		expect(api.calls('DELETE /api/v3/admin/css-themes/{theme_id}')).toEqual([]);
		await deleteDialog.getByRole('button', { name: 'Delete', exact: true }).click();
		await expect.poll(() => api.calls('DELETE /api/v3/admin/css-themes/{theme_id}').length).toBe(1);
		await expect.element(list.getByText('House Panels', { exact: true })).not.toBeInTheDocument();
		await expect.element(list.getByText('Old Panels', { exact: true })).toBeVisible();
	});
});
