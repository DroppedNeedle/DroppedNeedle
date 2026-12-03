import { describe, expect, it } from 'vitest';
import { DEFAULT_TONES, storyTones } from './storyPalette';
import { COVER } from './shareImage/palette';

/** A cover of `n` pixels of one colour. */
function fill(hex: string, n = 16): number[] {
	const rgb = [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16));
	return Array.from({ length: n }, () => [...rgb, 255]).flat();
}

const tone = (n: number) => COVER[String(n)] ?? '';

describe('storyTones', () => {
	it('leads with the colour the top covers use most, weighed by rank', () => {
		const tones = storyTones([
			{ data: fill(tone(6)), weight: 5 },
			{ data: fill(tone(4)), weight: 1 },
			{ data: [...fill(tone(4), 8), ...fill(tone(2), 8)], weight: 2 }
		]);
		expect(tones.slice(0, 3)).toEqual([6, 4, 2]);
	});

	it('fills a year of one colour from that colour’s neighbours', () => {
		expect(storyTones([{ data: fill('#f53a96'), weight: 5 }])).toEqual([2, 3, 1, 4]);
	});

	it('reads greys, black and white as no colour, and takes the palette order', () => {
		const grey = [...fill('#808080'), ...fill('#000000'), ...fill('#ffffff')];
		expect(storyTones([{ data: grey, weight: 5 }])).toEqual(DEFAULT_TONES);
		expect(storyTones([])).toEqual(DEFAULT_TONES);
	});

	it('lets a grey cover take nothing from the colourful ones', () => {
		const tones = storyTones([
			{ data: fill('#808080'), weight: 5 },
			{ data: fill(tone(5)), weight: 1 }
		]);
		expect(tones[0]).toBe(5);
	});
});
