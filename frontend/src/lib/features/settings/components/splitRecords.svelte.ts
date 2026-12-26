// Two stored records whose rows sit on two Settings pages. Each page makes
// its form with the fields it shows (`split`): a save reads the record again
// and sends only what changed here over it, so neither page, nor an older
// tab, undoes the other.
import {
	createSaveConnectAppsSettingsMutation,
	getConnectAppsSettingsQuery,
	type ConnectAppsSettings
} from '$lib/features/profile/queries/connect-apps.svelte';
import {
	createSaveSecuritySettingsMutation,
	getSecuritySettingsQuery,
	type SecuritySettings
} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
import { createSettingsSection, readAgain } from '$lib/ui/settingsSection.svelte';
import type { SettingsBlockId } from '../state/settingsPages';

type SecurityField = keyof SecuritySettings;

const SECURITY_ROWS: Record<SecurityField, SettingsBlockId> = {
	min_password_length: 'passwords',
	hibp_check: 'passwords',
	hibp_local_path: 'passwords',
	library_download_access: 'library-downloads',
	hsts_max_age: 'hsts',
	hsts_include_subdomains: 'hsts',
	hsts_preload: 'hsts',
	content_security_policy: 'content-policy',
	frame_ancestors: 'content-policy'
};

/** Sign-in and access: password rules and library downloads. */
export const SIGN_IN_FIELDS: readonly SecurityField[] = [
	'min_password_length',
	'hibp_check',
	'hibp_local_path',
	'library_download_access'
];
/** Network: HTTPS only and the content policy. */
export const NETWORK_FIELDS: readonly SecurityField[] = [
	'hsts_max_age',
	'hsts_include_subdomains',
	'hsts_preload',
	'content_security_policy',
	'frame_ancestors'
];

export const SECURITY_DEFAULTS: SecuritySettings = {
	min_password_length: 8,
	hibp_check: true,
	hibp_local_path: '',
	hsts_max_age: 0,
	hsts_include_subdomains: false,
	hsts_preload: false,
	library_download_access: 'everyone',
	content_security_policy: 'enforce',
	frame_ancestors: []
};

export function isValidMinPasswordLength(value: unknown): value is number {
	return typeof value === 'number' && Number.isInteger(value) && value >= 4 && value <= 64;
}

/** The security record's form for one page's fields. Call while a component initialises. */
export function createSecurityForm(fields: readonly SecurityField[]) {
	const query = getSecuritySettingsQuery();
	return createSettingsSection(query, createSaveSecuritySettingsMutation(), {
		split: {
			owns: (field) => fields.includes(field as SecurityField),
			read: () => readAgain(() => query.refetch())
		},
		// A blank framing row is not an address: it is dropped before the server sees it.
		normalize: (draft) => ({
			...draft,
			frame_ancestors: draft.frame_ancestors.map((address) => address.trim()).filter(Boolean)
		}),
		rowOf: (field) => SECURITY_ROWS[field as SecurityField],
		blocked: (draft) =>
			!isValidMinPasswordLength(draft.min_password_length)
				? { field: 'min_password_length', reason: 'Use a whole number from 4 to 64.' }
				: draft.hsts_preload && !draft.hsts_include_subdomains
					? { field: 'hsts_preload', reason: 'Preload needs Include subdomains on.' }
					: null
	});
}

type ConnectAppsField = keyof ConnectAppsSettings;

/** Apps and keys: the protocols and transcoding. */
export const MUSIC_APPS_FIELDS: readonly ConnectAppsField[] = [
	'subsonic_enabled',
	'jellyfin_enabled',
	'transcoding_enabled',
	'transcode_default_format',
	'transcode_max_bitrate_kbps'
];
/** Sign-in and access: share links. */
export const SHARE_FIELDS: readonly ConnectAppsField[] = [
	'shares_enabled',
	'share_max_days',
	'share_saves_enabled'
];

/** The Connect Apps record's form for one page's fields. Call while a component initialises. */
export function createConnectAppsForm(fields: readonly ConnectAppsField[]) {
	const query = getConnectAppsSettingsQuery();
	return createSettingsSection(query, createSaveConnectAppsSettingsMutation(), {
		split: {
			owns: (field) => fields.includes(field as ConnectAppsField),
			read: () => readAgain(() => query.refetch())
		},
		// A cleared number field binds to null; never send null.
		normalize: (draft) => ({
			...draft,
			transcode_max_bitrate_kbps: draft.transcode_max_bitrate_kbps ?? 320,
			share_max_days: draft.share_max_days ?? 365
		})
	});
}
