import { key, userScope } from '$lib/queries/keys';

type UserId = string | null | undefined;
export const LabelQueryKeyFactory = {
	feature: 'labels',
	releaseRoot: (userId: UserId) => key(userScope(userId), 'labels', 'releases'),
	preview: (userId: UserId, id: string) => key(userScope(userId), 'labels', 'preview', id),
	search: (userId: UserId, query: string) => key(userScope(userId), 'labels', 'search', query),
	detail: (userId: UserId, id: string) => key(userScope(userId), 'labels', 'detail', id),
	releases: (userId: UserId, id: string) => key(userScope(userId), 'labels', 'releases', id)
};
