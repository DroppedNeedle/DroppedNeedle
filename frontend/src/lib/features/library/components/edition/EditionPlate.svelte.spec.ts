import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import { ApiError } from '$lib/api/errors';
import type { components } from '$lib/api/v3/openapi';
import type { AlbumView } from '$lib/features/library/queries/types';

type EditionStatus = components['schemas']['EditionStatusView'];
type EditionPlan = components['schemas']['EditionPlanView'];

const h = vi.hoisted(() => ({
	status: undefined as Record<string, unknown> | undefined,
	plans: {} as Record<string, unknown>,
	planErrors: {} as Record<string, unknown>,
	editions: [] as unknown[],
	choose: vi.fn(),
	confirm: vi.fn(),
	acquire: vi.fn(),
	seal: vi.fn(),
	leave: vi.fn(),
	downloads: [] as unknown[],
	latest: null as Record<string, unknown> | null,
	cancel: vi.fn(),
	isTrusted: true,
	isAdmin: false,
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
vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: {
		user: { id: 'user-1' },
		get isTrusted() {
			return h.isTrusted;
		},
		get isAdmin() {
			return h.isAdmin;
		}
	},
	LAST_USER_ID_KEY: 'test:last-user'
}));

const mutation = (mutateAsync: () => unknown = vi.fn()) => ({ mutateAsync, isPending: false });

vi.mock('$lib/features/library/queries/EditionQueries.svelte', () => ({
	getAlbumEditionStatusQuery: (_user: () => string, getId: () => string) => ({
		get data() {
			return h.status ? { ...h.status, album_id: getId() } : undefined;
		},
		isPending: false,
		isError: false,
		error: null,
		refetch: vi.fn()
	}),
	getEditionPlanQuery: (
		_user: () => string,
		_id: () => string,
		getRelease: () => string | null
	) => ({
		get data() {
			return h.plans[getRelease() ?? 'current'];
		},
		get error() {
			return h.planErrors[getRelease() ?? 'current'] ?? null;
		},
		get isError() {
			return Boolean(h.planErrors[getRelease() ?? 'current']);
		},
		get isPending() {
			const key = getRelease() ?? 'current';
			return !h.plans[key] && !h.planErrors[key];
		},
		refetch: vi.fn()
	}),
	getAlbumEditionsQuery: () => ({
		get data() {
			return { items: h.editions };
		},
		isLoading: false,
		isError: false
	}),
	getEditionTracksQuery: () => ({ data: undefined, isPending: true, refetch: vi.fn() }),
	createChooseAlbumEditionMutation: () => mutation((...args: unknown[]) => h.choose(...args)),
	createConfirmAlbumEditionMutation: () => mutation((...args: unknown[]) => h.confirm(...args)),
	createHandBackAlbumEditionMutation: () => mutation(),
	createUndoAlbumEditionMutation: () => mutation(),
	createAcquireEditionMutation: () => mutation((...args: unknown[]) => h.acquire(...args)),
	getEditionFetchQuery: () => ({
		get data() {
			return { latest: h.latest };
		}
	}),
	editionFetchLive: (edition: { state?: string } | null) =>
		edition?.state === 'waiting' || edition?.state === 'fetching',
	createPreviewEditionTagsMutation: () => mutation(),
	getTagWriteQuery: () => ({ data: undefined, refetch: vi.fn() }),
	createWriteEditionTagsMutation: () => mutation(),
	createUndoTagWriteMutation: () => mutation(),
	createRemoveEditionExtrasMutation: () => mutation(),
	createMatchEditionFileMutation: () => mutation(),
	createUnmatchEditionFileMutation: () => mutation(),
	createSealCustomEditionMutation: () => mutation((...args: unknown[]) => h.seal(...args)),
	createLeaveAlbumUnmanagedMutation: () => mutation((...args: unknown[]) => h.leave(...args)),
	createMarkLooksWrongMutation: () => mutation(),
	createClearLooksWrongMutation: () => mutation()
}));
vi.mock('$lib/features/downloads/queries/HeldQueries.svelte', () => ({
	createImportHeldMutation: () => ({ mutate: vi.fn(), isPending: false })
}));
vi.mock('$lib/features/downloads/queries/DownloadQueries.svelte', () => ({
	getAlbumDownloadsQuery: () => ({
		get data() {
			return { items: h.downloads };
		}
	})
}));
vi.mock('$lib/features/downloads/queries/DownloadMutations.svelte', () => ({
	createCancelDownloadMutation: () => ({ mutate: h.cancel, isPending: false }),
	createRetryDownloadMutation: () => ({ mutate: vi.fn(), isPending: false }),
	createStopAutoRetryMutation: () => ({ mutate: vi.fn(), isPending: false }),
	createTryNextSourceMutation: () => ({ mutate: vi.fn(), isPending: false })
}));
vi.mock('$lib/features/downloads/queries/DownloadSSE.svelte', () => ({
	createDownloadStream: () => ({
		start: vi.fn(),
		stop: vi.fn(),
		state: { progress: null, status: null, source: null, done: false }
	})
}));
vi.mock('$lib/features/library/queries/LibraryQueries.svelte', () => ({
	getLibraryAlbumDetailQuery: () => ({ data: undefined })
}));
vi.mock('$lib/features/library-management/queries/RemovalQueries.svelte', () => ({
	getAlbumRemovalsQuery: () => ({ data: [] }),
	createPutBackRemovalMutation: () => mutation(),
	invalidateAlbumRemovals: () => Promise.resolve()
}));
vi.mock('$lib/features/library/queries/LibraryCatalogMutations.svelte', () => ({
	createSetAlbumGroupingLockMutation: () => mutation()
}));
vi.mock('$lib/features/library/queries/LibraryEditionQueries.svelte', () => ({
	getReleaseEditionSearchQuery: () => ({ data: undefined, isError: false, isFetching: false })
}));
vi.mock('$lib/media/AlbumImage.svelte', () => {
	const Comp = function () {};
	Comp.prototype = {};
	return { default: Comp };
});

import '../../../../../app.css';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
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

const sheet = () => page.getByRole('dialog', { name: 'Edition of Night Shift' });
const plate = () => page.getByRole('button', { name: /^Edition: / });

async function openSheet(): Promise<void> {
	await render(EditionPlate, { copies: [copy], groupMbid: 'group-1' });
	await plate().click();
	await expect.element(sheet()).toBeVisible();
}

beforeEach(async () => {
	await page.viewport(1280, 900);
	h.status = status();
	h.plans = { current: cdPlan(), 'release-remaster': remasterPlan() };
	h.planErrors = {};
	h.editions = [
		edition('release-cd', '2019-05-01'),
		edition('release-remaster', '2024-03-01', {
			disambiguation: '5th anniversary remaster',
			country: 'XW',
			media_formats: ['Digital Media']
		})
	];
	h.choose.mockReset();
	h.acquire.mockReset();
	h.seal.mockReset();
	h.leave.mockReset();
	h.downloads = [];
	h.latest = null;
	h.cancel.mockReset();
	await setDownloadSource(true);
	h.isTrusted = true;
	h.isAdmin = false;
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
		h.status = status(overrides as Partial<EditionStatus>);
		await render(EditionPlate, { copies: [copy], groupMbid: 'group-1' });

		await expect.element(plate()).toHaveAccessibleName(new RegExp(`^Edition: ${line1}\\.`));
		await expect.element(plate().getByText(line1, { exact: true })).toBeVisible();
		await expect.element(plate().getByText(line2)).toBeVisible();
		if (chip) await expect.element(plate().getByText(chip, { exact: true })).toBeVisible();
	});

	it('sets a warning apart by a spaced dot: "1 of 16 tracks · 15 missing"', async () => {
		h.status = status({ state: 'chosen' });
		const cd = cdPlan();
		h.plans.current = {
			...cd,
			kept_count: 1,
			missing_count: 15,
			unowned_count: 15,
			edition: { ...cd.edition, track_count: 16 }
		} as EditionPlan;
		await render(EditionPlate, { copies: [copy], groupMbid: 'group-1' });

		await expect.element(plate().getByText('1 of 16 tracks · 15 missing')).toBeVisible();
	});

	it('opens the sheet on the copy it shows', async () => {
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
		h.plans['release-remaster'] = {
			...remaster,
			kept_count: 0,
			missing_count: 4,
			other_version_count: 0,
			unowned_count: 4,
			extra_count: 4,
			files: remaster.files.map((file) => ({ ...file, fate: 'extra' })),
			tracks: remaster.tracks.map((track) => ({ ...track, local_track_id: null }))
		} as EditionPlan;
		h.choose.mockResolvedValue({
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
		});
		await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();

		await expect
			.element(sheet().getByRole('button', { name: 'Use this edition' }))
			.not.toBeInTheDocument();
		await sheet().getByRole('button', { name: 'Use anyway' }).click();

		expect(h.choose).toHaveBeenCalledWith(
			expect.objectContaining({ releaseMbid: 'release-remaster', useAnyway: true })
		);
		expect(h.acquire).not.toHaveBeenCalled();
		await expect.element(sheet()).toBeVisible();
	});

	it('says MusicBrainz is not answering, offers Retry and holds "Use this edition"', async () => {
		delete h.plans['release-remaster'];
		h.planErrors = { 'release-remaster': new ApiError(503, 'Service unavailable', 'UPSTREAM') };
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
	};

	async function pickRemaster(): Promise<void> {
		h.plans['release-remaster'] = gapPlan();
		h.choose.mockResolvedValue(chosenRemaster);
		await openSheet();
		await sheet()
			.getByRole('button', { name: /5th anniversary remaster/ })
			.click();
	}

	it('gets the missing tracks and replaces your versions by itself, with each track live in Next steps', async () => {
		h.acquire.mockResolvedValue({
			status: 'started',
			message: "Downloading the 1 missing track of this edition and 1 in this edition's version.",
			task_id: 'task-1'
		});
		h.latest = {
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
		};
		await pickRemaster();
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
		expect(h.acquire).toHaveBeenCalledWith({
			mbid: 'group-1',
			copyId: 'local-1',
			replaceVersions: true
		});
		await sheet().getByRole('button', { name: 'Stop' }).click();
		expect(h.cancel).toHaveBeenCalledWith('task-1');
	});

	it("shows a failed fetch's tracks when the sheet opens, and Retry asks the same way again", async () => {
		h.status = status({ release_mbid: 'release-remaster', state: 'chosen' });
		h.plans.current = gapPlan();
		h.latest = {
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
		};
		h.acquire.mockResolvedValue({ status: 'started', message: 'Downloading.', task_id: 'task-2' });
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
		expect(h.acquire).toHaveBeenCalledWith({
			mbid: 'group-1',
			copyId: 'local-1',
			replaceVersions: false
		});
	});

	it('leaves your versions alone with the second toggle off', async () => {
		h.acquire.mockResolvedValue({ status: 'started', message: 'Downloading.', task_id: null });
		await pickRemaster();
		await sheet()
			.getByRole('checkbox', { name: 'Replace 1 track you have in another version' })
			.click();

		await sheet().getByRole('button', { name: 'Use this edition' }).click();

		await expect.element(sheet().getByText('Downloading.')).toBeVisible();
		expect(h.acquire).toHaveBeenCalledWith(expect.objectContaining({ replaceVersions: false }));
	});

	it('with no download source still asks, and says the download waits for one', async () => {
		await setDownloadSource(false);
		h.acquire.mockResolvedValue({
			status: 'started',
			message:
				'No download source is set up, so this edition waits. It starts by itself once Soulseek, Usenet or a plugin source is saved.',
			task_id: null
		});
		await pickRemaster();
		await expect
			.element(sheet().getByRole('checkbox', { name: 'Get the 1 missing track' }))
			.toBeChecked();

		await sheet().getByRole('button', { name: 'Use this edition' }).click();

		await expect.element(sheet().getByText(/so this edition waits/)).toBeVisible();
		await expect
			.element(sheet().getByText('Ask an admin to set up a download source.'))
			.toBeVisible();
		expect(h.acquire).toHaveBeenCalledWith(expect.objectContaining({ replaceVersions: true }));
	});

	it("shows a refused download's reason with Try again, and the choice stands", async () => {
		h.acquire.mockRejectedValueOnce(
			new ApiError(400, 'There is not enough free disk space for these downloads.', 'BAD_REQUEST')
		);
		await pickRemaster();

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
		h.acquire.mockResolvedValueOnce({ status: 'started', message: 'Downloading.', task_id: null });
		await sheet().getByRole('button', { name: 'Try again' }).click();
		await expect.element(sheet().getByText('Downloading.')).toBeVisible();
		expect(h.acquire).toHaveBeenCalledTimes(2);
	});
});

describe('when none of the editions is right', () => {
	const noneRight = () => sheet().getByRole('region', { name: 'None of these is right' });

	it('keeps the files as they are under the selected edition, for an admin', async () => {
		h.isAdmin = true;
		h.status = status({ undo_available: true });
		h.seal.mockResolvedValue({});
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

		expect(h.seal).toHaveBeenCalledWith(
			expect.objectContaining({
				localId: 'local-1',
				releaseMbid: 'release-remaster',
				identityRevision: 2
			})
		);
		await expect
			.element(noneRight().getByText('Your own track list is the edition now.'))
			.toBeVisible();
		await expect.element(sheet().getByRole('button', { name: 'Undo last change' })).toBeVisible();
	});

	it('leaves the album unmanaged, showing a refusal in place', async () => {
		h.isAdmin = true;
		h.leave.mockRejectedValue(
			new ApiError(409, 'The album changed since this was shown.', 'STALE_REVISION', {
				action: 'Look again.'
			})
		);
		await openSheet();

		await noneRight().getByRole('button', { name: 'Leave this album unmanaged' }).click();

		expect(h.leave).toHaveBeenCalledWith(
			expect.objectContaining({ localId: 'local-1', identityRevision: 2 })
		);
		await expect
			.element(noneRight().getByRole('alert'))
			.toHaveTextContent('The album changed since this was shown. Look again.');
	});
});

describe('multi-copy labels and immediate join in the edition sheet', () => {
	it('distinguishes copies in the "Which copy?" dropdown by edition, track count, format, and sample track', async () => {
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
		render(EditionPlate, { copies: [copyOne, copyTwo], groupMbid: 'group-1' });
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
		h.plans['release-remaster'] = remasterPlan();
		h.choose.mockResolvedValue({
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
		});
		render(EditionPlate, {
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
});
