import { ADMIN, key, userScope } from '$lib/queries/keys';

type UserId = string | null | undefined;

// Each settings form reads the section as the signed-in admin saw it.
export const SettingsQueryKeyFactory = {
	feature: 'settings',
	section: (userId: UserId, name: string) => key(userScope(userId), 'settings', name),
	jellyfin: (userId: UserId) => key(userScope(userId), 'settings', 'jellyfin'),
	lyrics: (userId: UserId) => key(userScope(userId), 'settings', 'lyrics'),
	publicAddress: (userId: UserId) => key(userScope(userId), 'settings', 'public-address'),
	importFolderStatus: (userId: UserId) =>
		key(userScope(userId), 'settings', 'import-folder-status'),
	soundAnalysisStatus: (userId: UserId) =>
		key(userScope(userId), 'settings', 'sound-analysis-status'),
	unheldPreviewPrefix: (userId: UserId) =>
		key(userScope(userId), 'settings', 'retention', 'unheld-preview'),
	unheldPreview: (userId: UserId, days: number) =>
		key(userScope(userId), 'settings', 'retention', 'unheld-preview', days),
	cacheStats: (userId: UserId) => key(userScope(userId), 'admin', 'cache', 'stats'),
	apiKeys: () => key(ADMIN, 'api-keys', 'list')
};
