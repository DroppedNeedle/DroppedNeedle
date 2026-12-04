// A person's playlist folders as a tree, worked out from the flat lists
// the server gives: folders name their parent, placements their folder.
// Siblings keep the person's order, then go by name.

export interface FolderLike {
	id: string;
	name: string;
	parent_id?: string | null;
	sort_order?: number | null;
}

export interface PlacementLike {
	playlist_id: string;
	folder_id?: string | null;
	sort_order?: number | null;
}

function bySortOrder<T extends { sort_order?: number | null }>(
	name: (item: T) => string
): (a: T, b: T) => number {
	return (a, b) => {
		const left = a.sort_order ?? Number.POSITIVE_INFINITY;
		const right = b.sort_order ?? Number.POSITIVE_INFINITY;
		if (left !== right) return left < right ? -1 : 1;
		return name(a).localeCompare(name(b), undefined, { sensitivity: 'base' });
	};
}

/** The folders directly in `parent` (the top when null), in order. */
export function childFolders<F extends FolderLike>(folders: F[], parent: string | null): F[] {
	return folders
		.filter((folder) => (folder.parent_id ?? null) === parent)
		.sort(bySortOrder((folder) => folder.name));
}

/** The ids of the playlists filed in `folder`, in order. */
export function filedIn(placements: PlacementLike[], folder: string): string[] {
	return placements
		.filter((placement) => placement.folder_id === folder)
		.sort(bySortOrder((placement) => placement.playlist_id))
		.map((placement) => placement.playlist_id);
}

/** Playlists filed in a folder and not also at the top: the top leaves them out. */
export function filedAway(placements: PlacementLike[]): Set<string> {
	const atTop = new Set(
		placements.filter((placement) => !placement.folder_id).map((p) => p.playlist_id)
	);
	return new Set(
		placements
			.filter((placement) => placement.folder_id && !atTop.has(placement.playlist_id))
			.map((placement) => placement.playlist_id)
	);
}

/** The folders from the top down to `id`, ending with it; empty when unknown. */
export function trail<F extends FolderLike>(folders: F[], id: string | null): F[] {
	const byId = new Map(folders.map((folder) => [folder.id, folder]));
	const path: F[] = [];
	for (let at = id ? byId.get(id) : undefined; at; at = byId.get(at.parent_id ?? '')) {
		if (path.includes(at)) break;
		path.unshift(at);
	}
	return path;
}

/** Whether folder `id` is `ancestor` or sits somewhere inside it. */
export function holds<F extends FolderLike>(folders: F[], ancestor: string, id: string): boolean {
	return trail(folders, id).some((folder) => folder.id === ancestor);
}

/** Every folder with its full path ("Trips / Summer"), in tree order. */
export function folderPaths<F extends FolderLike>(folders: F[]): { id: string; path: string }[] {
	const out: { id: string; path: string }[] = [];
	const walk = (parent: string | null, prefix: string, seen: Set<string>) => {
		for (const folder of childFolders(folders, parent)) {
			if (seen.has(folder.id)) continue;
			const path = prefix ? `${prefix} / ${folder.name}` : folder.name;
			out.push({ id: folder.id, path });
			walk(folder.id, path, new Set([...seen, folder.id]));
		}
	};
	walk(null, '', new Set());
	return out;
}
