/**
 * Shared Library Management settings save flow: validate -> impact check ->
 * Sample Check (when widening automatic file writes) -> save (with backend
 * `ACTIVATION_CONFIRMATION_REQUIRED` fallback). Used by both RulesTab and
 * GenresTab.
 */
import { ApiError } from '$lib/api/errors';
import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import type {
	LibraryManagementDriftResponse,
	LibraryManagementSettings,
	LibraryManagementSettingsImpactRequest
} from '$lib/features/library-management/queries/types';
import { writesAutomatically } from './managementSettingsDraft.svelte';

export interface ManagementSaveContext {
	settings: {
		dirty: boolean;
		editionDirty?: boolean;
		error: string;
		saveMessage: string;
		revision: string;
		snapshot: () => LibraryManagementSettings | null;
		saveEditionPreference?: () => Promise<boolean>;
	};
	section: {
		save: () => Promise<unknown>;
		status: { tone: 'success' | 'error' | 'info'; message: string } | null;
		lastError: unknown;
	};
	roots: LibraryRootSettings[];
	unreadable: boolean;
	validate: (req: LibraryManagementSettingsImpactRequest) => Promise<unknown>;
	previewImpact: (req: LibraryManagementSettingsImpactRequest) => Promise<{
		stale: boolean;
		preview_required: boolean;
		affected_root_ids: string[];
	}>;
	classifyDrift: (
		req: LibraryManagementSettingsImpactRequest
	) => Promise<LibraryManagementDriftResponse>;
	onNeedsSampleCheck: (proposed: LibraryManagementSettings, targetRoots: string[]) => void;
	failureFallback?: string;
}

export function isActivationRefusal(error: unknown): boolean {
	return error instanceof ApiError && error.code === 'ACTIVATION_CONFIRMATION_REQUIRED';
}

export function checkSaveFailure(
	error: unknown,
	fallback = 'Could not save rule changes. Try again.'
): string {
	if (error instanceof ApiError && error.status >= 400 && error.status < 500) {
		return error.message;
	}
	return fallback;
}

export function mergeRootIds(first: string[], second: string[]): string[] {
	const merged: string[] = [];
	for (const id of [...first, ...second]) {
		if (!merged.includes(id)) merged.push(id);
	}
	return merged;
}

export async function runManagementSettingsSave(ctx: ManagementSaveContext): Promise<void> {
	const { settings, section, roots, unreadable } = ctx;
	settings.error = '';
	settings.saveMessage = '';

	// Case 1: Only `manage_unconfirmed` (EditionPreferences) changed.
	if (!settings.dirty && settings.editionDirty && settings.saveEditionPreference) {
		const ok = await settings.saveEditionPreference();
		if (ok) settings.saveMessage = 'Saved.';
		return;
	}

	const proposed = settings.snapshot();
	if (!proposed) return;

	// Unreadable settings repair save bypasses impact checks.
	if (unreadable) {
		await section.save();
		if (section.status?.tone === 'error') return;
		if (settings.editionDirty && settings.saveEditionPreference) {
			await settings.saveEditionPreference();
		}
		return;
	}

	// Always validate, preview impact, and classify drift synchronously on Save
	// so widening or stale active roots are never missed before the debounce settles.
	let impactAffectedActive: string[];
	let backendRequiresPreview: boolean;
	let serverWidened: string[];
	try {
		const request: LibraryManagementSettingsImpactRequest = {
			settings: proposed,
			expected_settings_revision: settings.revision
		};
		await ctx.validate(request);
		const [impact, drift] = await Promise.all([
			ctx.previewImpact(request),
			ctx.classifyDrift(request)
		]);
		if (impact.stale || drift.stale) {
			settings.error = 'These settings changed elsewhere. Discard to load the latest.';
			return;
		}
		backendRequiresPreview = impact.preview_required;
		impactAffectedActive = impact.affected_root_ids.filter((rootId) => {
			const assignment = proposed.root_assignments.find((item) => item.root_id === rootId);
			return Boolean(
				assignment && writesAutomatically(assignment) && roots.some((root) => root.id === rootId)
			);
		});
		serverWidened = drift.widened_root_ids.filter((rootId) =>
			roots.some((root) => root.id === rootId)
		);
	} catch (error) {
		settings.error = checkSaveFailure(error, ctx.failureFallback);
		return;
	}

	// Case 2: Server drift or impact check detected widening / unconfirmed automatic folders.
	const sampleRoots = mergeRootIds(
		serverWidened,
		backendRequiresPreview ? impactAffectedActive : []
	);
	if (sampleRoots.length > 0) {
		ctx.onNeedsSampleCheck(proposed, sampleRoots);
		return;
	}

	// Case 3: Harmless or narrowing management save (with backend code fallback on save).
	await section.save();
	if (section.status?.tone === 'error') {
		if (isActivationRefusal(section.lastError)) {
			const activeRoots = proposed.root_assignments
				.filter(writesAutomatically)
				.map((item) => item.root_id)
				.filter((rootId) => roots.some((root) => root.id === rootId));
			if (activeRoots.length > 0) {
				settings.error = '';
				ctx.onNeedsSampleCheck(proposed, activeRoots);
			}
		}
		return;
	}
	if (settings.editionDirty && settings.saveEditionPreference) {
		const ok = await settings.saveEditionPreference();
		if (!ok) return;
	}
	settings.saveMessage = 'Saved.';
}
