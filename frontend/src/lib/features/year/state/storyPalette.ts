// The story's colours, taken from the year's own covers. Each cover's
// pixels are matched to the nearest of the placeholder palette's seven
// colours (--color-cover-1..7, copied in shareImage/palette.ts), so the
// story stays in the app's colours and its dark ink stays readable.
import { COVER } from './shareImage/palette';

/** The colours in their palette order, for a year with no covers to read. */
export const DEFAULT_TONES = [1, 2, 3, 4, 5, 6, 7];

/** How many colours a year needs; fewer are filled from the palette. */
const WANTED = 4;
/** A colour counts only once it holds this share of the year's colour. */
const MIN_SHARE = 0.05;
/** Pixels greyer or darker or paler than these say nothing about the colour. */
const MIN_CHROMA = 0.05;
const MIN_LIGHT = 0.25;
const MAX_LIGHT = 0.95;

export interface WeightedPixels {
	/** RGBA bytes, as ImageData gives them. */
	data: ArrayLike<number>;
	weight: number;
}

type Lab = [number, number, number];

const linear = (c: number) => {
	const v = c / 255;
	return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
};

/** sRGB bytes to OKLab. */
function oklab(r: number, g: number, b: number): Lab {
	const [lr, lg, lb] = [linear(r), linear(g), linear(b)];
	const l = Math.cbrt(0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb);
	const m = Math.cbrt(0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb);
	const s = Math.cbrt(0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb);
	return [
		0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
		1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
		0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s
	];
}

const TONES: Lab[] = DEFAULT_TONES.map((tone) => {
	const hex = COVER[String(tone)] ?? '#000000';
	return oklab(
		parseInt(hex.slice(1, 3), 16),
		parseInt(hex.slice(3, 5), 16),
		parseInt(hex.slice(5, 7), 16)
	);
});

function nearest([l, a, b]: Lab): number {
	let best = 0;
	let bestGap = Infinity;
	TONES.forEach(([tl, ta, tb], i) => {
		// Hue and chroma decide the match; lightness counts for less.
		const gap = 0.25 * (l - tl) ** 2 + (a - ta) ** 2 + (b - tb) ** 2;
		if (gap < bestGap) {
			bestGap = gap;
			best = i;
		}
	});
	return best + 1;
}

/** How much of each palette colour the covers hold, weighed. */
function tallyTones(covers: WeightedPixels[]): number[] {
	const tally = new Array<number>(DEFAULT_TONES.length).fill(0);
	for (const { data, weight } of covers) {
		const counts = new Array<number>(DEFAULT_TONES.length).fill(0);
		let seen = 0;
		for (let i = 0; i + 3 < data.length; i += 4) {
			if ((data[i + 3] ?? 0) < 128) continue;
			const lab = oklab(data[i] ?? 0, data[i + 1] ?? 0, data[i + 2] ?? 0);
			if (lab[0] < MIN_LIGHT || lab[0] > MAX_LIGHT || Math.hypot(lab[1], lab[2]) < MIN_CHROMA) {
				continue;
			}
			counts[nearest(lab) - 1] += 1;
			seen += 1;
		}
		if (seen === 0) continue;
		counts.forEach((n, i) => (tally[i] += (n / seen) * weight));
	}
	return tally;
}

/** The palette colour a picture holds most, or null for one with no colour (grey, black, white). */
export function mainTone(data: ArrayLike<number>): number | null {
	const tally = tallyTones([{ data, weight: 1 }]);
	const most = Math.max(...tally);
	return most > 0 ? tally.indexOf(most) + 1 : null;
}

/**
 * The year's colours, most used first: at least four, each 1 to 7. Covers
 * weigh as they are given; within a cover each colourful pixel counts once.
 * A year whose covers give fewer colours is filled with the palette's
 * neighbours of its main one, and a year with none takes the palette order.
 */
export function storyTones(covers: WeightedPixels[]): number[] {
	const tally = tallyTones(covers);
	const total = tally.reduce((sum, n) => sum + n, 0);
	if (total === 0) return [...DEFAULT_TONES];
	const tones = DEFAULT_TONES.filter((tone) => tally[tone - 1] / total >= MIN_SHARE).sort(
		(x, y) => tally[y - 1] - tally[x - 1] || x - y
	);
	const main = tones[0] ?? DEFAULT_TONES[0];
	const size = DEFAULT_TONES.length;
	for (let step = 1; tones.length < WANTED; step++) {
		for (const next of [main + step, main - step]) {
			const tone = ((((next - 1) % size) + size) % size) + 1;
			if (!tones.includes(tone) && tones.length < WANTED) tones.push(tone);
		}
	}
	return tones;
}
