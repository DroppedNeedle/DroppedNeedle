import type { components } from '$lib/api/v3/openapi';

type Schemas = components['schemas'];

export type LibraryWorkItem = Schemas['WorkItem'];
export type LibraryActivityResponse = Schemas['LibraryActivity'];

export type ScanKind = Schemas['ScanKind'];
export type ScanRun = Schemas['ScanRunView'];
export type ScanRunHistoryResponse = Schemas['Page_ScanRunView'];
export type ScanRunFailuresResponse = Schemas['Page_ScanRunFailureItem'];
export type ScanRunRequestedResponse = Schemas['ScanRunRequestedResponse'];
export type ScanControlResponse = Schemas['ScanControlResponse'];

export type RepairReportSummary = Schemas['RepairSummaryView'];
export type RepairEstimateResponse = Schemas['RepairEstimateView'];
export type OperationResponse = Schemas['OperationView'];

// Album split, merge, move and reset grouping previews share one shape;
// an artist merge preview has its own.
export type MembershipPreviewResponse = Schemas['MembershipPreviewResponse'];
export type ArtistMergePreviewResponse = Schemas['ArtistMergePreviewResponse'];
export type CatalogCorrectionResponse = Schemas['CatalogCorrectionResponse'];

export type RepairFindingListResponse = Schemas['RepairFindingListView'];

export type LibraryIdentificationPolicy = Schemas['IdentificationPolicy'];
export type LibraryRootSettings = Schemas['LibraryRoot'];
export type TypedLibrarySettings = Schemas['LibrarySettings'];
export type TargetLibrarySettingsResponse = Schemas['LibrarySettingsResponse'];

export type LibraryPolicyTreeNode = Schemas['LibraryPolicyTreeNode'];
export type LibraryRestoreRootsRequest = Schemas['LibraryRestoreRootsRequest'];
export type DropRemovedRootTracksRequest = Schemas['DropRemovedRootTracksRequest'];
export type DropRemovedRootTracksResponse = Schemas['DropRemovedRootTracksResponse'];
