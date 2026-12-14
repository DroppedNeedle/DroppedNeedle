import { describe, expect, it } from 'vitest';
import { pickCoverTint } from './coverTint';

function solidPixels(
	count: number,
	...runs: [number, number, number, number?][]
): Uint8ClampedArray {
	const out = new Uint8ClampedArray(count * 4);
	const perRun = Math.floor(count / runs.length);
	for (let i = 0; i < count; i++) {
		const [r, g, b, a = 255] = runs[Math.min(runs.length - 1, Math.floor(i / perRun))];
		out[i * 4] = r;
		out[i * 4 + 1] = g;
		out[i * 4 + 2] = b;
		out[i * 4 + 3] = a;
	}
	return out;
}

describe('pickCoverTint', () => {
	it('picks a real colour from a half-red, half-blue cover instead of purple', () => {
		const px = solidPixels(32 * 32, [217, 35, 50], [27, 85, 201]);
		expect(pickCoverTint(px)).toBe('rgb(217 35 50)');
	});

	it('falls back to the weighted average for grey covers and null for no pixels', () => {
		const px = solidPixels(32 * 32, [125, 129, 133], [94, 98, 102]);
		expect(pickCoverTint(px)).toBe('rgb(111 115 119)');
		expect(pickCoverTint(new Uint8ClampedArray(0))).toBeNull();
	});
});
