import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../../../app.css';
import AlbumAboutCard from './AlbumAboutCard.svelte';

describe('AlbumAboutCard', () => {
	it('renders summary, Wikipedia link, and up to ten deduplicated genre tag pills', async () => {
		const tags = [
			'post-punk',
			'Post-Punk',
			'new wave',
			'gothic rock',
			'art rock',
			'dream pop',
			'shoegaze',
			'indie rock',
			'alternative rock',
			'synth-pop',
			'darkwave',
			'coldwave'
		];
		render(AlbumAboutCard, {
			about: {
				summary: 'Recorded in Manchester in 1980.',
				source_url: 'https://en.wikipedia.org/wiki/Closer_(Joy_Division_album)',
				tags
			}
		});

		const region = page.getByRole('region', { name: 'About' });
		await expect.element(region).toBeVisible();
		await expect.element(region.getByText('Recorded in Manchester in 1980.')).toBeVisible();

		const wikiLink = region.getByRole('link', { name: 'Wikipedia' });
		await expect
			.element(wikiLink)
			.toHaveAttribute('href', 'https://en.wikipedia.org/wiki/Closer_(Joy_Division_album)');
		await expect.element(wikiLink).toHaveAttribute('target', '_blank');
		await expect.element(wikiLink).toHaveAttribute('rel', 'noopener noreferrer');

		await expect
			.element(region.getByRole('link', { name: 'post-punk', exact: true }))
			.toHaveAttribute('href', '/genre?name=post-punk');
		await expect.element(region.getByRole('link', { name: 'darkwave', exact: true })).toBeVisible();
		await expect
			.element(region.getByRole('link', { name: 'coldwave', exact: true }))
			.not.toBeInTheDocument();
	});

	it('omits the Wikipedia link when source_url is absent or unsafe', async () => {
		render(AlbumAboutCard, {
			about: {
				summary: 'An album summary.',
				source_url: 'javascript:alert(1)',
				tags: []
			}
		});

		const region = page.getByRole('region', { name: 'About' });
		await expect.element(region).toBeVisible();
		await expect.element(region.getByRole('link', { name: 'Wikipedia' })).not.toBeInTheDocument();
	});

	it('renders nothing when summary is blank and tags are empty', async () => {
		render(AlbumAboutCard, {
			about: { summary: '   ', source_url: null, tags: [] }
		});

		await expect.element(page.getByRole('region', { name: 'About' })).not.toBeInTheDocument();
	});

	it('toggles Read more and Show less for summaries longer than four lines', async () => {
		const longSummary = Array.from(
			{ length: 24 },
			(_, i) => `Sentence ${i + 1} describes the album recording sessions and instrumentation.`
		).join(' ');

		render(AlbumAboutCard, {
			about: {
				summary: longSummary,
				source_url: 'https://en.wikipedia.org/wiki/Example',
				tags: []
			}
		});

		const readMore = page.getByRole('button', { name: 'Read more' });
		await expect.element(readMore).toBeVisible();
		await readMore.click();

		const showLess = page.getByRole('button', { name: 'Show less' });
		await expect.element(showLess).toBeVisible();
		await showLess.click();
		await expect.element(page.getByRole('button', { name: 'Read more' })).toBeVisible();
	});
});
