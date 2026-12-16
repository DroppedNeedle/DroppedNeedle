import { test, expect, addLibraryFolder, setUpAdmin } from './fixtures';

// The script mounts a copy of two committed fixtures, Radiohead's "Airbag"
// and "Paranoid Android" from OK Computer, at /music.
test('a scanned library folder shows its album, and the album plays', async ({ page }) => {
	// Note each audio element that starts playing, and from where.
	await page.addInitScript(() => {
		const played: string[] = [];
		(window as unknown as { __played: string[] }).__played = played;
		document.addEventListener(
			'playing',
			(event) => {
				played.push((event.target as HTMLMediaElement).currentSrc);
			},
			true
		);
	});

	await setUpAdmin(page);

	await addLibraryFolder(page);

	await page.goto('/library/albums');
	await page.getByRole('link', { name: 'Open OK Computer' }).click();
	await expect(page.getByRole('button', { name: 'Play Airbag' })).toBeVisible();
	await expect(page.getByRole('button', { name: 'Play Paranoid Android' })).toBeVisible();

	await page.getByRole('button', { name: 'Play', exact: true }).click();
	await expect
		.poll(() => page.evaluate(() => (window as unknown as { __played: string[] }).__played))
		.toContainEqual(expect.stringContaining('/api/v3/stream/'));
});
