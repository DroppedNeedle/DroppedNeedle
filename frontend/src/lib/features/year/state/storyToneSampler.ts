// Canvas cover palette sampling for Year Story: extracts dominant cover tones
// for the year's slides and per-month artist avatar rings.
import type { YearReview } from '../queries/year.svelte';
import type { LoadImage } from './shareImage';
import { albumArt, artistArt, songArt } from './storyCards';
import { mainTone, storyTones, type WeightedPixels } from './storyPalette';

/** A cover's colours, read small: its pixels as RGBA bytes. */
function pixels(image: ImageBitmap): Uint8ClampedArray | null {
	const canvas = document.createElement('canvas');
	canvas.width = canvas.height = 32;
	const ctx = canvas.getContext('2d', { willReadFrequently: true });
	if (!ctx) return null;
	ctx.drawImage(image, 0, 0, 32, 32);
	return ctx.getImageData(0, 0, 32, 32).data;
}

/**
 * Sample the year's cover palette from its top albums' covers weighed by rank
 * and its top songs' covers at half weight. Unreadable covers are skipped.
 */
export async function sampleYearTones(review: YearReview, load: LoadImage): Promise<number[]> {
	const picks: [string | null, number][] = [
		...review.top_albums
			.slice(0, 5)
			.map((a, i): [string | null, number] => [albumArt(a).path, 5 - i]),
		...review.top_songs
			.slice(0, 5)
			.map((s, i): [string | null, number] => [songArt(s).path, (5 - i) / 2])
	];
	const read = await Promise.all(
		picks.map(async ([path, weight]): Promise<WeightedPixels | null> => {
			const image = path ? await load(path) : null;
			const data = image ? pixels(image) : null;
			return data ? { data, weight } : null;
		})
	);
	return storyTones(read.filter((cover) => cover !== null));
}

/**
 * Sample each month's artist photo ring colour, deduplicated by path so
 * repeated artists across months are decoded and sampled once.
 */
export async function sampleMonthTones(
	review: YearReview,
	load: LoadImage
): Promise<(number | null)[]> {
	const seen: Record<string, Promise<number | null>> = Object.create(null);
	const toneFor = (path: string) => {
		let pending = seen[path];
		if (!pending) {
			pending = load(path).then((image) => {
				const data = image ? pixels(image) : null;
				return data ? mainTone(data) : null;
			});
			seen[path] = pending;
		}
		return pending;
	};
	return Promise.all(
		review.month_artists.map((artist) => {
			const path = artist ? artistArt(artist).path : null;
			return path ? toneFor(path) : Promise.resolve(null);
		})
	);
}
