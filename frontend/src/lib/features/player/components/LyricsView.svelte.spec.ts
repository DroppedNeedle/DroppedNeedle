import '../../../../app.css';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cdp, page, userEvent } from 'vitest/browser';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { lyricsLayerChoice } from '$lib/features/player/state/lyricsLayer.svelte';
import type { LyricAgent, LyricLayer, LyricLine } from '$lib/features/player/queries/types';
import { renderWithQuery } from '$lib/test/render';
import LyricsView from './LyricsView.svelte';

const reduceMotion = (on: boolean) =>
	cdp().send('Emulation.setEmulatedMedia', {
		features: [{ name: 'prefers-reduced-motion', value: on ? 'reduce' : 'no-preference' }]
	});

const ADA = toAuthUser({
	id: 'user-lyrics-1',
	display_name: 'Ada',
	role: 'user',
	email: null,
	avatar_url: null,
	username: 'ada',
	username_display: 'Ada'
});

const AGENTS: LyricAgent[] = [
	{ id: 'v1', role: 'main', name: 'Singer One' },
	{ id: 'v2', role: 'voice', name: 'Singer Two' },
	{ id: 'bg', role: 'bg' }
];

const WORD_LINES: LyricLine[] = [
	{
		text: 'Wörding two (echo)',
		start_seconds: 1.0,
		end_seconds: 4.0,
		cue_lines: [
			{
				agent: 0,
				text: 'Wörding two',
				words: [
					{ text: 'Wörd', start_seconds: 1.0, end_seconds: 1.5 },
					{ text: 'ing', start_seconds: 1.5, end_seconds: 2.0 },
					{ text: ' ', start_seconds: 2.0, end_seconds: 2.0 },
					{ text: 'two', start_seconds: 2.0, end_seconds: 2.5 }
				]
			},
			{
				agent: 2,
				text: '(echo)',
				words: [{ text: '(echo)', start_seconds: 3.0, end_seconds: 4.5 }]
			}
		]
	},
	{
		text: 'Rock & roll',
		start_seconds: 5.0,
		end_seconds: 6.5,
		cue_lines: [
			{
				agent: 1,
				text: 'Rock & roll',
				words: [
					{ text: 'Rock', start_seconds: 5.5, end_seconds: 6.0 },
					{ text: ' ', start_seconds: 6.0, end_seconds: 6.0 },
					{ text: '& roll', start_seconds: 6.0, end_seconds: 6.5 }
				]
			}
		]
	},
	{
		text: 'Exact',
		start_seconds: 10.0,
		end_seconds: 11.0,
		cue_lines: [
			{
				agent: 0,
				text: 'Exact',
				words: [{ text: 'Exact', start_seconds: 10.567, end_seconds: 10.8 }]
			}
		]
	}
];

const LAYERS: LyricLayer[] = [
	{
		kind: 'translation',
		lang: 'fr',
		lines: [
			{ text: 'Un', start_seconds: 1.0, end_seconds: 4.0 },
			{ text: 'Deux mots', start_seconds: 5.0, end_seconds: 6.5 },
			{ text: 'Exacte', start_seconds: 10.0, end_seconds: 11.0 }
		]
	}
];

describe('LyricsView sing-along stage', () => {
	beforeEach(() => {
		authStore.setUser(ADA);
		lyricsLayerChoice.set('off');
	});

	afterEach(async () => {
		lyricsLayerChoice.set('off');
		authStore.clear();
		await reduceMotion(false);
		vi.restoreAllMocks();
	});

	it('advances live word highlights via rAF while playing, preserves syllable joins, and stops rAF on pause', async () => {
		let clock = 1.25;
		const screen = await renderWithQuery(LyricsView, {
			lyricsText: 'Wörding two (echo)\nRock & roll\nExact',
			lines: WORD_LINES,
			agents: AGENTS,
			layers: LAYERS,
			isSynced: true,
			isPlaying: true,
			isSeekable: true,
			currentTime: 1.25,
			getPlaybackTime: () => clock,
			onseek: vi.fn()
		});

		await expect.element(page.getByText('Word-synced')).toBeVisible();
		const line0 = page.getByRole('button', { name: /Wörding two/ });
		await expect.element(line0).toHaveAttribute('aria-current', 'true');
		// Syllables join cleanly with zero stray whitespace between "Wörd" and "ing".
		await expect.element(line0).toHaveTextContent('Wörding two');

		const word0 = page.getByText('Wörd', { exact: true });
		const word1 = page.getByText('ing', { exact: true });
		const word2 = page.getByText('two', { exact: true });
		await expect.element(word0).toHaveAttribute('data-word-state', 'active');
		await expect.element(word1).toHaveAttribute('data-word-state', 'upcoming');
		await expect.element(word2).toHaveAttribute('data-word-state', 'upcoming');

		// Advance clock through rAF sampling without updating the Svelte currentTime prop.
		clock = 2.25;
		await expect.element(word0).toHaveAttribute('data-word-state', 'sung');
		await expect.element(word1).toHaveAttribute('data-word-state', 'sung');
		await expect.element(word2).toHaveAttribute('data-word-state', 'active');

		// Background vocal cue activates at 3.5s while line 0 stays current.
		clock = 3.5;
		await expect.element(word2).toHaveAttribute('data-word-state', 'sung');
		const bgCue = page.getByText('(echo)', { exact: true });
		await expect.element(bgCue).toHaveAttribute('data-word-state', 'active');

		// Pausing stops scheduling new requestAnimationFrame callbacks (zero idle CPU).
		await screen.rerender({
			lyricsText: 'Wörding two (echo)\nRock & roll\nExact',
			lines: WORD_LINES,
			agents: AGENTS,
			layers: LAYERS,
			isSynced: true,
			isPlaying: false,
			isSeekable: true,
			currentTime: 3.5,
			getPlaybackTime: () => clock,
			onseek: vi.fn()
		});
		const rafSpy = vi.spyOn(window, 'requestAnimationFrame');
		await new Promise((r) => setTimeout(r, 40));
		expect(rafSpy).not.toHaveBeenCalled();
	});

	it('renders duet singer alignment, background vocal sub-row, and remembers translation toggle', async () => {
		await renderWithQuery(LyricsView, {
			lyricsText: 'Wörding two (echo)\nRock & roll\nExact',
			lines: WORD_LINES,
			agents: AGENTS,
			layers: LAYERS,
			isSynced: true,
			isPlaying: false,
			isSeekable: true,
			currentTime: 5.6,
			onseek: vi.fn()
		});

		await expect.element(page.getByText('Singer One').first()).toBeVisible();
		await expect.element(page.getByText('Singer Two')).toBeVisible();

		const voiceLine = page.getByRole('button', { name: /Rock & roll/ });
		await expect.element(voiceLine).toHaveAttribute('aria-current', 'true');
		await expect.element(voiceLine).toHaveClass(/dn-lyric--voice/);

		const bgRow = page.getByText('(echo)');
		await expect.element(bgRow).toBeVisible();

		// Translation starts hidden and toggles on/off cleanly via the footer control.
		await expect.element(page.getByText('Deux mots')).not.toBeInTheDocument();
		const toggle = page.getByRole('button', { name: 'Translation: Off' });
		await expect.element(toggle).toHaveAttribute('aria-pressed', 'false');

		await toggle.click();
		await expect
			.element(page.getByRole('button', { name: 'Translation: FR' }))
			.toHaveAttribute('aria-pressed', 'true');
		await expect.element(page.getByText('Un', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Deux mots', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Exacte', { exact: true })).toBeVisible();
		expect(lyricsLayerChoice.value).toBe('translation:fr');

		await page.getByRole('button', { name: 'Translation: FR' }).click();
		await expect.element(page.getByText('Deux mots')).not.toBeInTheDocument();
		expect(lyricsLayerChoice.value).toBe('off');
	});

	it('seeks on click and Enter when seekable, and renders non-interactive lines when not seekable', async () => {
		const onseek = vi.fn();
		const screen = await renderWithQuery(LyricsView, {
			lyricsText: 'Wörding two (echo)\nRock & roll\nExact',
			lines: WORD_LINES,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: false,
			isSeekable: true,
			currentTime: 1.0,
			onseek
		});

		await page.getByRole('button', { name: /Rock & roll/ }).click();
		expect(onseek).toHaveBeenCalledWith(5.0);

		const line2 = page.getByRole('button', { name: /Exact/ });
		(line2.element() as HTMLElement).focus();
		await userEvent.keyboard('{Enter}');
		expect(onseek).toHaveBeenCalledWith(10.0);

		await screen.rerender({
			lyricsText: 'Wörding two (echo)\nRock & roll\nExact',
			lines: WORD_LINES,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: false,
			isSeekable: false,
			currentTime: 1.0,
			onseek
		});
		await expect.element(page.getByRole('button', { name: /Rock & roll/ })).not.toBeInTheDocument();
		await expect.element(page.getByText('Rock & roll')).toBeVisible();
	});

	it('skips continuous sweep progress under prefers-reduced-motion and renders plain/LRC fallbacks', async () => {
		await reduceMotion(true);

		const screen = await renderWithQuery(LyricsView, {
			lyricsText: 'Wörding two (echo)\nRock & roll',
			lines: WORD_LINES.slice(0, 2),
			agents: AGENTS,
			layers: [] as LyricLayer[],
			isSynced: true,
			isPlaying: false,
			isSeekable: true,
			currentTime: 1.25,
			onseek: vi.fn()
		});

		const activeWord = page.getByText('Wörd', { exact: true });
		await expect.element(activeWord).toHaveAttribute('data-word-state', 'active');
		await expect
			.poll(() => (activeWord.element() as HTMLElement).style.getPropertyValue('--word-progress'))
			.toBe('');
		await expect
			.poll(() => getComputedStyle(activeWord.element() as HTMLElement).backgroundImage)
			.toBe('none');

		// Plain line-synced LRC fallback (no word cues, no rAF).
		const rafSpy = vi.spyOn(window, 'requestAnimationFrame');
		await screen.rerender({
			lyricsText: 'Line one\nLine two',
			lines: [
				{ text: 'Line one', start_seconds: 1.0 },
				{ text: 'Line two', start_seconds: 4.0 }
			],
			agents: [],
			layers: [],
			isSynced: true,
			isPlaying: true,
			isSeekable: true,
			currentTime: 2.0,
			onseek: vi.fn()
		});
		await expect.element(page.getByText('Synced', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /Line one/ }))
			.toHaveAttribute('aria-current', 'true');
		expect(rafSpy).not.toHaveBeenCalled();

		// Unsynced plain text fallback with layers hides the footer layer toggle (no dead control).
		await screen.rerender({
			lyricsText: 'Plain unsynced verse\nSecond line',
			lines: [],
			agents: [],
			layers: LAYERS,
			isSynced: false,
			isPlaying: false,
			isSeekable: false,
			currentTime: 0
		});
		await expect.element(page.getByText(/Plain unsynced verse/)).toBeVisible();
		await expect.element(page.getByRole('button', { name: /Translation/ })).not.toBeInTheDocument();
	});

	it('renders background-only timed lines without an empty marker and keeps blank timed lines non-interactive', async () => {
		const onseek = vi.fn();
		const linesWithBgOnlyAndBlank: LyricLine[] = [
			{
				text: '(ooh)',
				start_seconds: 2.0,
				end_seconds: 4.0,
				cue_lines: [
					{
						agent: 2,
						text: '(ooh)',
						words: [{ text: '(ooh)', start_seconds: 2.0, end_seconds: 4.0 }]
					}
				]
			},
			{
				text: '',
				start_seconds: 6.0
			},
			{
				text: 'Back in',
				start_seconds: 9.0
			}
		];

		const screen = await renderWithQuery(LyricsView, {
			lyricsText: '(ooh)\n\nBack in',
			lines: linesWithBgOnlyAndBlank,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: false,
			isSeekable: true,
			currentTime: 2.5,
			onseek
		});

		const bgOnlyBtn = page.getByRole('button', { name: '(ooh)' });
		await expect.element(bgOnlyBtn).toBeVisible();
		await expect.element(bgOnlyBtn).toHaveAttribute('aria-current', 'true');
		expect(bgOnlyBtn.element().querySelector('.dn-lyric__marker')).toBeNull();
		expect(
			(page.getByText('(ooh)', { exact: true }).element() as HTMLElement).style.getPropertyValue(
				'--word-progress'
			)
		).toBe('');

		await bgOnlyBtn.click();
		expect(onseek).toHaveBeenCalledWith(2.0);

		// Blank timed line at index 1 must never produce a nameless button or empty marker.
		await screen.rerender({
			lyricsText: '(ooh)\n\nBack in',
			lines: linesWithBgOnlyAndBlank,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: false,
			isSeekable: true,
			currentTime: 6.5,
			onseek
		});
		const allLineButtons = document.querySelectorAll('.dn-lyric[type="button"]');
		expect(allLineButtons.length).toBe(2);
		for (const btn of await page.getByRole('button').all()) {
			const accessible =
				btn.element().textContent?.trim() || btn.element().getAttribute('aria-label') || '';
			expect(accessible.length).toBeGreaterThan(0);
		}
		const blankSpacer = document.querySelector<HTMLElement>('[data-line="1"]');
		expect(blankSpacer?.tagName).toBe('DIV');
		expect(blankSpacer?.classList.contains('dn-lyric--now')).toBe(false);
		expect(blankSpacer?.querySelector('.dn-lyric__marker')).toBeNull();
	});

	it('seeks to exact word timestamps on word click (active and inactive), falls back to line start on keyboard, and respects isSeekable=false', async () => {
		const onseek = vi.fn();
		const screen = await renderWithQuery(LyricsView, {
			lyricsText: 'Wörding two (echo)\nRock & roll\nExact',
			lines: WORD_LINES,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: false,
			isSeekable: true,
			currentTime: 1.2,
			trackKey: 1,
			onseek
		});

		// Click a word on the active line -> seeks to that word's start_seconds (2.0), not line start (1.0).
		await page.getByText('two', { exact: true }).click();
		expect(onseek).toHaveBeenLastCalledWith(2.0);

		// Click a word on an inactive line -> seeks to that word's start_seconds (6.0), not line start (5.0).
		await page.getByText('& roll', { exact: true }).click();
		expect(onseek).toHaveBeenLastCalledWith(6.0);

		// Single semantic button per line (zero nested buttons).
		const lineBtn = page.getByRole('button', { name: /Rock & roll/ });
		expect(lineBtn.element().querySelectorAll('button')).toHaveLength(0);

		// Keyboard Enter on the line button falls back to the line start_seconds (5.0).
		(lineBtn.element() as HTMLElement).focus();
		await userEvent.keyboard('{Enter}');
		expect(onseek).toHaveBeenLastCalledWith(5.0);

		// When locked / non-seekable, word click attributes are removed and onseek does not fire.
		onseek.mockClear();
		await screen.rerender({
			lyricsText: 'Wörding two (echo)\nRock & roll\nExact',
			lines: WORD_LINES,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: false,
			isSeekable: false,
			currentTime: 1.2,
			trackKey: 2,
			onseek
		});
		await page.getByText('two', { exact: true }).click();
		expect(onseek).not.toHaveBeenCalled();
	});

	it('renders instrumental interlude dots, overlapping duet lines, RTL dir=auto, and +-50ms sync nudge', async () => {
		const duetAndGapLines: LyricLine[] = [
			{
				text: 'مرحبا بالعالم 🎵',
				start_seconds: 5.0,
				end_seconds: 10.0,
				cue_lines: [
					{
						agent: 0,
						text: 'مرحبا بالعالم 🎵',
						words: [{ text: 'مرحبا بالعالم 🎵', start_seconds: 5.0, end_seconds: 10.0 }]
					}
				]
			},
			{
				text: 'Overlap harmony',
				start_seconds: 8.0,
				end_seconds: 11.0,
				cue_lines: [
					{
						agent: 1,
						text: 'Overlap harmony',
						words: [{ text: 'Overlap harmony', start_seconds: 8.0, end_seconds: 11.0 }]
					}
				]
			},
			{
				text: 'After solo',
				start_seconds: 20.0,
				end_seconds: 24.0
			}
		];

		// Pre-song lead-in before 5.0s -> interlude dots visible.
		const screen = await renderWithQuery(LyricsView, {
			lyricsText: 'مرحبا بالعالم 🎵\nOverlap harmony\nAfter solo',
			lines: duetAndGapLines,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: true,
			isSeekable: true,
			currentTime: 1.5,
			trackKey: 99,
			onseek: vi.fn()
		});
		await expect.element(page.getByTestId('lyrics-interlude')).toBeVisible();

		// Overlapping duet at 9.0s -> BOTH line 0 (5..10s) and line 1 (8..11s) stay active!
		await screen.rerender({
			lyricsText: 'مرحبا بالعالم 🎵\nOverlap harmony\nAfter solo',
			lines: duetAndGapLines,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: false,
			isSeekable: true,
			currentTime: 9.0,
			trackKey: 99,
			onseek: vi.fn()
		});
		const line0 = page.getByRole('button', { name: /مرحبا بالعالم/ });
		const line1 = page.getByRole('button', { name: /Overlap harmony/ });
		await expect.element(line0).toHaveAttribute('aria-current', 'true');
		await expect.element(line1).toHaveAttribute('aria-current', 'true');
		expect(line0.element().querySelector('[dir="auto"]')).not.toBeNull();

		// Mid-song instrumental gap (between 11.0s and 20.0s) -> interlude indicator appears.
		await screen.rerender({
			lyricsText: 'مرحبا بالعالم 🎵\nOverlap harmony\nAfter solo',
			lines: duetAndGapLines,
			agents: AGENTS,
			layers: [],
			isSynced: true,
			isPlaying: true,
			isSeekable: true,
			currentTime: 14.0,
			trackKey: 99,
			onseek: vi.fn()
		});
		await expect.element(page.getByTestId('lyrics-interlude')).toBeVisible();

		// Sync nudge buttons adjust timing by +-50ms.
		await page.getByRole('button', { name: /Advance lyrics/i }).click();
		await expect.element(page.getByText('+50 ms')).toBeVisible();
		await page.getByRole('button', { name: /Delay lyrics/i }).click();
		await expect.element(page.getByText('0 ms')).toBeVisible();
	});
});
