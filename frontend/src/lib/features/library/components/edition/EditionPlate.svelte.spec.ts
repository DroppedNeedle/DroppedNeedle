import { tick } from 'svelte';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { components } from '$lib/api/v3/openapi';
import type { AlbumView } from '$lib/features/library/queries/types';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

type EditionStatus = components['schemas']['EditionStatusView'];
type EditionPlan = components['schemas']['EditionPlanView'];
type EditionChoice = components['schemas']['EditionChoiceView'];
type EditionFetch = components['schemas']['EditionFetchView'];

const h = vi.hoisted(() => ({
	url: new URL('http://localhost/album/group-1'),
	goto: vi.fn()
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return h.url;
		}
	}
}));
vi.mock('$app/navigation', () => ({ goto: h.goto }));
vi.mock('$lib/media/AlbumImage.svelte', () => {
	const Comp = function () {};
	Comp.prototype = {};
	return { default: Comp };
});

import '../../../../../app.css';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { toastStore } from '$lib/stores/toast';
import EditionPlate from './EditionPlate.svelte';

function setDownloadSource(set_up: boolean): Promise<void> {
	return setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus('user-1'), {
		download_client: set_up,
		jellyfin: false,
		lastfm: false,
		library: false,
		listenbrainz: false,
		localfiles: false,
		navidrome: false,
		plex: false,
		sound_analysis: false,
		speakers: false,
		youtube: false,
		youtube_api: false
	});
}

const copy = {
	id: 'local-1',
	title: 'Night Shift',
	artist_name: 'The Lanterns',
	track_count: 4,
	format: 'flac'
} as AlbumView;

const minutes = (m: number, s: number) => (m * 60 + s) * 1000;

function status(overrides: Partial<EditionStatus> = {}): EditionStatus {
	return {
		album_id: 'local-1',
		candidates: [],
		edition_kind: 'release',
		files_by_itself: true,
		keeps_own_tags: false,
		identifying: false,
		identity_revision: 2,
		placing: null,
		reason: { code: 'SUPPORTED', message: 'The files fit this edition.', action: '' },
		release_group_mbid: 'group-1',
		release_mbid: 'release-cd',
		state: 'confirmed',
		undo_available: false,
		writing: false,
		...overrides
	} as EditionStatus;
}

const titles = ['Lamplight', 'Blue Hour', 'Night Shift', 'Last Train Home'];

function cdPlan(): EditionPlan {
	return {
		album_id: 'local-1',
		artist_name: 'The Lanterns',
		duplicate_count: 0,
		edition: {
			title: 'Night Shift',
			disambiguation: null,
			date: '2019-05-01',
			country: 'GB',
			formats: ['CD'],
			disc_count: 1,
			video_discs: [] as EditionPlan['edition']['video_discs'],
			track_count: 4
		},
		extra_count: 0,
		files: titles.map((title, i) => ({
			disc_number: 1,
			track_number: i + 1,
			edition_disc_number: 1,
			edition_position: i + 1,
			fate: 'keep',
			length_ms: minutes(3, 30 + i),
			local_track_id: `file-${i}`,
			title
		})),
		is_current: true,
		kept_count: 4,
		missing_count: 0,
		other_version_count: 0,
		unowned_count: 0,
		release_group_mbid: 'group-1',
		release_mbid: 'release-cd',
		same_album: true,
		title: 'Night Shift',
		tracks: titles.map((title, i) => ({
			disc_number: 1,
			position: i + 1,
			length_ms: minutes(3, 30 + i),
			local_track_id: `file-${i}`,
			recording_mbid: `rec-${i}`,
			release_track_mbid: `cd-track-${i}`,
			title
		}))
	} as EditionPlan;
}

// The remaster's Blue Hour is longer: the file is another version of it.
function remasterPlan(): EditionPlan {
	const plan = cdPlan();
	return {
		...plan,
		edition: {
			...plan.edition,
			disambiguation: '5th anniversary remaster',
			date: '2024-03-01',
			country: 'XW',
			formats: ['Digital Media']
		},
		files: plan.files.map((file) =>
			file.title === 'Blue Hour'
				? { ...file, fate: 'other_version', length_ms: minutes(4, 11) }
				: file
		),
		is_current: false,
		kept_count: 3,
		missing_count: 1,
		other_version_count: 1,
		unowned_count: 0,
		release_mbid: 'release-remaster',
		tracks: plan.tracks.map((track) => ({
			...track,
			release_track_mbid: `re-${track.release_track_mbid}`,
			...(track.title === 'Blue Hour' ? { local_track_id: null, length_ms: minutes(4, 56) } : {})
		}))
	} as EditionPlan;
}

// The remaster with one more track no file holds: 1 missing, 1 in another version.
function gapPlan(): EditionPlan {
	const plan = remasterPlan();
	return {
		...plan,
		edition: { ...plan.edition, track_count: 5 },
		missing_count: 2,
		unowned_count: 1,
		tracks: [
			...plan.tracks,
			{
				disc_number: 1,
				position: 5,
				length_ms: minutes(3, 2),
				local_track_id: null,
				recording_mbid: 'rec-bonus',
				release_track_mbid: 're-bonus',
				title: 'Harbour Lights'
			}
		]
	} as EditionPlan;
}

function edition(release: string, date: string, extra: Record<string, unknown> = {}) {
	return {
		release_mbid: release,
		title: 'Night Shift',
		date,
		country: 'GB',
		media_formats: ['CD'],
		track_count: 4,
		is_owned: false,
		is_pinned: false,
		...extra
	};
}

const DEFAULT_EDITIONS = [
	edition('release-cd', '2019-05-01'),
	edition('release-remaster', '2024-03-01', {
		disambiguation: '5th anniversary remaster',
		country: 'XW',
		media_formats: ['Digital Media']
	})
];

interface ServeOptions {
	status?: EditionStatus;
	plans?: Record<string, EditionPlan>;
	latest?: EditionFetch | null;
	routes?: FakeRoutes;
}

function serveEdition(options: ServeOptions = {}) {
	const currentStatus = options.status ?? status();
	const plans = options.plans ?? { current: cdPlan(), 'release-remaster': remasterPlan() };
	const latest = options.latest ?? null;

	return fakeApi({
		'GET /api/v3/library/albums/{album_id}/edition': ({ params }) => ({
			...currentStatus,
			album_id: params.album_id
		}),
		'GET /api/v3/library/albums/{album_id}/edition/plan': ({ query }) => {
			const key = query.get('release_mbid') ?? 'current';
			const plan = plans[key];
			if (!plan) return apiError(404, 'NOT_FOUND', `No plan for ${key}`);
			return plan;
		},
		'GET /api/v3/albums/{album_id}/editions': {
			items: DEFAULT_EDITIONS
		} as unknown as RouteData<'GET /api/v3/albums/{album_id}/editions'>,
		'GET /api/v3/albums/{album_id}/edition/acquire': () => ({ latest }),
		'GET /api/v3/downloads/tasks': {
			items: [],
			page: 1,
			page_size: 100,
			total: 0,
			has_more: false
		} as unknown as RouteData<'GET /api/v3/downloads/tasks'>,
		'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
		'GET /api/v3/library/albums/{id}':
			copy as unknown as RouteData<'GET /api/v3/library/albums/{id}'>,
		...options.routes
	});
}

const sheet = () => page.getByRole('dialog', { name: 'Edition of Night Shift' });
const plate = () => page.getByRole('button', { name: /^Edition: / });

async function openSheet() {
	const view = await renderWithQuery(EditionPlate, { copies: [copy], groupMbid: 'group-1' });
	await plate().click();
	await expect.element(sheet()).toBeVisible();
	return view;
}

beforeEach(async () => {
	await page.viewport(1280, 900);
	localStorage.clear();
	queryClient.clear();
	signInAs('trusted', { id: 'user-1' });
	await setDownloadSource(true);
	h.url = new URL('http://localhost/album/group-1');
	h.goto.mockReset();
});

describe('the edition plate', () => {
	it.each([
		[
			'chosen',
			{ state: 'chosen' },
			'CD edition',
			'Your choice',
			'Released 2019 · GB · CD · 4 of 4 tracks'
		],
		['automatic', {}, 'CD edition', 'Picked by DroppedNeedle', '4 of 4 tracks'],
		['a best guess', { state: 'unconfirmed' }, 'CD edition', 'Best guess', '4 of 4 tracks'],
		[
			'custom',
			{ edition_kind: 'custom', release_mbid: null, state: 'chosen' },
			'Your own track list',
			'Your choice',
			'Kept as your files are · 4 tracks'
		],
		['placing', { placing: { attempts: 0 } }, 'CD edition', null, 'Matching your files to it...'],
		['waiting', { placing: { attempts: 3 } }, 'CD edition', null, 'Waiting for MusicBrainz'],
		[
			'unidentified',
			{ edition_kind: 'none', release_mbid: null, state: 'unidentified' },
			'No edition yet',
			null,
			"DroppedNeedle hasn't matched it yet"
		],
		[
			'in a folder that keeps its tags',
			{
				edition_kind: 'none',
				release_mbid: null,
				state: 'unidentified',
				reason: { code: 'FOLDER_KEEPS_TAGS', message: '', action: '' }
			},
			'No edition yet',
			null,
			'This folder keeps its own tags'
		],
		[
			'unmatched',
			{ edition_kind: 'none', release_mbid: null, state: 'unmatched' },
			'No edition yet',
			null,
			'Nothing on MusicBrainz fits it yet'
		]
	])('reads right for an edition %s', async (_case, overrides, line1, chip, line2) => {
		serveEdition({ status: status(overrides as Partial<EditionStatus>) });
		await renderWithQuery(EditionPlate, { copies: [copy], groupMbid: 'group-1' });

		await expect.element(plate()).toHaveAccessibleName(new RegExp(`^Edition: ${line1}\\.`));
		await expect.element(plate().getByText(line1, { exact: true })).toBeVisible();
		await expect.element(plate().getByText(line2)).toBeVisible();
		if (chip) await expect.element(plate().getByText(chip, { exact: true })).toBeVisible();
	});

	it('sets a warning apart by a spaced dot: "1 of 16 tracks · 15 missing"', async () => {
		const cd = cdPlan();
		serveEdition({
			status: status({ state: 'chosen' }),
			plans: {
				current: {
					...cd,
					kept_count: 1,
					missing_count: 15,
					unowned_count: 15,
					edition: { ...cd.edition, track_count: 16 }
				} as EditionPlan,
				'release-remaster': remasterPlan()
			}
		});
		await renderWithQuery(EditionPlate, { copies: [copy], groupMbid: 'group-1' });

		await expect.element(plate().getByText('1 of 16 tracks · 15 missing')).toBeVisible();
	});

	it('opens the sheet on the copy it shows', async () => {
		serveEdition();
		await openSheet();

		await expect
			.element(sheet().getByRole('button', { name: /CD edition.*Yours now/ }))
			.toHaveAttribute('aria-pressed', 'true');
		await expect.element(sheet().getByText('All 4 of your files fit this edition.')).toBeVisible();
	});
});

describe('the edition sheet', () => {
	it('offers "Use anyway" for an edition no file fits, and fetches nothing', async () => {
		const remaster = remasterPlan();
		const api = serveEdition({
			plans: {
				current: cdPlan(),
				'release-remaster': {
					...remaster,
					kept_count: 0,
					missing_count: 4,
					other_version_count: 0,
					unowned_count: 4,
					extra_count: 4,
					files: remaster.files.map((file) => ({ ...file, fate: 'extra' })),
					tracks: remaster.tracks.map((track) => ({ ...track, local_track_id: null }))
				} as EditionPlan
			},
			routes: {
				'PUT /api/v3/library/albums/{album_id}/edition': {
					album_id: 'local-1',
					copy_join_blocked: null,
					extra_track_ids: [],
					joined_copy_count: 0,
					joined_into_album_id: null,
					missing_titles: [],
					release_group_mbid: 'group-1',
					release_mbid: 'release-remaster',
					retag_files: [],
					status: status({ release_mbid: 'release-remaster', state: 'unmatched' })
				} as unknown as EditionChoice
			}
		});
		await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();

		await expect
			.element(sheet().getByRole('button', { name: 'Use this edition' }))
			.not.toBeInTheDocument();
		await sheet().getByRole('button', { name: 'Use anyway' }).click();

		await expect
			.poll(() => api.calls('PUT /api/v3/library/albums/{album_id}/edition'))
			.toHaveLength(1);
		expect(api.calls('PUT /api/v3/library/albums/{album_id}/edition')[0]?.body).toEqual({
			release_mbid: 'release-remaster',
			expected_identity_revision: 2,
			use_anyway: true
		});
		expect(api.calls('POST /api/v3/albums/{album_id}/edition/acquire')).toHaveLength(0);
		await expect.element(sheet()).toBeVisible();
	});

	it('says MusicBrainz is not answering, offers Retry and holds "Use this edition"', async () => {
		serveEdition({
			routes: {
				'GET /api/v3/library/albums/{album_id}/edition/plan': ({ query }) =>
					query.get('release_mbid') === 'release-remaster'
						? apiError(503, 'UPSTREAM', 'Service unavailable')
						: cdPlan()
			}
		});
		await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();

		await expect
			.element(sheet().getByText(/MusicBrainz isn't answering, so this edition can't be compared/))
			.toBeVisible();
		await expect.element(sheet().getByRole('button', { name: 'Retry' })).toBeVisible();
		await expect.element(sheet().getByRole('button', { name: 'Use this edition' })).toBeDisabled();
	});
});

describe('making your copy the chosen edition', () => {
	const chosenRemaster = {
		album_id: 'local-1',
		copy_join_blocked: null,
		extra_track_ids: [],
		joined_copy_count: 0,
		joined_into_album_id: null,
		missing_titles: ['Harbour Lights'],
		release_group_mbid: 'group-1',
		release_mbid: 'release-remaster',
		retag_files: [],
		status: status({ release_mbid: 'release-remaster', state: 'chosen' })
	} as unknown as EditionChoice;

	async function pickRemaster(options: ServeOptions = {}) {
		const api = serveEdition({
			plans: { current: cdPlan(), 'release-remaster': gapPlan() },
			...options,
			routes: {
				'PUT /api/v3/library/albums/{album_id}/edition': chosenRemaster,
				...options.routes
			}
		});
		await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();
		return api;
	}

	it('gets the missing tracks and replaces your versions by itself, with each track live in Next steps', async () => {
		const api = await pickRemaster({
			latest: {
				task_id: 'task-1',
				release_mbid: 'release-remaster',
				state: 'fetching',
				tracks: [
					{ disc: 1, position: 2, state: 'fetching' },
					{ disc: 1, position: 5, state: 'waiting' }
				],
				replace_versions: true,
				can_retry: false,
				can_stop: true
			} as EditionFetch,
			routes: {
				'POST /api/v3/albums/{album_id}/edition/acquire': {
					status: 'started',
					message:
						"Downloading the 1 missing track of this edition and 1 in this edition's version.",
					task_id: 'task-1'
				},
				'POST /api/v3/downloads/tasks/{task_id}/cancel': {
					status: 'cancelled'
				} as unknown as RouteData<'POST /api/v3/downloads/tasks/{task_id}/cancel'>
			}
		});
		await expect
			.element(sheet().getByRole('checkbox', { name: 'Get the 1 missing track' }))
			.toBeChecked();
		await expect
			.element(
				sheet().getByRole('checkbox', { name: 'Replace 1 track you have in another version' })
			)
			.toBeChecked();

		await sheet().getByRole('button', { name: 'Use this edition' }).click();

		await expect.element(sheet().getByText('Downloading 2 tracks.')).toBeVisible();
		const fetching = sheet().getByRole('list', { name: 'Tracks being fetched' });
		await expect.element(fetching.getByRole('listitem').nth(0)).toHaveTextContent(/Fetching/);
		await expect.element(fetching.getByRole('listitem').nth(1)).toHaveTextContent(/Waiting/);
		const acquireCall = api.calls('POST /api/v3/albums/{album_id}/edition/acquire')[0];
		expect(acquireCall?.params).toEqual({ album_id: 'group-1' });
		expect(acquireCall?.query.get('album_id')).toBe('local-1');
		expect(acquireCall?.query.get('replace_versions')).toBe('true');

		await sheet().getByRole('button', { name: 'Stop' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/downloads/tasks/{task_id}/cancel'))
			.toHaveLength(1);
		expect(api.calls('POST /api/v3/downloads/tasks/{task_id}/cancel')[0]?.params).toEqual({
			task_id: 'task-1'
		});
	});

	it("shows a failed fetch's tracks when the sheet opens, and Retry asks the same way again", async () => {
		const api = serveEdition({
			status: status({ release_mbid: 'release-remaster', state: 'chosen' }),
			plans: { current: gapPlan(), 'release-remaster': gapPlan() },
			latest: {
				task_id: 'task-1',
				release_mbid: 'release-remaster',
				state: 'failed',
				tracks: [
					{ disc: 1, position: 2, state: 'landed' },
					{ disc: 1, position: 5, state: 'failed' }
				],
				replace_versions: false,
				can_retry: true,
				can_stop: false
			} as EditionFetch,
			routes: {
				'POST /api/v3/albums/{album_id}/edition/acquire': {
					status: 'started',
					message: 'Downloading.',
					task_id: 'task-2'
				}
			}
		});
		await openSheet();

		await expect.element(sheet().getByText("1 track couldn't be downloaded.")).toBeVisible();
		const fetched = sheet().getByRole('list', { name: 'Tracks being fetched' });
		await expect
			.element(fetched.getByRole('listitem').nth(0))
			.toHaveTextContent(/Blue Hour.*Added/);
		await expect
			.element(fetched.getByRole('listitem').nth(1))
			.toHaveTextContent(/Harbour Lights.*Failed/);
		await expect.element(sheet().getByRole('button', { name: 'Stop' })).not.toBeInTheDocument();
		await sheet().getByRole('button', { name: 'Retry' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/albums/{album_id}/edition/acquire'))
			.toHaveLength(1);
		const retryCall = api.calls('POST /api/v3/albums/{album_id}/edition/acquire')[0];
		expect(retryCall?.params).toEqual({ album_id: 'group-1' });
		expect(retryCall?.query.get('album_id')).toBe('local-1');
		expect(retryCall?.query.get('replace_versions')).toBe('false');
	});

	it('leaves your versions alone with the second toggle off', async () => {
		const api = await pickRemaster({
			routes: {
				'POST /api/v3/albums/{album_id}/edition/acquire': {
					status: 'started',
					message: 'Downloading.',
					task_id: null
				}
			}
		});
		await sheet()
			.getByRole('checkbox', { name: 'Replace 1 track you have in another version' })
			.click();

		await sheet().getByRole('button', { name: 'Use this edition' }).click();

		await expect.element(sheet().getByText('Downloading.')).toBeVisible();
		expect(
			api.calls('POST /api/v3/albums/{album_id}/edition/acquire')[0]?.query.get('replace_versions')
		).toBe('false');
	});

	it('remembers both switches across editions, visits and people', async () => {
		const api = serveEdition({
			plans: { current: cdPlan(), 'release-remaster': gapPlan() },
			routes: {
				'PUT /api/v3/library/albums/{album_id}/edition': chosenRemaster,
				'POST /api/v3/albums/{album_id}/edition/acquire': {
					status: 'started',
					message: 'Downloading.',
					task_id: null
				}
			}
		});
		const first = await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();
		const getMissing = () => sheet().getByRole('checkbox', { name: 'Get the 1 missing track' });
		const replaceVersions = () =>
			sheet().getByRole('checkbox', { name: 'Replace 1 track you have in another version' });
		await expect.element(getMissing()).toBeChecked();
		await expect.element(replaceVersions()).toBeChecked();

		await replaceVersions().click();
		await getMissing().click();
		await expect.element(getMissing()).not.toBeChecked();
		await expect.element(replaceVersions()).not.toBeChecked();
		await expect.element(replaceVersions()).toBeDisabled();

		await sheet()
			.getByRole('button', { name: /^CD edition/ })
			.click();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();
		await expect.element(getMissing()).not.toBeChecked();
		await expect.element(replaceVersions()).not.toBeChecked();

		first.unmount();
		const second = await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();
		await expect.element(getMissing()).not.toBeChecked();
		await expect.element(replaceVersions()).not.toBeChecked();
		await sheet().getByRole('button', { name: 'Use this edition' }).click();
		await expect
			.element(sheet().getByText('This is your edition now: 5th anniversary remaster'))
			.toBeVisible();
		expect(api.calls('POST /api/v3/albums/{album_id}/edition/acquire')).toHaveLength(0);

		second.unmount();
		signInAs('trusted', { id: 'user-2' });
		await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();
		await expect.element(getMissing()).toBeChecked();
		await expect.element(replaceVersions()).toBeChecked();
	});

	it('with no download source still asks, and says the download waits for one', async () => {
		await setDownloadSource(false);
		const api = await pickRemaster({
			routes: {
				'POST /api/v3/albums/{album_id}/edition/acquire': {
					status: 'started',
					message:
						'No download source is set up, so this edition waits. It starts by itself once Soulseek, Usenet or a plugin source is saved.',
					task_id: null
				}
			}
		});
		await expect
			.element(sheet().getByRole('checkbox', { name: 'Get the 1 missing track' }))
			.toBeChecked();

		await sheet().getByRole('button', { name: 'Use this edition' }).click();

		await expect.element(sheet().getByText(/so this edition waits/)).toBeVisible();
		await expect
			.element(sheet().getByText('Ask an admin to set up a download source.'))
			.toBeVisible();
		expect(
			api.calls('POST /api/v3/albums/{album_id}/edition/acquire')[0]?.query.get('replace_versions')
		).toBe('true');
	});

	it("shows a refused download's reason with Try again, and the choice stands", async () => {
		let attempts = 0;
		const api = await pickRemaster({
			routes: {
				'POST /api/v3/albums/{album_id}/edition/acquire': () => {
					attempts += 1;
					if (attempts === 1) {
						return apiError(
							400,
							'BAD_REQUEST',
							'There is not enough free disk space for these downloads.'
						);
					}
					return { status: 'started', message: 'Downloading.', task_id: null };
				}
			}
		});

		await sheet().getByRole('button', { name: 'Use this edition' }).click();

		await expect
			.element(
				sheet()
					.getByRole('alert')
					.getByText(/not enough free disk space/)
			)
			.toBeVisible();
		await expect
			.element(sheet().getByText('This is your edition now: 5th anniversary remaster'))
			.toBeVisible();
		await sheet().getByRole('button', { name: 'Try again' }).click();
		await expect.element(sheet().getByText('Downloading.')).toBeVisible();
		expect(api.calls('POST /api/v3/albums/{album_id}/edition/acquire')).toHaveLength(2);
	});
});

describe('when none of the editions is right', () => {
	const noneRight = () => sheet().getByRole('region', { name: 'None of these is right' });

	it('keeps the files as they are under the selected edition, for an admin', async () => {
		signInAs('admin', { id: 'user-1' });
		const api = serveEdition({
			status: status({ undo_available: true }),
			routes: {
				'POST /api/v3/library/albums/{album_id}/edition/custom': status({
					edition_kind: 'custom',
					release_mbid: null,
					state: 'chosen',
					undo_available: true
				})
			}
		});
		await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();

		await expect
			.element(
				noneRight().getByText(
					'DroppedNeedle manages your files as they are now, under Night Shift.'
				)
			)
			.toBeVisible();
		await noneRight().getByRole('button', { name: 'Keep your own track list' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/library/albums/{album_id}/edition/custom'))
			.toHaveLength(1);
		expect(api.calls('POST /api/v3/library/albums/{album_id}/edition/custom')[0]?.params).toEqual({
			album_id: 'local-1'
		});
		expect(api.calls('POST /api/v3/library/albums/{album_id}/edition/custom')[0]?.body).toEqual({
			release_mbid: 'release-remaster',
			expected_identity_revision: 2
		});
		await expect
			.element(noneRight().getByText('Your own track list is the edition now.'))
			.toBeVisible();
		await expect.element(sheet().getByRole('button', { name: 'Undo last change' })).toBeVisible();
	});

	it('leaves the album unmanaged, showing a refusal in place', async () => {
		signInAs('admin', { id: 'user-1' });
		const api = serveEdition({
			routes: {
				'POST /api/v3/library/albums/{album_id}/edition/leave-unmanaged': apiError(
					409,
					'STALE_REVISION',
					'The album changed since this was shown.',
					{ action: 'Look again.' }
				)
			}
		});
		await openSheet();

		await noneRight().getByRole('button', { name: 'Leave this album unmanaged' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/library/albums/{album_id}/edition/leave-unmanaged'))
			.toHaveLength(1);
		expect(
			api.calls('POST /api/v3/library/albums/{album_id}/edition/leave-unmanaged')[0]?.body
		).toEqual({ expected_identity_revision: 2 });
		await expect
			.element(noneRight().getByRole('alert'))
			.toHaveTextContent('The album changed since this was shown. Look again.');
	});
});

describe('multi-copy labels and immediate join in the edition sheet', () => {
	it('distinguishes copies in the "Which copy?" dropdown by edition, track count, format, and sample track', async () => {
		serveEdition();
		const copyOne = {
			...copy,
			id: 'local-1',
			title: 'Stunt',
			track_count: 1,
			expected_track_count: 13,
			format: 'flac',
			edition_label: '1998 · US · CD',
			sample_track_title: 'One Week'
		} as AlbumView;
		const copyTwo = {
			...copy,
			id: 'local-2',
			title: 'Stunt',
			track_count: 1,
			expected_track_count: 16,
			format: 'flac',
			edition_label: '2018 · US · CD · 20th anniversary',
			sample_track_title: 'Alcohol'
		} as AlbumView;
		await renderWithQuery(EditionPlate, { copies: [copyOne, copyTwo], groupMbid: 'group-1' });
		await plate().click();

		const stuntSheet = page.getByRole('dialog', { name: 'Edition of Stunt' });
		const select = stuntSheet.getByRole('combobox', { name: 'Which copy?' });
		await expect.element(select).toBeVisible();
		const options = [...select.element().querySelectorAll('option')].map((o) =>
			o.textContent?.trim()
		);
		expect(options).toEqual([
			'Stunt · 1/13 tracks · 1998 · US · CD · FLAC · One Week',
			'Stunt · 1/16 tracks · 2018 · US · CD · 20th anniversary · FLAC · Alcohol'
		]);
	});

	it('switches to the surviving copy and shows the join callout when choosing joins copies immediately', async () => {
		const copyTwo = { ...copy, id: 'local-2', title: 'Night Shift' } as AlbumView;
		const oncopychange = vi.fn();
		serveEdition({
			routes: {
				'PUT /api/v3/library/albums/{album_id}/edition': {
					album_id: 'local-1',
					copy_join_blocked: null,
					extra_track_ids: [],
					joined_copy_count: 1,
					joined_into_album_id: 'local-1',
					missing_titles: [],
					release_group_mbid: 'group-1',
					release_mbid: 'release-remaster',
					retag_files: [],
					status: status({
						album_id: 'local-1',
						release_mbid: 'release-remaster',
						state: 'chosen',
						undo_available: false
					})
				} as unknown as EditionChoice,
				'POST /api/v3/albums/{album_id}/edition/acquire': {
					status: 'started',
					message: 'Downloading.',
					task_id: null
				}
			}
		});
		await renderWithQuery(EditionPlate, {
			copies: [copyTwo, copy],
			groupMbid: 'group-1',
			oncopychange
		});
		await plate().click();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();
		await sheet().getByRole('button', { name: 'Use this edition' }).click();

		await expect
			.element(sheet().getByText('Joined with your other copy. Undo in Album history.'))
			.toBeVisible();
		await expect
			.element(sheet().getByRole('button', { name: 'Undo this change' }))
			.not.toBeInTheDocument();
		expect(oncopychange).toHaveBeenCalledWith('local-1');
	});

	it('shows a single error toast on failed EditionSheet import and retries cleanly on next click', async () => {
		serveEdition();
		const fromError = vi.spyOn(toastStore, 'fromError');
		let attempts = 0;
		const loadSheet = vi.fn(() => {
			attempts += 1;
			if (attempts === 1) return Promise.reject(new Error('EditionSheet chunk unavailable'));
			return import('./EditionSheet.svelte').then((mod) => mod.default);
		});

		await renderWithQuery(EditionPlate, {
			copies: [copy],
			groupMbid: 'group-1',
			loadSheet
		});

		await plate().click();
		await expect.poll(() => fromError.mock.calls.length).toBe(1);
		await tick();
		await new Promise<void>((resolve) =>
			requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
		);
		expect(loadSheet).toHaveBeenCalledTimes(1);
		expect(fromError).toHaveBeenCalledTimes(1);
		await expect.element(sheet()).not.toBeInTheDocument();

		await plate().click();
		await expect.element(sheet()).toBeVisible();
		expect(loadSheet).toHaveBeenCalledTimes(2);
		fromError.mockRestore();
	});

	it('asks an admin before moving extras someone else has', async () => {
		signInAs('admin', { id: 'user-1' });
		const extras = 'POST /api/v3/library/albums/{album_id}/edition/extras/remove' as const;
		const plan = cdPlan();
		const api = serveEdition({
			plans: {
				current: {
					...plan,
					files: [
						...plan.files,
						{
							...plan.files[0],
							local_track_id: 'file-copy',
							fate: 'duplicate',
							edition_position: null
						}
					],
					duplicate_count: 1
				} as EditionPlan,
				'release-remaster': remasterPlan()
			},
			routes: { [extras]: apiError(409, 'OTHERS_HAVE_IT', 'Someone else has this music.') }
		});
		await openSheet();

		await sheet()
			.getByRole('button', { name: /1 file not on this edition/ })
			.click();
		await sheet().getByRole('button', { name: 'Move to recycle bin' }).click();
		await expect.element(page.getByText(/takes them out of everyone's library/i)).toBeVisible();
		await page.getByRole('button', { name: 'Remove for everyone' }).click();
		await expect
			.poll(() => api.calls(extras).map((call) => call.body))
			.toMatchObject([
				{ track_ids: ['file-copy'], for_everyone: false },
				{ track_ids: ['file-copy'], for_everyone: true }
			]);
	});
});
