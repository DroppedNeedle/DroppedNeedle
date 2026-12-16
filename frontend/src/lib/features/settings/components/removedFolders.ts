// Library folders taken out of Settings whose tracks the catalog still
// holds, from the two reads that know of them, one entry per folder.

export interface RemovedFolder {
	root_id: string;
	path: string | null;
	indexed_track_count: number;
	restorable: boolean;
	overlapping_root_label: string | null;
}

interface Restorable {
	root_id: string;
	path: string;
}

export function removedFolders(
	removed: readonly RemovedFolder[],
	restorable: readonly Restorable[]
): RemovedFolder[] {
	const byId = new Map<string, RemovedFolder>();
	for (const root of removed) {
		byId.set(root.root_id, {
			root_id: root.root_id,
			path: root.path,
			indexed_track_count: root.indexed_track_count,
			restorable: root.restorable,
			overlapping_root_label: root.overlapping_root_label
		});
	}
	for (const root of restorable) {
		const existing = byId.get(root.root_id);
		if (existing) {
			existing.restorable = true;
			if (!existing.path) existing.path = root.path;
		} else {
			byId.set(root.root_id, {
				root_id: root.root_id,
				path: root.path,
				indexed_track_count: 0,
				restorable: true,
				overlapping_root_label: null
			});
		}
	}
	return [...byId.values()].sort((a, b) => a.root_id.localeCompare(b.root_id));
}
