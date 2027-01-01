import { ADMIN, key, userScope } from '$lib/queries/keys';
import type {
	GenreCleanupAlbumsParams,
	LibraryManagementHistoryParams,
	LibraryManagementPlanAlbumParams,
	LibraryManagementPlanItemParams,
	ManagementItemScope
} from './types';

const normalizedHistory = (params: LibraryManagementHistoryParams) => ({
	limit: params.limit ?? 50,
	origin: params.origin ?? null,
	profileId: params.profileId ?? null,
	rootId: params.rootId ?? null,
	state: params.state ?? null,
	mode: params.mode ?? null,
	createdFrom: params.createdFrom ?? null,
	createdTo: params.createdTo ?? null
});

const normalizedItems = (params: LibraryManagementPlanItemParams) => ({
	limit: params.limit ?? 100,
	eligibility: params.eligibility ?? null,
	reasonCode: params.reasonCode ?? null,
	rootId: params.rootId ?? null,
	artistId: params.artistId ?? null,
	albumId: params.albumId ?? null,
	audioFormat: params.audioFormat ?? null,
	changeKind: params.changeKind ?? null,
	scope: params.scope ?? null
});

const normalizedAlbums = (params: LibraryManagementPlanAlbumParams) => ({
	limit: params.limit ?? 50,
	afterBundleOrdinal: params.afterBundleOrdinal ?? null,
	bucket: params.bucket ?? null,
	risk: params.risk ?? null,
	rootId: params.rootId ?? null,
	changeKind: params.changeKind ?? null,
	search: params.search?.trim() || null
});

type UserId = string | null | undefined;

export const LibraryManagementQueryKeyFactory = {
	user: (userId: UserId) => key(userScope(userId), 'library-management'),
	overview: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'overview'] as const,
	sampleReceipt: (userId: UserId, fingerprint: string) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'sample-receipt', fingerprint] as const,
	scriptPreview: (kind: string, source: string) =>
		key(ADMIN, 'library-management', 'script-preview', kind, source),
	namingRulesPreview: (fingerprint: string) =>
		key(ADMIN, 'library-management', 'naming-rules-preview', fingerprint),
	settings: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'settings'] as const,
	drift: (userId: UserId, fingerprint: string) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'drift', fingerprint] as const,
	profile: (userId: UserId, profileId: string) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'profiles', profileId] as const,
	presetDiff: (userId: UserId, profileId: string) =>
		[...LibraryManagementQueryKeyFactory.profile(userId, profileId), 'preset-diff'] as const,
	tagEditor: (userId: UserId, trackId: string) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'tag-editor', trackId] as const,
	previewsPrefix: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'previews'] as const,
	preview: (userId: UserId, jobId: string) =>
		[...LibraryManagementQueryKeyFactory.previewsPrefix(userId), jobId] as const,
	previewItems: (userId: UserId, jobId: string, params: LibraryManagementPlanItemParams) =>
		[
			...LibraryManagementQueryKeyFactory.preview(userId, jobId),
			'items',
			normalizedItems(params)
		] as const,
	previewAlbums: (userId: UserId, jobId: string, params: LibraryManagementPlanAlbumParams) =>
		[
			...LibraryManagementQueryKeyFactory.preview(userId, jobId),
			'albums',
			normalizedAlbums(params)
		] as const,
	activationPreview: (userId: UserId, jobId: string) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'activation-previews', jobId] as const,
	activationHealth: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'activation-health'] as const,
	placement: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'placement'] as const,
	operationsPrefix: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'operations'] as const,
	operations: (userId: UserId, params: LibraryManagementHistoryParams) =>
		[
			...LibraryManagementQueryKeyFactory.operationsPrefix(userId),
			'history',
			normalizedHistory(params)
		] as const,
	operation: (userId: UserId, jobId: string) =>
		[...LibraryManagementQueryKeyFactory.operationsPrefix(userId), jobId] as const,
	operationResults: (
		userId: UserId,
		jobId: string,
		limit: number,
		scope: ManagementItemScope | undefined,
		failed: boolean
	) =>
		[
			...LibraryManagementQueryKeyFactory.operation(userId, jobId),
			'results',
			{ limit, scope: scope ?? null, failed }
		] as const,
	recovery: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'recovery'] as const,
	automaticSkipped: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'automatic-skipped'] as const,
	takeovers: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'takeovers'] as const,
	genreCatalog: (userId: UserId, profileId: string | null, rootId: string | null) =>
		[
			...LibraryManagementQueryKeyFactory.user(userId),
			'genre-catalog',
			{ profileId: profileId ?? null, rootId: rootId ?? null }
		] as const,
	genreStarters: (userId: UserId) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'genre-starters'] as const,
	genrePreview: (userId: UserId, fingerprint: string) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'genre-preview', fingerprint] as const,
	albumGenreEditor: (userId: UserId, albumId: string) =>
		[...LibraryManagementQueryKeyFactory.user(userId), 'album-genre-editor', albumId] as const,
	genreAlbumQueue: (userId: UserId, params: GenreCleanupAlbumsParams) =>
		[
			...LibraryManagementQueryKeyFactory.user(userId),
			'genre-album-queue',
			{
				filter: params.filter ?? 'needs_review',
				search: params.search?.trim() || null,
				rootId: params.rootId ?? null,
				profileId: params.profileId ?? null,
				limit: params.limit ?? 50
			}
		] as const,
	audioHealthPrefix: () => key(ADMIN, 'library-management', 'audio-health'),
	audioHealthSummary: () => key(ADMIN, 'library-management', 'audio-health', 'summary'),
	audioHealth: (category: string, groupBy: string, limit: number) =>
		key(ADMIN, 'library-management', 'audio-health', category, groupBy, limit),
	audioHealthReplacements: () => key(ADMIN, 'library-management', 'audio-health-replacements')
};
