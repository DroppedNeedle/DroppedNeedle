import { describe, expect, it } from 'vitest';

import type { LibraryManagementPlanItem } from '$lib/features/library-management/queries/types';
import { albumBlockers } from './singleAlbumBlockers';

function item(
	ordinal: number,
	fields: {
		eligibility?: string;
		code?: string | null;
		message?: string | null;
		action?: string;
		path?: string;
		blockers?: string[];
	}
): LibraryManagementPlanItem {
	const code = fields.code ?? null;
	return {
		ordinal,
		eligibility: fields.eligibility ?? 'blocked',
		source_relative_path: fields.path ?? `Artist/Album/0${ordinal} - Track.flac`,
		reason_code: code,
		reason:
			code && fields.message !== null
				? { code, message: fields.message ?? `${code} message`, action: fields.action ?? '' }
				: null,
		capability: { blockers: fields.blockers ?? [] },
		diff: {}
	} as unknown as LibraryManagementPlanItem;
}

describe('albumBlockers', () => {
	it('counts the files that stop an album apart from the ones that only wait with them', () => {
		const result = albumBlockers([
			item(1, { code: 'FILE_UNREADABLE', message: 'Could not read the tags.' }),
			item(2, { code: 'BUNDLE_BLOCKED' }),
			item(3, { code: 'BUNDLE_BLOCKED' }),
			item(4, { eligibility: 'eligible' })
		]);

		expect(result.primaryCount).toBe(1);
		expect(result.waitingCount).toBe(2);
		expect(result.groups.map((group) => group.code)).toEqual(['FILE_UNREADABLE']);
	});

	it('names the bundle hold when no file in view stops the album by itself', () => {
		const result = albumBlockers([
			item(1, { code: 'BUNDLE_BLOCKED' }),
			item(2, { code: 'BUNDLE_BLOCKED' })
		]);

		expect(result.primaryCount).toBe(2);
		expect(result.waitingCount).toBe(0);
		expect(result.groups).toHaveLength(1);
		expect(result.groups[0].code).toBe('BUNDLE_BLOCKED');
	});

	it('folds per-file reasons into one entry listing every file, and keeps distinct targets apart', () => {
		const unreadable = (path: string) =>
			`The file ${path} could not be read, so its tags are unknown.`;
		const tracks = [
			'Radiohead/In Rainbows/06 - Faust Arp.flac',
			'Radiohead/In Rainbows/07 - Reckoner.flac',
			'Radiohead/In Rainbows/08 - House of Cards.flac',
			'Radiohead/In Rainbows/09 - Jigsaw Falling Into Place.flac',
			'Radiohead/In Rainbows/10 - Videotape.flac'
		];
		const lrc = (name: string) =>
			`A file that travels with this album already exists at Radiohead/Albums/2007 - In Rainbows/${name}.lrc, and files are never overwritten.`;
		const result = albumBlockers([
			...tracks.map((path, index) =>
				item(index + 6, { code: 'FILE_UNREADABLE', message: unreadable(path), path })
			),
			item(1, {
				code: 'SIDECAR_COLLISION',
				message: lrc('01 - 15 Step'),
				path: 'Radiohead/In Rainbows/01 - 15 Step.flac'
			}),
			item(2, {
				code: 'SIDECAR_COLLISION',
				message: lrc('02 - Bodysnatchers'),
				path: 'Radiohead/In Rainbows/02 - Bodysnatchers.flac'
			})
		]);

		expect(result.primaryCount).toBe(7);
		expect(result.groups).toEqual([
			expect.objectContaining({ code: 'FILE_UNREADABLE', message: null, paths: tracks }),
			expect.objectContaining({
				code: 'SIDECAR_COLLISION',
				message: lrc('01 - 15 Step'),
				paths: ['Radiohead/In Rainbows/01 - 15 Step.flac']
			}),
			expect.objectContaining({
				code: 'SIDECAR_COLLISION',
				message: lrc('02 - Bodysnatchers'),
				paths: ['Radiohead/In Rainbows/02 - Bodysnatchers.flac']
			})
		]);
	});

	it("keeps a lone file's own sentence, which already names it", () => {
		const path = 'Radiohead/In Rainbows/06 - Faust Arp.flac';
		const message = `The file ${path} could not be read, so its tags are unknown.`;
		const result = albumBlockers([item(6, { code: 'FILE_UNREADABLE', message, path })]);

		expect(result.groups).toEqual([
			expect.objectContaining({ code: 'FILE_UNREADABLE', message, paths: [] })
		]);
	});

	it('drops a capability blocker that repeats the reason, and keeps one that adds something', () => {
		const result = albumBlockers([
			item(1, {
				code: 'PATH_COLLISION_DIFFERENT',
				message: 'A different file is already at that path.',
				blockers: [
					'A different file is already at that path.',
					'PATH_COLLISION_DIFFERENT',
					'Destination folder is read-only'
				]
			})
		]);

		expect(result.groups.map((group) => group.message ?? group.label)).toEqual([
			'A different file is already at that path.',
			'Destination folder is read-only'
		]);
	});
});
