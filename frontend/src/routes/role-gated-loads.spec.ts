import { describe, expect, it, vi } from 'vitest';
import { load as reviewLoad } from './library/review/+page';
import { load as unmatchedLoad } from './library/unmatched/+page';
import { load as legacyLibrarySettingsLoad } from './settings/library/+page';
import { load as libraryManagementLoad } from './library/management/+layout';

const admin = { id: 'admin-1', role: 'admin' };
const trusted = { id: 'trusted-1', role: 'trusted' };
const regular = { id: 'user-1', role: 'user' };

function delayedParent(user: typeof admin | typeof regular) {
	let release: ((value: { user: typeof user }) => void) | undefined;
	const parent = vi.fn(
		() =>
			new Promise<{ user: typeof user }>((resolve) => {
				release = resolve;
			})
	);
	return {
		parent,
		release: () => release?.({ user })
	};
}

describe('role-gated loads', () => {
	it.each([
		['Unmatched Library', unmatchedLoad, '/library'],
		['Library Management', libraryManagementLoad, '/library'],
		['legacy library settings', legacyLibrarySettingsLoad, '/profile']
	])('redirects a regular user from %s after hydration', async (_name, load, location) => {
		const hydration = delayedParent(regular);
		const result = load({ parent: hydration.parent } as never);
		hydration.release();
		await expect(result).rejects.toMatchObject({ status: 302, location });
	});

	it('admits any signed-in user to Check albums', async () => {
		await expect(reviewLoad({ parent: async () => ({ user: regular }) } as never)).resolves.toEqual(
			{}
		);
	});

	it('admits administrators to Library Management and redirects trusted users', async () => {
		await expect(
			libraryManagementLoad({ parent: async () => ({ user: admin }) } as never)
		).resolves.toEqual({});
		await expect(
			libraryManagementLoad({ parent: async () => ({ user: trusted }) } as never)
		).rejects.toMatchObject({ status: 302, location: '/library' });
	});

	it('sends an administrator through the legacy library-settings redirect', async () => {
		await expect(
			legacyLibrarySettingsLoad({ parent: async () => ({ user: admin }) } as never)
		).rejects.toMatchObject({ status: 307, location: '/settings?tab=library' });
	});
});
