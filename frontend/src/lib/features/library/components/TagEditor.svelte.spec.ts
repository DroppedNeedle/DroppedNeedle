import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { makeTrack, signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { toastStore } from '$lib/stores/toast';
import type { TrackView } from '$lib/features/library/queries/types';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/utils/uuid', () => ({ createUuid: () => 'edit-key-1' }));

import TagEditor from './TagEditor.svelte';

const track: TrackView = makeTrack({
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
	year: 1997,
	genre: 'Rock',
	duration_seconds: 260,
	bit_rate: 900,
	sample_rate: 44100,
	bit_depth: 16,
	channels: 2,
	file_size_bytes: 1048576,
	art_missing: false
});

function editorContext(
	acceptedIdentity = true,
	localTags = !acceptedIdentity
): RouteData<'GET /api/v3/library/management/tracks/{track_id}/tag-editor'> {
	return {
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
	} as unknown as RouteData<'GET /api/v3/library/management/tracks/{track_id}/tag-editor'>;
}

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/library/management/tracks/{track_id}/tag-editor': editorContext(),
		'POST /api/v3/library/management/tag-edits': {
			job_id: 'tag-edit-1',
			preview_token: 'secret-token',
			created_at: 1,
			expires_at: 2,
			existing: false,
			operation_row_revision: 4,
			state: 'queued'
		} as unknown as RouteData<'POST /api/v3/library/management/tag-edits'>,
		'GET /api/v3/library/management/operations/{job_id}': {
			job_id: 'tag-edit-1',
			state: 'succeeded',
			operation_row_revision: 11,
			succeeded_count: 1
		} as unknown as RouteData<'GET /api/v3/library/management/operations/{job_id}'>,
		'POST /api/v3/library/management/operations/{job_id}/undo': {
			status: 'applied',
			bundle_count: 1
		} as unknown as RouteData<'POST /api/v3/library/management/operations/{job_id}/undo'>,
		...overrides
	});
}

beforeEach(() => {
	sessionStorage.clear();
	signInAs('admin', { id: 'admin-1' });
});

describe('TagEditor.svelte', () => {
	it('defaults to a local override and fetches live completed revision before Undo', async () => {
		const api = serve();
		const toastSpy = vi.spyOn(toastStore, 'show');
		try {
			await renderWithQuery(TagEditor, { track, open: true });
			await expect
				.element(page.getByRole('heading', { name: 'Edit tags for Airbag' }))
				.toHaveFocus();
			await expect
				.element(page.getByRole('button', { name: /Save as local override/ }))
				.toHaveAttribute('aria-pressed', 'true');
			await expect
				.element(page.getByRole('button', { name: /Write once/ }))
				.toHaveAttribute('aria-pressed', 'false');

			await page.getByRole('textbox', { name: /Artist/ }).fill('Radiohead\nThom Yorke');
			await page.getByRole('textbox', { name: /Genre/ }).fill('Rock\nArt Rock');
			await page.getByRole('button', { name: 'Save 2 changes' }).click();

			const saveRoute = 'POST /api/v3/library/management/tag-edits' as const;
			await expect.poll(() => api.calls(saveRoute).length).toBe(1);
			expect(api.calls(saveRoute)[0]?.body).toEqual({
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
			expect(toastSpy).toHaveBeenCalledWith(
				expect.objectContaining({
					message: 'Saving 2 tag changes.',
					type: 'success',
					action: expect.objectContaining({ label: 'Undo' })
				})
			);

			const toastArg = toastSpy.mock.calls[0]?.[0] as { action: { run: () => void } };
			toastArg.action.run();

			const opRoute = 'GET /api/v3/library/management/operations/{job_id}' as const;
			const undoRoute = 'POST /api/v3/library/management/operations/{job_id}/undo' as const;
			await expect.poll(() => api.calls(undoRoute).length).toBe(1);
			expect(api.calls(opRoute)[0]?.params).toEqual({ job_id: 'tag-edit-1' });
			expect(api.calls(undoRoute)[0]?.params).toEqual({ job_id: 'tag-edit-1' });
			expect(api.calls(undoRoute)[0]?.body).toEqual({
				expected_operation_row_revision: 11,
				idempotency_key: 'edit-key-1',
				mode: 'direct'
			});
		} finally {
			toastSpy.mockRestore();
		}
	});

	it('opens MixedUndoSheet when tag-edit Undo returns needs_review', async () => {
		serve({
			'POST /api/v3/library/management/operations/{job_id}/undo': {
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
			} as unknown as RouteData<'POST /api/v3/library/management/operations/{job_id}/undo'>
		});
		const toastSpy = vi.spyOn(toastStore, 'show');
		try {
			await renderWithQuery(TagEditor, { track, open: true });
			await page.getByRole('textbox', { name: /Title/ }).fill('Airbag (Live)');
			await page.getByRole('button', { name: 'Save 1 change' }).click();
			await expect.poll(() => toastSpy.mock.calls.length).toBeGreaterThan(0);

			const toastArg = toastSpy.mock.calls[0]?.[0] as { action: { run: () => void } };
			toastArg.action.run();
			await expect.element(page.getByText('OK Computer')).toBeVisible();
		} finally {
			toastSpy.mockRestore();
		}
	});

	it('reports info toast instead of calling undo when a tag edit wrote no files', async () => {
		const api = serve({
			'GET /api/v3/library/management/operations/{job_id}': {
				job_id: 'tag-edit-1',
				state: 'succeeded',
				operation_row_revision: 5,
				succeeded_count: 0
			} as unknown as RouteData<'GET /api/v3/library/management/operations/{job_id}'>
		});
		const toastSpy = vi.spyOn(toastStore, 'show');
		try {
			await renderWithQuery(TagEditor, { track, open: true });
			await page.getByRole('textbox', { name: /Title/ }).fill('Airbag (Same)');
			await page.getByRole('button', { name: 'Save 1 change' }).click();
			await expect.poll(() => toastSpy.mock.calls.length).toBeGreaterThan(0);

			const toastArg = toastSpy.mock.calls[0]?.[0] as { action: { run: () => void } };
			toastArg.action.run();
			await expect
				.poll(() => toastSpy.mock.calls.some(([arg]) => arg.message === 'No file changes to undo.'))
				.toBe(true);
			expect(api.calls('POST /api/v3/library/management/operations/{job_id}/undo')).toHaveLength(0);
		} finally {
			toastSpy.mockRestore();
		}
	});

	it('never preselects override resets and warns when album scope expands', async () => {
		const api = serve();
		await renderWithQuery(TagEditor, { track, open: true });
		await page.getByRole('button', { name: /Reset to MusicBrainz values/ }).click();
		const albumOverride = page.getByRole('checkbox', { name: /Album/ });
		await expect.element(albumOverride).not.toBeChecked();
		await expect.element(page.getByRole('button', { name: /Save changes/ })).toBeDisabled();

		await albumOverride.click();
		await expect.element(page.getByText(/apply to every track in this album/)).toBeVisible();
		await page.getByRole('button', { name: 'Save 1 change' }).click();

		const saveRoute = 'POST /api/v3/library/management/tag-edits' as const;
		await expect.poll(() => api.calls(saveRoute).length).toBe(1);
		expect(api.calls(saveRoute)[0]?.body).toMatchObject({
			mode: 'reset_canonical',
			apply_immediately: true,
			fields: [{ field_name: 'album' }]
		});
	});

	it('allows editing unmatched local-tag files and hides Reset to MusicBrainz values', async () => {
		const api = serve({
			'GET /api/v3/library/management/tracks/{track_id}/tag-editor': editorContext(false, true)
		});
		await renderWithQuery(TagEditor, { track, open: true });
		await expect.element(page.getByText(/Editing this file's local tags directly/)).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /Reset to MusicBrainz values/ }))
			.not.toBeInTheDocument();

		await page.getByRole('textbox', { name: /Title/ }).fill('Airbag (Demo)');
		await page.getByRole('button', { name: 'Save 1 change' }).click();

		const saveRoute = 'POST /api/v3/library/management/tag-edits' as const;
		await expect.poll(() => api.calls(saveRoute).length).toBe(1);
		expect(api.calls(saveRoute)[0]?.body).toMatchObject({
			mode: 'save_override',
			apply_immediately: true,
			fields: [{ field_name: 'title', value: 'Airbag (Demo)' }]
		});
	});

	it('saves an edited number field', async () => {
		const context = editorContext();
		context.fields.push({
			field_name: 'track_number',
			scope: 'track',
			cardinality: 'integer',
			current_value: 1,
			override_id: null,
			override_mode: null,
			override_row_revision: null
		});
		const api = serve({
			'GET /api/v3/library/management/tracks/{track_id}/tag-editor': context
		});
		await renderWithQuery(TagEditor, { track, open: true });

		const trackNumber = page.getByRole('spinbutton', { name: /Track Number/ });
		await trackNumber.fill('7');
		await page.getByRole('button', { name: 'Save 1 change' }).click();

		const saveRoute = 'POST /api/v3/library/management/tag-edits' as const;
		await expect.poll(() => api.calls(saveRoute).length).toBe(1);
		expect(api.calls(saveRoute)[0]?.body).toMatchObject({
			fields: [{ field_name: 'track_number', value: 7 }]
		});
	});

	it('sends a cleared number field as null', async () => {
		const context = editorContext();
		context.fields.push({
			field_name: 'track_number',
			scope: 'track',
			cardinality: 'integer',
			current_value: 1,
			override_id: null,
			override_mode: null,
			override_row_revision: null
		});
		const api = serve({
			'GET /api/v3/library/management/tracks/{track_id}/tag-editor': context
		});
		await renderWithQuery(TagEditor, { track, open: true });

		const trackNumber = page.getByRole('spinbutton', { name: /Track Number/ });
		await trackNumber.fill('');
		await page.getByRole('button', { name: 'Save 1 change' }).click();

		const saveRoute = 'POST /api/v3/library/management/tag-edits' as const;
		await expect.poll(() => api.calls(saveRoute).length).toBe(1);
		expect(api.calls(saveRoute)[0]?.body).toMatchObject({
			fields: [{ field_name: 'track_number', value: null }]
		});
	});

	it('drops the change when the old number is typed back', async () => {
		const context = editorContext();
		context.fields.push({
			field_name: 'track_number',
			scope: 'track',
			cardinality: 'integer',
			current_value: 1,
			override_id: null,
			override_mode: null,
			override_row_revision: null
		});
		serve({
			'GET /api/v3/library/management/tracks/{track_id}/tag-editor': context
		});
		await renderWithQuery(TagEditor, { track, open: true });

		const trackNumber = page.getByRole('spinbutton', { name: /Track Number/ });
		await trackNumber.fill('7');
		await expect.element(page.getByRole('button', { name: 'Save 1 change' })).toBeEnabled();
		await trackNumber.fill('1');
		await expect.element(page.getByRole('button', { name: /Save changes/ })).toBeDisabled();
	});

	it('blocks saving when neither accepted identity nor local tags are available', async () => {
		serve({
			'GET /api/v3/library/management/tracks/{track_id}/tag-editor': editorContext(false, false)
		});
		await renderWithQuery(TagEditor, { track, open: true });
		await expect.element(page.getByText(/Tags cannot be edited for this file/)).toBeVisible();
		await expect.element(page.getByRole('button', { name: /Save changes/ })).toBeDisabled();
	});

	it('confirms before discarding unsaved tag edits on close', async () => {
		serve();
		await renderWithQuery(TagEditor, { track, open: true });
		await page.getByRole('textbox', { name: /Title/ }).fill('Airbag (Unsaved)');

		await page.getByRole('button', { name: 'Cancel' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Discard unsaved tag edits?' }))
			.toBeVisible();

		await page.getByRole('button', { name: 'Keep editing' }).click();
		await expect.element(page.getByRole('heading', { name: 'Edit tags for Airbag' })).toBeVisible();
		await expect
			.element(page.getByRole('textbox', { name: /Title/ }))
			.toHaveValue('Airbag (Unsaved)');

		await page.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Discard', exact: true }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Edit tags for Airbag' }))
			.not.toBeInTheDocument();
	});

	it('shows an inline mono diff count and expandable old -> new slip for track and album edits', async () => {
		serve();
		const first = await renderWithQuery(TagEditor, { track, open: true, albumTrackCount: 12 });

		// Track-scoped edits report exact 1-track count and expandable old -> new pairs.
		await page.getByRole('textbox', { name: /Artist/ }).fill('Radiohead\nThom Yorke');
		await page.getByRole('textbox', { name: /Genre/ }).fill('Rock\nArt Rock');
		await expect.element(page.getByText('2 tags changed on 1 track')).toBeVisible();

		await page.getByRole('button', { name: 'Review diff' }).click();
		await expect
			.element(page.getByText(/Artist:\s*Radiohead\s*->\s*Radiohead, Thom Yorke/))
			.toBeVisible();
		await expect
			.element(page.getByText(/Genre:\s*Rock, Alternative\s*->\s*Rock, Art Rock/))
			.toBeVisible();

		// Editing an album-scoped field expands count to the real albumTrackCount.
		await page.getByRole('textbox', { name: /^Album$/ }).fill('OK Computer (OKNOTOK)');
		await expect.element(page.getByText('3 tags changed on 12 files')).toBeVisible();
		await expect
			.element(page.getByText(/Album:\s*OK Computer\s*->\s*OK Computer \(OKNOTOK\)/))
			.toBeVisible();

		// Switching to reset mode reports exact override count and MusicBrainz target.
		await page.getByRole('button', { name: /Reset to MusicBrainz values/ }).click();
		await page.getByRole('checkbox', { name: /Album/ }).click();
		await expect.element(page.getByText('1 override reset on 12 files')).toBeVisible();
		await expect
			.element(page.getByText(/Album:\s*OK Computer\s*->\s*MusicBrainz value/))
			.toBeVisible();

		first.unmount();

		// Without a caller-supplied albumTrackCount, album edits stay honest without inventing a number.
		await renderWithQuery(TagEditor, { track, open: true });
		await page.getByRole('textbox', { name: /^Album$/ }).fill('OK Computer (2017)');
		await expect.element(page.getByText('1 tag changed across this album')).toBeVisible();
	});
});
