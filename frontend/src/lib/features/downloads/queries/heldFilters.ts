export interface HeldListFilters {
	releaseGroupMbid?: string;
	taskId?: string;
	entryId?: number;
	all?: boolean;
	limit?: number;
	cursor?: string;
}

export function heldListQuery(filters: HeldListFilters) {
	return {
		release_group_mbid: filters.releaseGroupMbid || undefined,
		task_id: filters.taskId || undefined,
		entry_id: filters.entryId,
		all: filters.all || undefined,
		limit: filters.limit,
		cursor: filters.cursor || undefined
	};
}

/** A positive held entry id from a `?held=<id>` deep link, or undefined. */
export function parseHeldEntryId(raw: string | null | undefined): number | undefined {
	if (!raw || !/^[1-9]\d*$/.test(raw)) return undefined;
	const id = Number(raw);
	return Number.isSafeInteger(id) ? id : undefined;
}
