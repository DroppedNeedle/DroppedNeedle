import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SoundAnalysisHint from './SoundAnalysisHint.svelte';

const SETTING = 'GET /api/v3/settings/library/sound-analysis';
const STATUS = 'GET /api/v3/settings/library/sound-analysis/status';
const PREFS = 'GET /api/v3/me/section-prefs';
type Status = RouteData<typeof STATUS>;
type Prefs = RouteData<typeof PREFS>;

const STATUS_OFF: Status = {
	analysed: 0,
	analysis_version: 1,
	library_seconds: 6 * 3600,
	model: 'MSD_musicnn',
	not_analysed: 0,
	seconds_left: 6 * 3600,
	state: 'off',
	to_go: 2114,
	tracks: 2114
};

function prefs(benchOn: boolean): Prefs {
	return {
		pages: {
			discover: [
				{
					key: 'sound_bench',
					title: 'By ear',
					description: '',
					zone: 'from_your_library',
					enabled: benchOn,
					available: false,
					turned_off: false
				}
			]
		}
	};
}

function signIn(role: 'admin' | 'user') {
	authStore.setUser(
		toAuthUser({
			id: 'u1',
			display_name: 'Ada',
			role,
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'ada'
		})
	);
}

const NOTE_TITLE = 'Find songs that sound alike';
const FOOTER_LINE = 'Turn on sound analysis for By ear, radio by sound and mixes found by sound.';

describe('SoundAnalysisHint.svelte', () => {
	it('shows an admin the note with the estimate while sound analysis is off', async () => {
		fakeApi({
			[SETTING]: { sound_analysis_enabled: false, sound_analysis_paused: false },
			[STATUS]: STATUS_OFF,
			[PREFS]: prefs(true)
		});
		signIn('admin');
		await renderWithQuery(SoundAnalysisHint, { look: 'note' });

		await expect.element(page.getByText(NOTE_TITLE)).toBeVisible();
		await expect.element(page.getByText('By ear · off')).toBeVisible();
		await expect
			.element(
				page.getByText(
					'Sound analysis reads your library once, in the background. About 6 hours for 2,114 tracks.'
				)
			)
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Open Library settings' }))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=library'));
	});

	it('shows an admin the footer call to action while sound analysis is off', async () => {
		fakeApi({
			[SETTING]: { sound_analysis_enabled: false, sound_analysis_paused: false },
			[STATUS]: STATUS_OFF,
			[PREFS]: prefs(true)
		});
		signIn('admin');
		await renderWithQuery(SoundAnalysisHint, { look: 'footer' });

		await expect.element(page.getByText(FOOTER_LINE)).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Turn it on' }))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=library'));
	});

	it('shows nothing once sound analysis is on', async () => {
		const api = fakeApi({
			[SETTING]: { sound_analysis_enabled: true, sound_analysis_paused: false },
			[STATUS]: { ...STATUS_OFF, state: 'running' },
			[PREFS]: prefs(true)
		});
		signIn('admin');
		await renderWithQuery(SoundAnalysisHint, { look: 'note' });

		await expect.poll(() => api.calls(SETTING).length).toBe(1);
		await expect.element(page.getByText(NOTE_TITLE)).not.toBeInTheDocument();
	});

	it('shows nothing while the person has By ear switched off', async () => {
		const api = fakeApi({
			[SETTING]: { sound_analysis_enabled: false, sound_analysis_paused: false },
			[STATUS]: STATUS_OFF,
			[PREFS]: prefs(false)
		});
		signIn('admin');
		await renderWithQuery(SoundAnalysisHint, { look: 'footer' });

		await expect.poll(() => api.calls(PREFS).length).toBe(1);
		await expect.poll(() => api.calls(SETTING).length).toBe(1);
		await expect.element(page.getByText(FOOTER_LINE)).not.toBeInTheDocument();
	});

	it('shows a member nothing and asks nothing about sound analysis', async () => {
		const api = fakeApi({
			[SETTING]: { sound_analysis_enabled: false, sound_analysis_paused: false },
			[STATUS]: STATUS_OFF,
			[PREFS]: prefs(true)
		});
		signIn('user');
		await renderWithQuery(SoundAnalysisHint, { look: 'note' });

		await expect.poll(() => api.calls(PREFS).length).toBe(1);
		await expect.element(page.getByText(NOTE_TITLE)).not.toBeInTheDocument();
		expect(api.calls(SETTING)).toHaveLength(0);
		expect(api.calls(STATUS)).toHaveLength(0);
	});
});
