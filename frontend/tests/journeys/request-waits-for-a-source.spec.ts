import { test, expect, mocks, savePage, setUpAdmin } from './fixtures';

// A request made while no download source is set up is held, not refused.
// Saving a source wakes the download worker, so the request starts at once
// instead of at the worker's next pass.
test('a request made with no download source waits, then starts when one is saved', async ({
	page
}) => {
	await setUpAdmin(page);

	// MusicBrainz answers from the mock, unpaced.
	await page.goto('/settings?tab=metadata#musicbrainz-source');
	await page.getByRole('radio', { name: 'Self-hosted mirror' }).check();
	await page.getByLabel('Mirror address').fill(mocks.musicbrainz);
	await page.getByLabel('Requests a second').fill('0');
	await savePage(page);
	await page.getByRole('button', { name: 'Test connection' }).click();
	await expect(page.getByText('Connected to MusicBrainz.')).toBeVisible();

	// Search, open the artist, then the album, and request it from its page.
	await page.getByRole('searchbox', { name: 'Search' }).first().fill('Radiohead');
	await page.getByRole('searchbox', { name: 'Search' }).first().press('Enter');
	await page.getByRole('link', { name: 'Radiohead', exact: true }).first().click();
	await expect(page.getByRole('heading', { name: 'Radiohead', level: 1 })).toBeVisible();
	await page
		.locator('#section-albums')
		.getByRole('link')
		.filter({ hasText: 'OK Computer' })
		.click();
	await expect(page.getByRole('heading', { name: 'OK Computer', level: 1 })).toBeVisible();
	await page.getByRole('button', { name: 'Add to Library' }).click();
	await expect(page.getByText('Requested - waiting for a download source.')).toBeVisible();

	// Held, and the page says why.
	await page.goto('/requests');
	const okComputer = page.locator('.card', {
		has: page.getByRole('link', { name: 'Open OK Computer', exact: true })
	});
	await expect(okComputer.getByLabel('Status: Waiting')).toBeVisible();
	await expect(okComputer.getByText('Waiting: no download source configured')).toBeVisible();

	// The admin adds the mock slskd and turns it on.
	await page.goto('/settings?tab=sources#slskd');
	const slskd = page.locator('#slskd');
	await slskd.getByLabel('slskd URL').fill(mocks.slskd);
	await slskd.getByLabel('API key', { exact: true }).fill('journey-key');
	await slskd.getByRole('checkbox', { name: 'Use slskd' }).check();
	await savePage(page);

	// The worker searches the mock slskd and holds the copies it finds for a
	// pick. It does so well inside its own 30 s pass, so the save woke it. The
	// card shows that state, not a download that has not begun.
	await page.goto('/requests');
	await expect(okComputer.getByText('Waiting: no download source configured')).toBeHidden();
	await expect(okComputer.getByLabel('Status: Awaiting Review')).toBeVisible({ timeout: 15_000 });

	// The album page offers the pick.
	// The link covers the card; its middle holds the artist link.
	await okComputer
		.getByRole('link', { name: 'Open OK Computer', exact: true })
		.click({ position: { x: 8, y: 8 } });
	await expect(page.getByText('Awaiting review', { exact: true })).toBeVisible();
});
