import { describe, expect, it, vi } from 'vitest';

import { load } from './+page';

type LoadEvent = Parameters<typeof load>[0];

// Runs the load as SvelteKit would and returns where it sends the person,
// or null when Settings opens.
async function lands(role: string, address: string): Promise<string | null> {
	const fetch = vi.fn();
	const event = {
		parent: async () => ({ user: { role } }),
		url: new URL(address, 'http://localhost'),
		fetch
	} as unknown as LoadEvent;
	try {
		await load(event);
	} catch (thrown) {
		expect(fetch).not.toHaveBeenCalled();
		return (thrown as { location: string }).location;
	}
	return null;
}

describe('opening Settings', () => {
	it('sends a member to Profile before any read, at the section an old link was for', async () => {
		vi.stubGlobal('fetch', vi.fn());
		expect(await lands('user', '/settings')).toBe('/profile');
		expect(await lands('trusted', '/settings?tab=library#file-naming')).toBe('/profile');
		expect(await lands('user', '/settings?tab=discover#discover-sections')).toBe(
			'/profile#discover'
		);
		expect(await lands('admin', '/settings?tab=sidebar')).toBe('/profile#sidebar');
		expect(await lands('admin', '/settings?tab=services#jellyfin')).toBeNull();
		expect(globalThis.fetch).not.toHaveBeenCalled();
		vi.unstubAllGlobals();
	});
});
