import type { components, paths } from '$lib/api/v3/openapi';

type Schemas = components['schemas'];

// The contract types a stored JSON object as an empty record, so the screens
// that read its keys take it as an open one.
type WithJson<T, K extends keyof T> = Omit<T, K> & {
	[P in K]: T[P] extends unknown[] ? Array<Record<string, unknown>> : Record<string, unknown>;
};

export type ScanFrequency = Schemas['ScanFrequency'];
export type ManagementFieldMode = Schemas['FieldMode'];
export type ManagementSelectionKind = Schemas['ManagementSelectionKind'];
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
export type ManagementPhase = Schemas['ManagementPhase'];
export type LibraryManagementTagEditValue = string | number | boolean | string[] | null;
export type DuplicateCollisionKind = Schemas['ManagementCollisionKind'];
export type DuplicateResolutionAction = Schemas['ManagementDuplicateAction'];

export type ManagedFieldInfo = Schemas['ManagedFieldInfo'];

export type ArtistCreditSettings = Schemas['ArtistCreditSettings'];

export type RelationshipCreditSettings = Schemas['RelationshipCreditSettings'];

export type MetadataManagementSettings = Schemas['MetadataManagementSettings'];

export type GenreManagementSettings = Schemas['GenreManagementSettings'];

export type ArtworkManagementSettings = Schemas['ArtworkManagementSettings'];

export type PathCompatibilitySettings = Schemas['PathCompatibilitySettings'];

export type OrganizationManagementSettings = Schemas['OrganizationManagementSettings'];

export type EnrichmentManagementSettings = Schemas['EnrichmentManagementSettings'];

export type LibraryManagementProfile = Schemas['LibraryManagementProfile'];

export type ManagementScriptSettings = Schemas['NamingScript'];

export type LibraryManagementRootOverrides = Schemas['LibraryManagementRootOverrides'];

export type LibraryManagementRootAssignment = Schemas['LibraryManagementRootAssignment'];

export type LibraryManagementSettings = Schemas['LibraryManagementSettings'];

export type LibraryManagementSettingsResponse = Schemas['LibraryManagementSettingsResponse'];

export type LibraryManagementChangeImpact = Schemas['LibraryManagementChangeImpact'];

export type LibraryManagementPresetDiff = Schemas['LibraryManagementPresetDiff'];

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

export type LibraryManagementExternalRefresh = Schemas['ExternalRefresh'];

export type LibraryManagementPlanItem = WithJson<
	Schemas['ManagementPlanItemView'],
	'desired_document' | 'artwork_choices' | 'diff' | 'capability' | 'collisions'
>;

export interface LibraryManagementPlanItemPageResponse {
	items: LibraryManagementPlanItem[];
	next_cursor: string | null;
}

export type LibraryManagementProfileMutationResponse =
	Schemas['LibraryManagementProfileMutationResponse'];

export type LibraryManagementActivationProof = Schemas['ManagementActivationProofBody'];

export type LibraryManagementActivationHealthResponse =
	Schemas['LibraryManagementActivationHealthResponse'];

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

export type LibraryManagementProfileImportWarning =
	Schemas['LibraryManagementProfileImportWarning'];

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
export type LibraryManagementUndoPreviewRequest = Schemas['ManagementUndoPreviewBody'];
export type LibraryManagementBaselineRestorePreviewRequest =
	Schemas['ManagementRestorePreviewBody'];
export type LibraryManagementDuplicateResolutionPreviewRequest = Schemas['ManagementDuplicateBody'];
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
export type ScriptPreviewResponse = Schemas['ScriptPreviewResponse'];
export type ScriptPreviewSample = Schemas['ScriptPreviewSample'];
export type ScriptPreviewFault = Schemas['ScriptPreviewFault'];
export type ExampleAlbum = Schemas['ExampleAlbum'];

export type ManagementOverviewResponse = Schemas['ManagementOverviewResponse'];
export type OverviewActiveJob = Schemas['OverviewActiveJob'];
export type OverviewUndoableApply = Schemas['OverviewUndoableApply'];
export type OverviewRootSummary = Schemas['OverviewRootSummary'];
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
