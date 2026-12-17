import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import type { LibraryManagementTagEditorContext } from '$lib/features/library-management/queries/types';
import type { TrackView } from '$lib/features/library/queries/types';

const { mockSave, mockUndo, mockFetchOp, mockQuery, mockToast, mockGoto, mockRememberToken } =
	vi.hoisted(() => ({
		mockSave: vi.fn(),
		mockUndo: vi.fn(),
		mockFetchOp: vi.fn(),
		mockQuery: vi.fn(),
		mockToast: vi.fn(),
		mockGoto: vi.fn(),
		mockRememberToken: vi.fn()
	}));

vi.mock('$app/navigation', () => ({ goto: (...args: unknown[]) => mockGoto(...args) }));
vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: { isAdmin: true, user: { id: 'admin-1' } },
	LAST_USER_ID_KEY: 'msr:last_user_id'
}));
vi.mock('$lib/stores/toast', () => ({
	toastStore: { show: (...args: unknown[]) => mockToast(...args) }
}));
vi.mock('$lib/features/library-management/queries/LibraryManagementPreviewTokens', () => ({
	rememberLibraryManagementPreviewToken: (...args: unknown[]) => mockRememberToken(...args)
}));
vi.mock('$lib/features/library-management/queries/LibraryManagementQueries.svelte', () => ({
	getLibraryManagementTagEditorQuery: (...args: unknown[]) => mockQuery(...args),
	fetchLibraryManagementOperation: (...args: unknown[]) => mockFetchOp(...args)
}));
vi.mock('$lib/features/library-management/queries/LibraryManagementMutations.svelte', () => ({
	createLibraryManagementTagEditMutation: () => ({
		mutateAsync: mockSave,
		isPending: false
	}),
	createUndoLibraryManagementOperationMutation: () => ({
		mutateAsync: mockUndo,
		isPending: false
	})
}));
vi.mock('$lib/utils/uuid', () => ({ createUuid: () => 'edit-key-1' }));

import TagEditor from './TagEditor.svelte';

const track: TrackView = {
	id: 'track-1',
	title: 'Airbag',
	album_id: 'album-1',
	album_title: 'OK Computer',
	artist_id: 'artist-1',
	artist_name: 'Radiohead',
	album_artist_id: 'artist-1',
	album_artist_name: 'Radiohead',
	recording_mbid: 'rec-1',
	release_group_mbid: 'rg-1',
	artist_mbid: null,
	album_artist_mbid: null,
	disc_number: 1,
	track_number: 1,
	year: 1997,
	genre: 'Rock',
	duration_seconds: 260,
	format: 'flac',
	bit_rate: 900,
	sample_rate: 44100,
	bit_depth: 16,
	channels: 2,
	file_size_bytes: 1048576,
	date_added: 1,
	cover_available: false,
	art_missing: false,
	favorite: false,
	place: 'yours',
	row_revision: 1
};

const context = (
	acceptedIdentity = true,
	localTags = !acceptedIdentity
): LibraryManagementTagEditorContext => ({
	local_track_id: 'track-1',
	local_album_id: 'album-1',
	root_id: 'root-1',
	profile_id: 'profile-1',
	profile_name: 'Picard-style Organizer',
	settings_revision: 'settings-1',
	policy_revision: 'policy-1',
	track_revision: 3,
	album_revision: 5,
	accepted_identity: acceptedIdentity,
	local_tags: localTags,
	identity_reason: acceptedIdentity ? null : 'TRACK_NOT_MAPPED',
	fields: [
		{
			field_name: 'title',
			scope: 'track',
			cardinality: 'string',
			current_value: 'Airbag',
			override_id: null,
			override_mode: null,
			override_row_revision: null
		},
		{
			field_name: 'artist',
			scope: 'track',
			cardinality: 'ordered_strings',
			current_value: ['Radiohead'],
			override_id: null,
			override_mode: null,
			override_row_revision: null
		},
		{
			field_name: 'album',
			scope: 'album',
			cardinality: 'string',
			current_value: 'OK Computer',
			override_id: 'override-album',
			override_mode: 'replace',
			override_row_revision: 2
		},
		{
			field_name: 'genre',
			scope: 'track',
			cardinality: 'ordered_strings',
			current_value: ['Rock', 'Alternative'],
			override_id: null,
			override_mode: null,
			override_row_revision: null
		},
		{
			field_name: 'composer',
			scope: 'track',
			cardinality: 'ordered_strings',
			current_value: [],
			override_id: null,
			override_mode: null,
			override_row_revision: null
		}
	]
});

async function renderEditor() {
	return await render(TagEditor, { track, open: true });
}

describe('TagEditor.svelte', () => {
	beforeEach(() => {
		mockSave.mockReset();
		mockSave.mockResolvedValue({
			job_id: 'tag-edit-1',
			preview_token: 'secret-token',
			created_at: 1,
			expires_at: 2,
			existing: false,
			operation_row_revision: 4,
			state: 'queued'
		});
		mockUndo.mockReset();
		mockUndo.mockResolvedValue({ status: 'applied', bundle_count: 1 });
		mockFetchOp.mockReset();
		mockFetchOp.mockResolvedValue({
			job_id: 'tag-edit-1',
			state: 'succeeded',
			operation_row_revision: 11,
			succeeded_count: 1
		});
		mockToast.mockReset();
		mockGoto.mockReset();
		mockRememberToken.mockReset();
		mockQuery.mockReset();
		mockQuery.mockReturnValue({ data: context(), isPending: false, isError: false });
	});

	it('defaults to a local override and fetches live completed revision before Undo', async () => {
		await renderEditor();
		await expect.element(page.getByRole('heading', { name: 'Edit tags for Airbag' })).toHaveFocus();
		await expect
			.element(page.getByRole('button', { name: /Save as local override/ }))
			.toHaveAttribute('aria-pressed', 'true');
		await expect
			.element(page.getByRole('button', { name: /Write once/ }))
			.toHaveAttribute('aria-pressed', 'false');

		await page.getByRole('textbox', { name: /Artist/ }).fill('Radiohead\nThom Yorke');
		await page.getByRole('textbox', { name: /Genre/ }).fill('Rock\nArt Rock');
		await page.getByRole('button', { name: 'Save 2 changes' }).click();

		expect(mockSave).toHaveBeenCalledWith({
			local_track_id: 'track-1',
			mode: 'save_override',
			expected_settings_revision: 'settings-1',
			expected_policy_revision: 'policy-1',
			fields: [
				{ field_name: 'artist', value: ['Radiohead', 'Thom Yorke'] },
				{ field_name: 'genre', value: ['Rock', 'Art Rock'] }
			],
			apply_immediately: true,
			idempotency_key: 'edit-key-1'
		});
		expect(mockToast).toHaveBeenCalledWith(
			expect.objectContaining({
				message: 'Saving 2 tag changes.',
				type: 'success',
				action: expect.objectContaining({ label: 'Undo' })
			})
		);

		const toastArg = mockToast.mock.calls[0]?.[0] as { action: { run: () => void } };
		toastArg.action.run();
		await vi.waitFor(() => {
			expect(mockFetchOp).toHaveBeenCalledWith('tag-edit-1');
			expect(mockUndo).toHaveBeenCalledWith({
				jobId: 'tag-edit-1',
				request: {
					expected_operation_row_revision: 11,
					idempotency_key: 'edit-key-1',
					mode: 'direct'
				}
			});
		});
	});

	it('opens MixedUndoSheet when tag-edit Undo returns needs_review', async () => {
		mockUndo.mockResolvedValueOnce({
			status: 'needs_review',
			blocked_bundles: [
				{
					bundle_ordinal: 1,
					local_album_id: 'album-1',
					album_title: 'OK Computer',
					artist_name: 'Radiohead',
					reason_detail: 'Changed outside DroppedNeedle'
				}
			],
			clean_bundles: []
		});
		await renderEditor();
		await page.getByRole('textbox', { name: /Title/ }).fill('Airbag (Live)');
		await page.getByRole('button', { name: 'Save 1 change' }).click();

		const toastArg = mockToast.mock.calls[0]?.[0] as { action: { run: () => void } };
		toastArg.action.run();
		await expect.element(page.getByText('OK Computer')).toBeVisible();
	});

	it('reports info toast instead of calling undo when a tag edit wrote no files', async () => {
		mockFetchOp.mockResolvedValueOnce({
			job_id: 'tag-edit-1',
			state: 'succeeded',
			operation_row_revision: 5,
			succeeded_count: 0
		});
		await renderEditor();
		await page.getByRole('textbox', { name: /Title/ }).fill('Airbag (Same)');
		await page.getByRole('button', { name: 'Save 1 change' }).click();

		const toastArg = mockToast.mock.calls[0]?.[0] as { action: { run: () => void } };
		toastArg.action.run();
		await vi.waitFor(() => {
			expect(mockToast).toHaveBeenCalledWith({
				message: 'No file changes to undo.',
				type: 'info'
			});
		});
		expect(mockUndo).not.toHaveBeenCalled();
	});

	it('never preselects override resets and warns when album scope expands', async () => {
		await renderEditor();
		await page.getByRole('button', { name: /Reset to MusicBrainz values/ }).click();
		const albumOverride = page.getByRole('checkbox', { name: /Album/ });
		await expect.element(albumOverride).not.toBeChecked();
		await expect.element(page.getByRole('button', { name: /Save changes/ })).toBeDisabled();

		await albumOverride.click();
		await expect.element(page.getByText(/apply to every track in this album/)).toBeVisible();
		await page.getByRole('button', { name: 'Save 1 change' }).click();
		expect(mockSave).toHaveBeenCalledWith(
			expect.objectContaining({
				mode: 'reset_canonical',
				apply_immediately: true,
				fields: [{ field_name: 'album' }]
			})
		);
	});

	it('allows editing unmatched local-tag files and hides Reset to MusicBrainz values', async () => {
		mockQuery.mockReturnValue({ data: context(false, true), isPending: false, isError: false });
		await renderEditor();
		await expect.element(page.getByText(/Editing this file's local tags directly/)).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /Reset to MusicBrainz values/ }))
			.not.toBeInTheDocument();

		await page.getByRole('textbox', { name: /Title/ }).fill('Airbag (Demo)');
		await page.getByRole('button', { name: 'Save 1 change' }).click();
		expect(mockSave).toHaveBeenCalledWith(
			expect.objectContaining({
				mode: 'save_override',
				apply_immediately: true,
				fields: [{ field_name: 'title', value: 'Airbag (Demo)' }]
			})
		);
	});

	it('blocks saving when neither accepted identity nor local tags are available', async () => {
		mockQuery.mockReturnValue({ data: context(false, false), isPending: false, isError: false });
		await renderEditor();
		await expect.element(page.getByText(/Tags cannot be edited for this file/)).toBeVisible();
		await expect.element(page.getByRole('button', { name: /Save changes/ })).toBeDisabled();
	});
});
