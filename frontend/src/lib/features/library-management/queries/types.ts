import type { components, paths } from '$lib/api/v3/openapi';

type Schemas = components['schemas'];

// The contract types a stored JSON object as an empty record, so the screens
// that read its keys take it as an open one.
type WithJson<T, K extends keyof T> = Omit<T, K> & {
	[P in K]: T[P] extends unknown[] ? Array<Record<string, unknown>> : Record<string, unknown>;
};

export type ScanFrequency = Schemas['ScanFrequency'];
export type ManagementFieldMode = Schemas['FieldMode'];
export type ManagementEligibility = Schemas['Eligibility'];
export type ManagementChangeKind = 'tags' | 'artwork' | 'path' | 'sidecars' | 'no_change';
export type ManagementItemScope = NonNullable<
	NonNullable<
		paths['/api/v3/library/management/previews/{job_id}/items']['get']['parameters']['query']
	>['scope']
>;
/** A file list's tab: one of the scopes, or every file. */
export type ManagementListScope = ManagementItemScope | 'all';
export type ManagementSummary = Schemas['ManagementSummaryView'];
export type LibraryManagementTagEditMode = Schemas['ManagementTagEditMode'];
export type LibraryManagementTagEditValue = string | number | boolean | string[] | null;

export type ManagedFieldInfo = Schemas['ManagedFieldInfo'];

export type MetadataManagementSettings = Schemas['MetadataManagementSettings'];

export type GenreManagementSettings = Schemas['GenreManagementSettings'];

export type ArtworkManagementSettings = Schemas['ArtworkManagementSettings'];

export type OrganizationManagementSettings = Schemas['OrganizationManagementSettings'];

export type EnrichmentManagementSettings = Schemas['EnrichmentManagementSettings'];

export type LibraryManagementProfile = Schemas['LibraryManagementProfile'];

export type ManagementScriptSettings = Schemas['NamingScript'];

export type LibraryManagementRootOverrides = Schemas['LibraryManagementRootOverrides'];

export type LibraryManagementRootAssignment = Schemas['LibraryManagementRootAssignment'];

export type LibraryManagementSettings = Schemas['LibraryManagementSettings'];

export type LibraryManagementSettingsResponse = Schemas['LibraryManagementSettingsResponse'];

export type LibraryManagementSelection = Schemas['ManagementSelectionBody'];

export type LibraryManagementPreviewCreatedResponse = Schemas['ManagementPreviewCreatedResponse'];

export type LibraryManagementTagEditorField = Omit<
	Schemas['ManagementTagEditorFieldView'],
	'current_value'
> & {
	current_value: LibraryManagementTagEditValue;
};

export type LibraryManagementTagEditorContext = Omit<
	Schemas['ManagementTagEditorView'],
	'fields'
> & {
	fields: LibraryManagementTagEditorField[];
};

export type LibraryManagementTagEditPreviewRequest = Schemas['ManagementTagEditPreviewBody'];

export type LibraryManagementPreviewDetailResponse = WithJson<
	Schemas['ManagementJobView'],
	'selection'
>;

export type LibraryManagementPlanItem = WithJson<
	Schemas['ManagementPlanItemView'],
	'desired_document' | 'artwork_choices' | 'diff' | 'capability' | 'collisions'
>;

export interface LibraryManagementPlanItemPageResponse {
	items: LibraryManagementPlanItem[];
	next_cursor: string | null;
}

export type LibraryManagementActivationProof = Schemas['ManagementActivationProofBody'];

export type LibraryManagementSettingsUpdateRequest = Schemas['LibraryManagementSaveRequest'];

export type LibraryManagementSettingsImpactRequest =
	Schemas['LibraryManagementSettingsImpactRequest'];

export type LibraryManagementProfileCopyRequest = Schemas['LibraryManagementProfileCopyRequest'];

export type LibraryManagementProfileDeleteRequest =
	Schemas['LibraryManagementProfileDeleteRequest'];

export type LibraryManagementProfileExportRequest =
	Schemas['LibraryManagementProfileExportRequest'];

export type LibraryManagementProfileExportResponse =
	Schemas['LibraryManagementProfileExportResponse'];

export type LibraryManagementProfileImportPreviewRequest =
	Schemas['LibraryManagementProfileImportPreviewRequest'];

export type LibraryManagementProfileImportRequest =
	Schemas['LibraryManagementProfileImportRequest'];

export type LibraryManagementProfileImportPreviewResponse =
	Schemas['LibraryManagementProfileImportPreviewResponse'];

export type LibraryManagementProfileImportResponse =
	Schemas['LibraryManagementProfileImportResponse'];

export type LibraryManagementPreviewCreateRequest = Schemas['ManagementPreviewCreateBody'];
export type LibraryManagementActivationPreviewRequest = Schemas['ManagementActivationPreviewBody'];
export type LibraryManagementActivationConfirmRequest = Schemas['ManagementActivationConfirmBody'];
export type LibraryManagementApplyRequest = Schemas['ManagementApplyBody'];
export type LibraryManagementPreviewReissueResponse = Schemas['ManagementPreviewReissueResponse'];
export type LibraryManagementDiscardRequest = Schemas['ManagementDiscardBody'];
export type LibraryManagementBaselineRestorePreviewRequest =
	Schemas['ManagementRestorePreviewBody'];
export type LibraryManagementBaselinePurgeRequest = Schemas['ManagementPurgeBody'];

export type LibraryManagementResultItem = Omit<
	Schemas['ManagementResultItemView'],
	'plan' | 'result'
> & {
	plan: LibraryManagementPlanItem;
	result: Record<string, unknown>;
};

export interface LibraryManagementResultPageResponse {
	items: LibraryManagementResultItem[];
	next_cursor: string | null;
}

export type LibraryManagementOperationHistoryItem = WithJson<
	Schemas['ManagementHistoryItemView'],
	'selection'
>;

export interface LibraryManagementOperationHistoryResponse {
	items: LibraryManagementOperationHistoryItem[];
	next_cursor: string | null;
}

export type LibraryManagementRecoveryDiagnosticsResponse = Schemas['ManagementRecoveryView'];

export interface LibraryManagementHistoryParams {
	limit?: number;
	cursor?: string;
	origin?: string;
	profileId?: string;
	rootId?: string;
	state?: string;
	mode?: string;
	createdFrom?: number;
	createdTo?: number;
}

export interface LibraryManagementPlanItemParams {
	cursor?: string;
	limit?: number;
	eligibility?: ManagementEligibility;
	reasonCode?: string;
	rootId?: string;
	artistId?: string;
	albumId?: string;
	audioFormat?: string;
	changeKind?: ManagementChangeKind;
	scope?: ManagementItemScope;
}

export type ScriptPreviewKind = Schemas['ScriptPreviewKind'];
export type ScriptPreviewSample = Schemas['ScriptPreviewSample'];
export type ScriptPreviewFault = Schemas['ScriptPreviewFault'];
export type ExampleAlbum = Schemas['ExampleAlbum'];
export type NamingRulesPreviewRequest = Schemas['NamingRulesPreviewRequest'];
export type NamingRulesPreviewResponse = Schemas['NamingRulesPreviewResponse'];
export type NamingRulePreviewFault = Schemas['NamingRulePreviewFault'];

export type ManagementOverviewResponse = Schemas['ManagementOverviewResponse'];
/** The newest manual Direct Organize run, while it left albums to look at. */
export type ManagementRecentDirectRun = Schemas['OverviewRecentDirectRun'];
export type AlbumBucket = Schemas['AlbumBucket'];
export type AlbumRiskTier = Schemas['AlbumRiskTier'];
export type ApplySelection = Schemas['ApplySelection'];
export type ReplanAction = Schemas['ReplanAction'];

export type LibraryManagementPlanAlbum = Omit<Schemas['ManagementPlanAlbumView'], 'items'> & {
	items: LibraryManagementPlanItem[];
};

export interface LibraryManagementPlanAlbumPageResponse {
	items: LibraryManagementPlanAlbum[];
	next_cursor: string | null;
	total: number | null;
}

export interface LibraryManagementPlanAlbumParams {
	cursor?: string;
	afterBundleOrdinal?: number;
	limit?: number;
	bucket?: AlbumBucket;
	risk?: AlbumRiskTier;
	rootId?: string;
	changeKind?: ManagementChangeKind;
	search?: string;
}

export type LibraryManagementReplanAlbumRequest = Schemas['ManagementReplanAlbumBody'];

export type LibraryManagementReplanAlbumResponse = Omit<
	Schemas['ManagementReplanAlbumResponse'],
	'album'
> & {
	album: LibraryManagementPlanAlbum;
};

export type LibraryManagementReplanFailedRequest = Schemas['ManagementReplanFailedBody'];
export type LibraryManagementDirectOrganizeRequest = Schemas['ManagementDirectOrganizeBody'];
export type LibraryManagementDirectOrganizeResponse = Schemas['ManagementDirectOrganizeResponse'];
export type SamplePreviewRequest = Schemas['SamplePreviewRequest'];
export type ManagementSampleReceiptResponse = Schemas['ManagementSampleReceiptResponse'];
export type LibraryManagementTagEditResponse = Schemas['ManagementTagEditResponse'];
export type LibraryManagementUndoRequest = Schemas['ManagementUndoBody'];
export type LibraryManagementUndoResponse = Schemas['ManagementUndoResponse'];
export type LibraryManagementUndoBlockedBundle = Schemas['ManagementUndoBlockedBundleView'];
export type LibraryManagementUndoCleanBundle = Schemas['ManagementUndoCleanBundleView'];
export type LibraryManagementActivationPreflightRequest =
	Schemas['ManagementActivationPreflightBody'];
export type LibraryManagementActivationPreflightResponse = Schemas['ActivationPreflightResponse'];
export type ActivationPreflightAlbumView = Schemas['ActivationPreflightAlbumView'];
export type PreflightStratum = Schemas['PreflightStratum'];
export type ManagementActivationPreflightProofBody =
	Schemas['ManagementActivationPreflightProofBody'];
export type PathRule = Schemas['PathRule'];

export type GenreCasing = Schemas['GenreCasing'];
export type GenreAlias = Schemas['GenreAlias'];
export type GenreMatchSource = Schemas['GenreMatchSource'];
export type GenrePreviewStatus = Schemas['GenrePreviewStatus'];
export type GenrePreviewItem = Schemas['GenrePreviewItem'];
export type GenreListPreview = Schemas['GenreListPreview'];
export type LibraryGenreCatalogItem = Schemas['LibraryGenreCatalogItem'];
export type CanonicalGenreBucket = Schemas['CanonicalGenreBucket'];
export type LibraryGenreCatalogResponse = Schemas['LibraryGenreCatalogResponse'];
export type GenrePreviewRequest = Schemas['GenrePreviewRequest'];
export type GenrePreviewResponse = Schemas['GenrePreviewResponse'];
export type GenreEditScope = Schemas['GenreEditScope'];
export type GenreAlbumQueueFilter = NonNullable<
	NonNullable<
		paths['/api/v3/library/management/genres/albums']['get']['parameters']['query']
	>['filter']
>;
export type GenreSuggestionSource = Schemas['GenreSuggestionSource'];
export type GenreSuggestionState = Schemas['GenreSuggestionState'];
export type GenreSuggestionItem = Schemas['GenreSuggestionItem'];
export type AlbumTrackGenreSummary = Schemas['AlbumTrackGenreSummary'];
export type AlbumGenreEditorResponse = Schemas['AlbumGenreEditorResponse'];
export type AlbumGenreSuggestionsResponse = Schemas['AlbumGenreSuggestionsResponse'];
export type ApplyAlbumGenresRequest = Schemas['ApplyAlbumGenresRequest'];
export type SkippedGenreAlbumReason = Schemas['SkippedGenreAlbumReason'];
export type SkippedGenreAlbum = Schemas['SkippedGenreAlbum'];
export type ApplyAlbumGenresResponse = Schemas['ApplyAlbumGenresResponse'];
export type GenreCleanupAlbumRow = Schemas['GenreCleanupAlbumRow'];
export type GenreCleanupAlbumPageResponse = Schemas['Page_GenreCleanupAlbumRow'];

export interface GenreCleanupAlbumsParams {
	filter?: GenreAlbumQueueFilter;
	search?: string;
	rootId?: string | null;
	profileId?: string | null;
	limit?: number;
}
export type GenreStarterPack = Schemas['GenreStarterPack'];
export type GenreStarterPacksResponse = Schemas['GenreStarterPacksResponse'];
export type GenreImportMode = Schemas['GenreImportMode'];
export type GenreImportFormat = Schemas['GenreImportFormat'];
export type GenreImportRequest = Schemas['GenreImportRequest'];
export type GenreRulesImportResult = Schemas['GenreRulesImportResult'];
export type GenreExportFormat = Schemas['GenreExportFormat'];
export type GenreExportKind = Schemas['GenreExportKind'];
export type GenreExportRequest = Schemas['GenreExportRequest'];
export type GenreExportResponse = Schemas['GenreExportResponse'];
