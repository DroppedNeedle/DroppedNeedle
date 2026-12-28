import '../../app.css';
import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import { dragSeekBar } from '$lib/test/seekBar';
import SeekBar from './SeekBar.svelte';

describe('SeekBar', () => {
	it('seeks once on release, clicks and arrow keys, stays off without a length, and ignores a drag from another song', async () => {
		const onseek = vi.fn();
		const { rerender } = await render(SeekBar, {
			trackKey: 'song-1',
			value: 10,
			duration: 0,
			class: 'w-64',
			onseek
		});
		const slider = page.getByRole('slider', { name: 'Seek' });
		await expect.element(slider).toBeDisabled();

		await rerender({ trackKey: 'song-1', value: 10, duration: 200, class: 'w-64', onseek });
		await expect.element(slider).toBeEnabled();

		const el = slider.element() as HTMLInputElement;
		await dragSeekBar(el, 0.75);
		expect(onseek).toHaveBeenCalledTimes(1);
		expect(Math.abs(onseek.mock.calls[0][0] - 150)).toBeLessThan(15);

		// Click and arrow key each fire one seek.
		onseek.mockClear();
		const { width, height } = el.getBoundingClientRect();
		await userEvent.click(el, { position: { x: width / 2, y: height / 2 } } as never);
		expect(onseek).toHaveBeenCalledTimes(1);
		expect(Math.abs(onseek.mock.calls[0][0] - 100)).toBeLessThan(15);

		onseek.mockClear();
		el.focus();
		await userEvent.keyboard('{ArrowRight}');
		expect(onseek).toHaveBeenCalledTimes(1);
		expect(onseek.mock.calls[0][0]).toBeGreaterThan(10);

		// A drag held across a song change previews only the first song and does not seek the next.
		onseek.mockClear();
		el.value = '120';
		el.dispatchEvent(new Event('input', { bubbles: true }));
		await expect.element(slider).toHaveAttribute('aria-valuetext', '2:00 of 3:20');

		await rerender({ trackKey: 'song-2', value: 0, duration: 200, class: 'w-64', onseek });
		await expect.element(slider).toHaveAttribute('aria-valuetext', '0:00 of 3:20');
		el.dispatchEvent(new Event('change', { bubbles: true }));
		expect(onseek).not.toHaveBeenCalled();

		// A drag interrupted when the bar goes off is forgotten when it comes back on.
		el.value = '120';
		el.dispatchEvent(new Event('input', { bubbles: true }));
		await expect.element(slider).toHaveAttribute('aria-valuetext', '2:00 of 3:20');

		await rerender({
			trackKey: 'song-2',
			value: 40,
			duration: 200,
			disabled: true,
			class: 'w-64',
			onseek
		});
		await expect.element(slider).toBeDisabled();
		await rerender({
			trackKey: 'song-2',
			value: 40,
			duration: 200,
			disabled: false,
			class: 'w-64',
			onseek
		});
		await expect.element(slider).toHaveAttribute('aria-valuetext', '0:40 of 3:20');
		expect(Number(el.value)).toBe(40);
	});

	it('renders the hardware waveform backdrop and Smart Fade zone (>= 2s) while preserving seek', async () => {
		const onseek = vi.fn();
		const peaks = Array.from({ length: 80 }, (_, i) => Math.round(40 + (i % 10) * 20));
		const { rerender } = await render(SeekBar, {
			trackKey: 'wave-1',
			value: 50,
			duration: 200,
			peaks,
			fadeZone: { start: 185, end: 193 },
			class: 'w-64',
			onseek
		});

		const wave = page.getByTestId('seek-waveform');
		const fadeZone = page.getByTestId('seek-fade-zone');
		await expect.element(wave).toBeInTheDocument();
		expect(wave.element().querySelectorAll('path')).toHaveLength(2);
		await expect.element(fadeZone).toBeInTheDocument();

		const slider = page.getByRole('slider', { name: 'Seek' });
		const el = slider.element() as HTMLInputElement;
		await dragSeekBar(el, 0.5);
		expect(onseek).toHaveBeenCalledTimes(1);
		expect(Math.abs(onseek.mock.calls[0][0] - 100)).toBeLessThan(15);

		// A Smart Fade zone shorter than 2 seconds is omitted.
		await rerender({
			trackKey: 'wave-1',
			value: 50,
			duration: 200,
			peaks,
			fadeZone: { start: 198.5, end: 200 },
			class: 'w-64',
			onseek
		});
		await expect.element(wave).toBeInTheDocument();
		await expect.element(fadeZone).not.toBeInTheDocument();

		// Null peaks falls back cleanly to the hairline rail without an SVG backdrop.
		await rerender({
			trackKey: 'wave-1',
			value: 50,
			duration: 200,
			peaks: null,
			fadeZone: null,
			class: 'w-64',
			onseek
		});
		await expect.element(wave).not.toBeInTheDocument();
	});
});
