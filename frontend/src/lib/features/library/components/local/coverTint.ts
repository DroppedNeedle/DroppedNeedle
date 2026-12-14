// Picks one colour from the playing cover for the deck's glow and coloured
// vinyl: the strongest 20-degree hue group among colourful pixels, falling
// back to the weighted average when none is strong enough. A cover that fails
// to load is not cached so it gets its colour next time it plays; a cover that
// loads with no usable pixels is remembered as null.
const cache = new Map<string, string | null>();
const HUE_BINS = 18;

function rgbToHsv(r: number, g: number, b: number) {
	const rn = r / 255;
	const gn = g / 255;
	const bn = b / 255;
	const max = Math.max(rn, gn, bn);
	const min = Math.min(rn, gn, bn);
	const chroma = max - min;
	let h = 0;
	if (chroma > 0) {
		if (max === rn) h = ((gn - bn) / chroma) % 6;
		else if (max === gn) h = (bn - rn) / chroma + 2;
		else h = (rn - gn) / chroma + 4;
		h *= 60;
		if (h < 0) h += 360;
	}
	const s = max === 0 ? 0 : chroma / max;
	return { h, s, v: max, chroma };
}

export function pickCoverTint(px: Uint8ClampedArray): string | null {
	const bins = Array.from({ length: HUE_BINS }, () => ({ r: 0, g: 0, b: 0, w: 0 }));
	let avgR = 0;
	let avgG = 0;
	let avgB = 0;
	let avgW = 0;

	for (let i = 0; i < px.length; i += 4) {
		if (px[i + 3] < 128) continue;
		const r = px[i];
		const g = px[i + 1];
		const b = px[i + 2];
		const max = Math.max(r, g, b);
		const min = Math.min(r, g, b);
		const fw = 0.15 + (max - min) / 255 + max / 510;
		avgR += r * fw;
		avgG += g * fw;
		avgB += b * fw;
		avgW += fw;

		const hsv = rgbToHsv(r, g, b);
		if (hsv.chroma < 0.14 || hsv.s < 0.18 || hsv.v < 0.12) continue;
		const bin = Math.floor((hsv.h % 360) / (360 / HUE_BINS)) % HUE_BINS;
		const w = hsv.chroma * (0.4 + 0.6 * hsv.v);
		bins[bin].r += r * w;
		bins[bin].g += g * w;
		bins[bin].b += b * w;
		bins[bin].w += w;
	}

	let top = bins[0];
	for (let i = 1; i < bins.length; i++) {
		if (bins[i].w > top.w) top = bins[i];
	}

	const minBinWeight = (px.length / 4) * 0.015;
	if (top.w > 0 && top.w >= minBinWeight) {
		return `rgb(${Math.round(top.r / top.w)} ${Math.round(top.g / top.w)} ${Math.round(top.b / top.w)})`;
	}
	if (!avgW) return null;
	return `rgb(${Math.round(avgR / avgW)} ${Math.round(avgG / avgW)} ${Math.round(avgB / avgW)})`;
}

export function coverTint(url: string): Promise<string | null> {
	if (cache.has(url)) return Promise.resolve(cache.get(url) ?? null);
	return new Promise((resolve) => {
		const img = new Image();
		img.crossOrigin = 'anonymous';
		img.decoding = 'async';
		img.onerror = () => resolve(null);
		img.onload = () => {
			try {
				const size = 32;
				const canvas = document.createElement('canvas');
				canvas.width = size;
				canvas.height = size;
				const ctx = canvas.getContext('2d', { willReadFrequently: true });
				if (!ctx) return resolve(null);
				ctx.drawImage(img, 0, 0, size, size);
				const tint = pickCoverTint(ctx.getImageData(0, 0, size, size).data);
				cache.set(url, tint);
				resolve(tint);
			} catch {
				resolve(null);
			}
		};
		img.src = url;
	});
}
