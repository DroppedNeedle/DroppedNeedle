export interface HeldListFilters {
	releaseGroupMbid?: string;
	taskId?: string;
	all?: boolean;
	limit?: number;
	cursor?: string;
}

export function heldListQuery(filters: HeldListFilters) {
	return {
		release_group_mbid: filters.releaseGroupMbid || undefined,
		task_id: filters.taskId || undefined,
		all: filters.all || undefined,
		limit: filters.limit,
		cursor: filters.cursor || undefined
	};
}
