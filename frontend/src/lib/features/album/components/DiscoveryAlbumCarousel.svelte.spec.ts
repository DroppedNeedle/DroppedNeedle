import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { signInAs } from '$lib/test/fixtures';

import DiscoveryAlbumCarousel from './DiscoveryAlbumCarousel.svelte';

const unconfigured = { albums: [], configured: false, title: 'You Might Also Like' };

describe('DiscoveryAlbumCarousel', () => {
	it('says recommendations are off, with Settings for an admin', async () => {
		signInAs('admin');
		await render(DiscoveryAlbumCarousel, unconfigured);
		await expect.element(page.getByText('Recommendations are turned off.')).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Settings' })).toBeVisible();
	});

	it('gives anyone else no Settings link', async () => {
		signInAs('user');
		await render(DiscoveryAlbumCarousel, unconfigured);
		await expect.element(page.getByText('Recommendations are turned off.')).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Settings' })).not.toBeInTheDocument();
	});
});
