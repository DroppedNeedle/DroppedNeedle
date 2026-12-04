import { describe, expect, it } from 'vitest';
import { childFolders, filedAway, filedIn, folderPaths, holds, trail } from './folderTree';

const folders = [
	{ id: 'b', name: 'Summer', parent_id: 'a', sort_order: 2 },
	{ id: 'a', name: 'Trips', parent_id: null, sort_order: 1 },
	{ id: 'c', name: 'Autumn', parent_id: 'a', sort_order: null },
	{ id: 'd', name: 'Work', parent_id: null, sort_order: 1 }
];

describe('folderTree', () => {
	it('orders siblings by the person, then by name', () => {
		expect(childFolders(folders, null).map((f) => f.id)).toEqual(['a', 'd']);
		expect(childFolders(folders, 'a').map((f) => f.id)).toEqual(['b', 'c']);
	});

	it('names each folder by its whole path, in tree order', () => {
		expect(folderPaths(folders)).toEqual([
			{ id: 'a', path: 'Trips' },
			{ id: 'b', path: 'Trips / Summer' },
			{ id: 'c', path: 'Trips / Autumn' },
			{ id: 'd', path: 'Work' }
		]);
	});

	it('walks from the top down to a folder', () => {
		expect(trail(folders, 'b').map((f) => f.name)).toEqual(['Trips', 'Summer']);
		expect(trail(folders, null)).toEqual([]);
	});

	it('knows which folders a folder holds, so it never moves into one', () => {
		expect(holds(folders, 'a', 'a')).toBe(true);
		expect(holds(folders, 'a', 'b')).toBe(true);
		expect(holds(folders, 'b', 'a')).toBe(false);
		expect(holds(folders, 'a', 'd')).toBe(false);
	});

	it('leaves a playlist off the top only while no placement keeps it there', () => {
		const placements = [
			{ playlist_id: 'p1', folder_id: 'a', sort_order: 2 },
			{ playlist_id: 'p2', folder_id: 'a', sort_order: 1 },
			{ playlist_id: 'p2', folder_id: null, sort_order: 1 }
		];
		expect(filedIn(placements, 'a')).toEqual(['p2', 'p1']);
		expect([...filedAway(placements)]).toEqual(['p1']);
	});
});
