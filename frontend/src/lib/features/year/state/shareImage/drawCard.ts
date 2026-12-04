import {
	STORY_NAME,
	type StoryArt,
	type StoryCard,
	type StoryMonth,
	type StoryPlaylist,
	type StoryTicket
} from '../storyCards';
import type { LoadImage } from './loadImage';
import { COVER, COVER_INK, INK } from './palette';
import { capHeight, drawCover, drawText, loadFaces, textWidth, type Face } from './paint';

type Ctx = CanvasRenderingContext2D;

const W = 1080;
const H = 1920;
const MARGIN = 96;
const INNER = W - MARGIN * 2;
const DEG = Math.PI / 180;
/** Footer baseline starts at H - 120; keep all card content clear above this y. */
const FOOT_GUARD = H - 170;

const BRAND: Face = { family: 'mono', weight: 600, size: 28, spacing: 6 };
const TAPE: Face = { family: 'mono', weight: 700, size: 32, spacing: 5 };
const HEADLINE: Face = { family: 'display', weight: 400, size: 150, spacing: 2 };
const HEADLINE_SMALL: Face = { family: 'display', weight: 400, size: 104, spacing: 2 };
const LINE: Face = { family: 'sans', weight: 700, size: 44 };
const RANK: Face = { family: 'display', weight: 400, size: 76 };
const NAME: Face = { family: 'sans', weight: 700, size: 46 };
const SUB: Face = { family: 'mono', weight: 600, size: 28, spacing: 3 };
const TICKET_TITLE: Face = { family: 'display', weight: 400, size: 88, spacing: 1 };
const TICKET_SMALL: Face = { family: 'mono', weight: 700, size: 24, spacing: 3 };
const TICKET_ITEM: Face = { family: 'sans', weight: 700, size: 32 };
const TICKET_FIRST: Face = { family: 'sans', weight: 700, size: 36 };
const TICKET_RANK: Face = { family: 'mono', weight: 700, size: 28 };
const STAT: Face = { family: 'display', weight: 400, size: 60 };
const INITIALS: Face = { family: 'display', weight: 400, size: 360, spacing: 8 };
const MONTH_META: Face = { family: 'mono', weight: 600, size: 24, spacing: 2 };
const MONTH_TAG: Face = { family: 'mono', weight: 700, size: 19, spacing: 1 };
const MONTH_NAME: Face = { family: 'sans', weight: 700, size: 32 };

const tone = (n: number) => COVER[String(n)] ?? COVER['1'];

/** Break one long spaceless token (e.g. CJK) across lines that fit `width`. */
function breakToken(ctx: Ctx, word: string, face: Face, width: number): string[] {
	const parts: string[] = [];
	let current = '';
	for (const char of [...word]) {
		const candidate = current + char;
		if (current && textWidth(ctx, candidate, face) > width) {
			parts.push(current);
			current = char;
		} else {
			current = candidate;
		}
	}
	if (current) parts.push(current);
	return parts;
}

/**
 * The text broken into at most `max` lines of `width`; spaceless CJK or very
 * long words break safely across characters, and any overflow on the final
 * line is cut with an ellipsis by `drawText`.
 */
function wrap(ctx: Ctx, text: string, face: Face, width: number, max: number): string[] {
	const lines: string[] = [];
	let line = '';
	for (const word of text.split(/\s+/).filter(Boolean)) {
		const next = line ? `${line} ${word}` : word;
		if (textWidth(ctx, next, face) <= width) {
			line = next;
			continue;
		}
		if (line) {
			lines.push(line);
		}
		if (textWidth(ctx, word, face) <= width) {
			line = word;
		} else {
			const broken = breakToken(ctx, word, face, width);
			for (let i = 0; i < broken.length - 1; i++) {
				lines.push(broken[i] ?? '');
			}
			line = broken[broken.length - 1] ?? '';
		}
	}
	if (line) lines.push(line);
	if (lines.length <= max) return lines;
	return [...lines.slice(0, max - 1), lines.slice(max - 1).join(' ')];
}

function roundRect(ctx: Ctx, x: number, y: number, w: number, h: number, r: number, fill: string) {
	ctx.fillStyle = fill;
	ctx.beginPath();
	ctx.roundRect(x, y, w, h, r);
	ctx.fill();
}

function circle(ctx: Ctx, cx: number, cy: number, r: number, fill: string) {
	ctx.fillStyle = fill;
	ctx.beginPath();
	ctx.arc(cx, cy, r, 0, Math.PI * 2);
	ctx.fill();
}

/** A colour with some transparency, from a #rrggbb. */
function alpha(hex: string, a: number): string {
	const n = parseInt(hex.slice(1), 16);
	return `rgb(${(n >> 16) & 255} ${(n >> 8) & 255} ${n & 255} / ${a})`;
}

/** Corner-only halftone dots in the top-right corner, never behind text or controls. */
function drawDots(ctx: Ctx, colour: string) {
	const cell = 24;
	const span = 340;
	const startX = W - span;
	ctx.fillStyle = colour;
	for (let y = cell / 2; y < span; y += cell) {
		for (let x = startX + cell / 2; x < W; x += cell) {
			const dist = Math.hypot(W - x, y) / span;
			const fade = Math.max(0, 1 - dist / 0.78);
			if (fade <= 0.05) continue;
			ctx.globalAlpha = fade;
			ctx.beginPath();
			ctx.arc(x, y, 3.4, 0, Math.PI * 2);
			ctx.fill();
		}
	}
	ctx.globalAlpha = 1;
}

function initialsOf(name: string): string {
	return (
		name
			.split(/\s+/)
			.filter((word) => /\p{L}|\p{N}/u.test(word))
			.slice(0, 2)
			.map((word) => Array.from(word)[0])
			.join('')
			.toUpperCase() || '?'
	);
}

/**
 * Large grayscale halftone portrait starting below the top brand line of the
 * No. 1 artist card, fading smoothly into solid dark stock at both top and
 * bottom. Matches HalftonePhoto fade="vertical" in the live story.
 */
function drawHalftoneTop(ctx: Ctx, photo: ImageBitmap | null, name: string) {
	const top = 170;
	const height = Math.round(H * 0.62) - top;
	const cell = 6;
	const cols = Math.ceil(W / cell);
	const rows = Math.ceil(height / cell);
	let light: Uint8ClampedArray | null = null;
	if (photo) {
		const sample = document.createElement('canvas');
		sample.width = cols;
		sample.height = rows;
		const sctx = sample.getContext('2d', { willReadFrequently: true });
		if (sctx) {
			sctx.imageSmoothingQuality = 'high';
			const scale = Math.max(cols / photo.width, rows / photo.height);
			const sw = cols / scale;
			const sh = rows / scale;
			// Focus slightly toward the top (22%) as HalftonePhoto does for portraits.
			const sy = (photo.height - sh) * 0.22;
			sctx.drawImage(photo, (photo.width - sw) / 2, sy, sw, sh, 0, 0, cols, rows);
			light = sctx.getImageData(0, 0, cols, rows).data;
		}
	}
	ctx.save();
	ctx.fillStyle = light ? INK.text : INK.acid;
	for (let row = 0; row < rows; row++) {
		const relY = row * cell + cell / 2;
		const y = top + relY;
		const ratio = relY / height;
		// Fade the top 12% in and the bottom 45% out into solid dark stock.
		const topFade = ratio < 0.12 ? ratio / 0.12 : 1;
		const bottomFade = ratio <= 0.55 ? 1 : Math.max(0, 1 - (ratio - 0.55) / 0.45);
		const vFade = Math.min(topFade, bottomFade);
		if (vFade <= 0.02) continue;
		for (let col = 0; col < cols; col++) {
			const x = col * cell + cell / 2;
			let level: number;
			if (light) {
				const i = (row * cols + col) * 4;
				const lum = (0.2126 * light[i] + 0.7152 * light[i + 1] + 0.0722 * light[i + 2]) / 255;
				// High-contrast monochrome dot print matching HalftonePhoto's contrast boost.
				level = Math.min(1, Math.max(0, (lum - 0.14) * 1.45));
			} else {
				const dx = (x - W * 0.55) / (W * 0.55);
				const dy = (relY - height * 0.42) / (height * 0.55);
				const radial = Math.max(0, 1 - Math.hypot(dx, dy));
				level = radial * 0.4;
			}
			const r = (cell / 2) * Math.sqrt(level) * vFade;
			if (r < 0.4) continue;
			ctx.globalAlpha = (light ? 0.85 : 0.42) * vFade;
			ctx.beginPath();
			ctx.arc(x, y, r, 0, Math.PI * 2);
			ctx.fill();
		}
	}
	ctx.restore();
	if (!light) {
		const text = initialsOf(name);
		drawText(ctx, text, INITIALS, W / 2, top + height * 0.48 - capHeight(ctx, INITIALS) / 2, {
			color: alpha(INK.text, 0.14),
			align: 'center'
		});
	}
}

/** A torn tape label centred on `cx`, its top at `top`; answers its height. */
function drawTape(ctx: Ctx, text: string, cx: number, top: number, look: 'acid' | 'ink'): number {
	const label = text.toUpperCase();
	const padX = 34;
	const h = capHeight(ctx, TAPE) + 40;
	const w = textWidth(ctx, label, TAPE) + padX * 2;
	ctx.save();
	ctx.translate(cx, top + h / 2);
	ctx.rotate((look === 'acid' ? -2.5 : 2) * DEG);
	ctx.shadowColor = 'rgb(0 0 0 / 0.2)';
	ctx.shadowBlur = 8;
	ctx.fillStyle = look === 'acid' ? INK.acid : COVER_INK.saturated;
	const x = -w / 2;
	const y = -h / 2;
	ctx.beginPath();
	ctx.moveTo(x, y + h * 0.06);
	ctx.lineTo(x + w * 0.03, y);
	ctx.lineTo(x + w * 0.97, y + h * 0.04);
	ctx.lineTo(x + w, y);
	ctx.lineTo(x + w * 0.99, y + h / 2);
	ctx.lineTo(x + w, y + h);
	ctx.lineTo(x + w * 0.96, y + h * 0.94);
	ctx.lineTo(x + w * 0.02, y + h);
	ctx.lineTo(x, y + h * 0.92);
	ctx.lineTo(x + w * 0.015, y + h / 2);
	ctx.closePath();
	ctx.fill();
	ctx.shadowColor = 'transparent';
	drawText(ctx, label, TAPE, 0, -capHeight(ctx, TAPE) / 2, {
		color: look === 'acid' ? INK.acidInk : COVER_INK.pale,
		align: 'center'
	});
	ctx.restore();
	return h;
}

/** A record: grooves on black, the acid label with its ring and the spindle hole. */
function drawRecord(ctx: Ctx, cx: number, cy: number, r: number) {
	ctx.save();
	ctx.shadowColor = 'rgb(0 0 0 / 0.5)';
	ctx.shadowBlur = 40;
	ctx.shadowOffsetY = 18;
	circle(ctx, cx, cy, r, INK.vinyl);
	ctx.restore();
	ctx.strokeStyle = INK.groove;
	ctx.lineWidth = 2;
	for (let groove = r - 12; groove > r * 0.36; groove -= 9) {
		ctx.beginPath();
		ctx.arc(cx, cy, groove, 0, Math.PI * 2);
		ctx.stroke();
	}
	circle(ctx, cx, cy, r * 0.31, INK.acid);
	ctx.strokeStyle = alpha(INK.acidInk, 0.35);
	ctx.lineWidth = r * 0.012;
	ctx.beginPath();
	ctx.arc(cx, cy, r * 0.28, 0, Math.PI * 2);
	ctx.stroke();
	circle(ctx, cx, cy, r * 0.02, INK.page);
}

/** A picture square or round, with a paper edge and a lifted shadow. */
function drawPicture(
	ctx: Ctx,
	image: ImageBitmap | null,
	art: StoryArt,
	x: number,
	y: number,
	size: number,
	edge: number,
	ringColour?: string
) {
	ctx.save();
	if (!ringColour) {
		ctx.shadowColor = 'rgb(0 0 0 / 0.45)';
		ctx.shadowBlur = size * 0.08;
		ctx.shadowOffsetY = size * 0.03;
	}
	if (art.round) circle(ctx, x + size / 2, y + size / 2, size / 2, ringColour ?? COVER_INK.pale);
	else if (edge > 0) roundRect(ctx, x, y, size, size, 6, COVER_INK.pale);
	ctx.restore();
	ctx.save();
	const inner = size - edge * 2;
	ctx.beginPath();
	if (art.round) ctx.arc(x + size / 2, y + size / 2, inner / 2, 0, Math.PI * 2);
	else ctx.rect(x + edge, y + edge, inner, inner);
	ctx.clip();
	drawCover(ctx, image, art.seed, x + edge, y + edge, inner, inner);
	ctx.restore();
}

/** The No. 1's sleeve: the paper cover, tilted, with its record slid out to the right. */
function drawSleeve(ctx: Ctx, image: ImageBitmap | null, art: StoryArt, top: number, size: number) {
	const group = size * 1.36;
	const left = (W - group) / 2;
	const r = size * 0.47;
	drawRecord(ctx, left + size * 0.36 + r + size * 0.12, top + size / 2, r);
	ctx.save();
	ctx.translate(left + size / 2, top + size / 2);
	ctx.rotate(-1.5 * DEG);
	drawPicture(ctx, image, art, -size / 2, -size / 2, size, size * 0.025);
	ctx.restore();
}

/**
 * 2x6 stacked-cell grid for the Month-by-Month card: column-first order
 * (Jan-Jun left, Jul-Dec right), plain dark stock cells, 1px photo-colour
 * ring around circular avatars, acid artist name + "#1" tag, and an
 * explicit height cap so 12 months + 2-line subtitle never collide with the
 * footer at H - 120.
 */
function drawMonthsGrid(
	ctx: Ctx,
	months: StoryMonth[],
	images: Map<StoryArt, ImageBitmap | null>,
	top: number,
	maxBottom: number,
	draw: boolean
): number {
	const rows = Math.min(6, Math.ceil(months.length / 2));
	const gapX = 20;
	const gapY = 18;
	const left = MARGIN - 24;
	const gridW = W - left * 2;
	const colW = (gridW - gapX) / 2;
	const maxCellH = Math.floor((Math.max(240, maxBottom - top) - (rows - 1) * gapY) / rows);
	const cellH = Math.min(138, Math.max(92, maxCellH));
	const totalH = rows * cellH + (rows - 1) * gapY;
	if (!draw) return totalH;

	months.forEach((month, idx) => {
		const col = Math.floor(idx / rows);
		const row = idx % rows;
		const x = left + col * (colW + gapX);
		const y = top + row * (cellH + gapY);

		// Uniform 1px border on plain dark stock; no acid border even on month.top.
		roundRect(ctx, x, y, colW, cellH, 14, alpha(INK.text, 0.05));
		ctx.strokeStyle = alpha(INK.text, 0.14);
		ctx.lineWidth = 2;
		ctx.beginPath();
		ctx.roundRect(x, y, colW, cellH, 14);
		ctx.stroke();

		const pad = 16;
		const avatar = Math.min(72, cellH - 28);
		const ay = y + (cellH - avatar) / 2;
		drawPicture(
			ctx,
			images.get(month.art) ?? null,
			month.art,
			x + pad,
			ay,
			avatar,
			3,
			tone(month.tone)
		);

		const textX = x + pad + avatar + 16;
		const rightEdge = x + colW - pad;
		const availW = rightEdge - textX;
		const metaH = capHeight(ctx, MONTH_META);
		const nameH = capHeight(ctx, MONTH_NAME);
		const blockH = metaH + 16 + nameH;
		const metaY = y + (cellH - blockH) / 2;

		let minW = 0;
		if (month.minutes !== null) {
			const minText = `${month.minutes.toLocaleString()} MIN`;
			minW = drawText(ctx, minText, MONTH_META, rightEdge, metaY, {
				color: INK.muted,
				align: 'right'
			});
		}
		const labelW = drawText(ctx, month.label, MONTH_META, textX, metaY, { color: INK.muted });
		if (month.top) {
			const tag = '#1';
			const tagW = textWidth(ctx, tag, MONTH_TAG) + 14;
			const tagH = capHeight(ctx, MONTH_TAG) + 10;
			const tagX = textX + labelW + 10;
			const tagMaxX = rightEdge - (minW > 0 ? minW + 10 : 0);
			if (tagX + tagW <= tagMaxX) {
				const tagY = metaY + (metaH - tagH) / 2;
				roundRect(ctx, tagX, tagY, tagW, tagH, 5, INK.acid);
				drawText(ctx, tag, MONTH_TAG, tagX + 7, tagY + 5, { color: INK.acidInk });
			}
		}

		drawText(ctx, month.name, MONTH_NAME, textX, metaY + metaH + 16, {
			color: month.top ? INK.acid : INK.text,
			maxWidth: availW
		});
	});
	return totalH;
}

/** The year's playlist cover: mirrors kit PlaylistMosaic without darkening the art. */
function drawPlaylistCover(
	ctx: Ctx,
	playlist: StoryPlaylist,
	urls: string[],
	images: Map<string, ImageBitmap | null>,
	top: number,
	size: number
) {
	const left = (W - size) / 2;
	const radius = 24;
	ctx.save();
	ctx.shadowColor = alpha(INK.vinyl, 0.55);
	ctx.shadowBlur = 48;
	ctx.shadowOffsetY = 20;
	roundRect(ctx, left, top, size, size, radius, INK.vinyl);
	ctx.restore();
	ctx.save();
	ctx.beginPath();
	ctx.roundRect(left, top, size, size, radius);
	ctx.clip();
	if (playlist.customCoverUrl) {
		drawCover(ctx, images.get(playlist.customCoverUrl) ?? null, playlist.id, left, top, size, size);
	} else if (urls.length >= 2) {
		const cols = 2;
		const rows = urls.length >= 3 ? 2 : 1;
		const cellW = size / cols;
		const cellH = size / rows;
		const total = cols * rows;
		for (let i = 0; i < total; i++) {
			const x = left + (i % cols) * cellW;
			const y = top + Math.floor(i / cols) * cellH;
			const url = urls[i];
			drawCover(
				ctx,
				url ? (images.get(url) ?? null) : null,
				url ?? playlist.id,
				x,
				y,
				cellW,
				cellH
			);
		}
	} else if (urls.length === 1) {
		const url = urls[0]!;
		drawCover(ctx, images.get(url) ?? null, url, left, top, size, size);
	} else {
		drawCover(ctx, null, playlist.id, left, top, size, size);
	}
	ctx.restore();
	ctx.strokeStyle = alpha(INK.text, 0.16);
	ctx.lineWidth = 2;
	ctx.beginPath();
	ctx.roundRect(left, top, size, size, radius);
	ctx.stroke();
}

/** The summary's ticket, `width` wide from `left`, its top at `top`; answers its height. */
function drawTicket(
	ctx: Ctx,
	ticket: StoryTicket,
	images: Map<StoryArt, ImageBitmap | null>,
	year: number,
	left: number,
	top: number,
	draw: boolean
): number {
	const width = W - left * 2;
	const pad = 28;
	const ink = COVER_INK.saturated;
	const paper = INK.paper;

	// The head: the covers, the name and the No. 1 artist's photo on acid.
	const headH = 264;
	const lists = ticket.lists;
	const columnW = (width - pad * 3) / 2;
	const itemH = (face: Face) => capHeight(ctx, face) + 18;
	const listH = (items: string[]) =>
		24 +
		capHeight(ctx, TICKET_SMALL) +
		30 +
		itemH(TICKET_FIRST) +
		(items.length - 1) * itemH(TICKET_ITEM) +
		16;
	const rows: (typeof lists)[] = [];
	for (let i = 0; i < lists.length; i += 2) rows.push(lists.slice(i, i + 2));
	const rowH = rows.map((row) => Math.max(...row.map((list) => listH(list.items))));
	const statH = capHeight(ctx, STAT) + capHeight(ctx, TICKET_SMALL) + 46;
	const statRows = Math.ceil(ticket.stats.length / 3);
	const footH = 108;
	const listsTotal = rowH.length > 0 ? pad + rowH.reduce((sum, h) => sum + h + 18, 0) : pad;
	const height = headH + listsTotal + statRows * (statH + 12) + pad + footH;
	if (!draw) return height;

	ctx.save();
	ctx.translate(W / 2, top + height / 2);
	ctx.rotate(-0.6 * DEG);
	ctx.translate(-W / 2, -(top + height / 2));
	ctx.save();
	ctx.shadowColor = 'rgb(0 0 0 / 0.55)';
	ctx.shadowBlur = 60;
	ctx.shadowOffsetY = 26;
	roundRect(ctx, left, top, width, height, 20, paper);
	ctx.restore();
	ctx.save();
	ctx.beginPath();
	ctx.roundRect(left, top, width, height, 20);
	ctx.clip();
	ctx.fillStyle = INK.acid;
	ctx.fillRect(left, top, width, headH);
	ctx.restore();

	let x = left + pad;
	if (ticket.covers.length > 0) {
		const m = 192;
		const my = top + (headH - m) / 2;
		ctx.save();
		ctx.translate(x + m / 2, my + m / 2);
		ctx.rotate(-3 * DEG);
		ctx.shadowColor = 'rgb(0 0 0 / 0.3)';
		ctx.shadowBlur = 20;
		roundRect(ctx, -m / 2 - 8, -m / 2 - 8, m + 16, m + 16, 6, paper);
		ctx.shadowColor = 'transparent';
		ticket.covers.forEach((art, i) => {
			const cx = -m / 2 + (i % 2) * (m / 2);
			const cy = -m / 2 + Math.floor(i / 2) * (m / 2);
			drawCover(ctx, images.get(art) ?? null, art.seed, cx, cy, m / 2, m / 2);
		});
		ctx.restore();
		x += m + pad + 10;
	}
	const photo = ticket.photo ? 148 : 0;
	const titleW = left + width - pad - (photo ? photo + pad : 0) - x;
	const titleLines = wrap(ctx, `${STORY_NAME} ${year}`.toUpperCase(), TICKET_TITLE, titleW, 2);
	const titleLineH = capHeight(ctx, TICKET_TITLE) + 12;
	const subLines = [
		'DROPPEDNEEDLE',
		...(ticket.soFar ? ['SO FAR'] : []),
		...(ticket.listens ? ['WITH LISTENBRAINZ'] : [])
	];
	const subLineH = capHeight(ctx, TICKET_SMALL);
	const subGap = 8;
	const block =
		titleLines.length * titleLineH +
		subLines.length * subLineH +
		Math.max(0, subLines.length - 1) * subGap;
	let ty = top + (headH - block) / 2;
	for (const line of titleLines) {
		drawText(ctx, line, TICKET_TITLE, x, ty, { color: ink, maxWidth: titleW });
		ty += titleLineH;
	}
	let sy = ty;
	for (const sub of subLines) {
		drawText(ctx, sub, TICKET_SMALL, x, sy, { color: ink, maxWidth: titleW });
		sy += subLineH + subGap;
	}
	if (ticket.photo) {
		const px = left + width - pad - photo;
		drawPicture(
			ctx,
			images.get(ticket.photo) ?? null,
			ticket.photo,
			px,
			top + (headH - photo) / 2,
			photo,
			6
		);
	}

	// The lists, two to a row, each in its colour.
	let y = top + headH + pad;
	rows.forEach((row, r) => {
		row.forEach((list, c) => {
			const lx = left + pad + c * (columnW + pad);
			const h = rowH[r] ?? 0;
			roundRect(ctx, lx, y, columnW, h, 14, alpha(tone(list.tone), 0.28));
			const chip = list.label.toUpperCase();
			const chipW = textWidth(ctx, chip, TICKET_SMALL) + 28;
			const chipH = capHeight(ctx, TICKET_SMALL) + 18;
			ctx.save();
			ctx.translate(lx + 16, y + 16);
			ctx.rotate(-1.5 * DEG);
			roundRect(ctx, 0, 0, chipW, chipH, 6, tone(list.tone));
			drawText(ctx, chip, TICKET_SMALL, 14, 9, { color: ink });
			ctx.restore();
			let iy = y + 24 + capHeight(ctx, TICKET_SMALL) + 30;
			list.items.forEach((item, n) => {
				const face = n === 0 ? TICKET_FIRST : TICKET_ITEM;
				const rank = String(n + 1);
				const rw = drawText(
					ctx,
					rank,
					TICKET_RANK,
					lx + 18,
					iy + capHeight(ctx, face) - capHeight(ctx, TICKET_RANK),
					{ color: ink }
				);
				drawText(ctx, item, face, lx + 18 + rw + 12, iy, {
					color: ink,
					maxWidth: columnW - rw - 48
				});
				iy += itemH(face);
			});
		});
		y += (rowH[r] ?? 0) + 18;
	});

	// The counts strip, matching the flat ReceiptStrip with dashed dividers.
	ctx.strokeStyle = alpha(ink, 0.28);
	ctx.lineWidth = 3;
	ctx.setLineDash([12, 8]);
	ctx.beginPath();
	ctx.moveTo(left, y);
	ctx.lineTo(left + width, y);
	ctx.stroke();
	ctx.setLineDash([]);
	y += 12;

	const statW = (width - pad * 2) / 3;
	ticket.stats.forEach((stat, i) => {
		const col = i % 3;
		const sx = left + pad + col * statW;
		const sy = y + Math.floor(i / 3) * (statH + 12);
		if (col > 0) {
			ctx.strokeStyle = alpha(ink, 0.28);
			ctx.lineWidth = 3;
			ctx.setLineDash([8, 6]);
			ctx.beginPath();
			ctx.moveTo(sx, sy + 12);
			ctx.lineTo(sx, sy + statH - 12);
			ctx.stroke();
			ctx.setLineDash([]);
		}
		drawText(ctx, stat.value, STAT, sx + 18, sy + 16, { color: ink, maxWidth: statW - 28 });
		drawText(ctx, stat.label.toUpperCase(), TICKET_SMALL, sx + 18, sy + 28 + capHeight(ctx, STAT), {
			color: ink,
			maxWidth: statW - 28
		});
	});
	y += statRows * (statH + 12) + pad - 12;

	// The tear-off foot: a dashed line, the barcode and the number.
	ctx.strokeStyle = alpha(ink, 0.3);
	ctx.lineWidth = 3;
	ctx.setLineDash([12, 8]);
	ctx.beginPath();
	ctx.moveTo(left, y);
	ctx.lineTo(left + width, y);
	ctx.stroke();
	ctx.setLineDash([]);
	const number = `NO. ${year}`;
	const numberW = textWidth(ctx, number, TICKET_SMALL);
	const bars = [5, 3, 10, 4, 3, 7, 5, 3, 12, 3, 6, 4];
	let bx = left + pad;
	ctx.fillStyle = ink;
	for (let i = 0; bx < left + width - pad - numberW - 30; i++) {
		const w = bars[i % bars.length] ?? 4;
		if (i % 2 === 0) ctx.fillRect(bx, y + 24, w, footH - 48);
		bx += w + 4;
	}
	drawText(
		ctx,
		number,
		TICKET_SMALL,
		left + width - pad,
		y + footH / 2 - capHeight(ctx, TICKET_SMALL) / 2,
		{
			color: ink,
			align: 'right'
		}
	);
	ctx.restore();
	return height;
}

/**
 * One story card as a 1080 by 1920 image, in the card's own look: plain dark
 * stock or the year's cover palette tone, with corner halftone dots, halftone
 * portrait for the No. 1 artist, sleeve, record, 2x6 months, list or paper
 * ticket. It never shows a name or the server's address. Art that cannot be
 * had is drawn as its placeholder.
 */
export async function drawCard(
	card: StoryCard,
	year: number,
	load: LoadImage
): Promise<HTMLCanvasElement> {
	const list = card.list ?? [];
	const months = card.months ?? [];
	const ticket = card.ticket;
	const playlist = card.playlist;
	const playlistUrls = playlist
		? playlist.customCoverUrl
			? [playlist.customCoverUrl]
			: playlist.coverUrls.slice(0, 4)
		: [];
	const arts = [
		card.art,
		...list.map((row) => row.art),
		...months.map((month) => month.art),
		...(ticket ? [...ticket.covers, ticket.photo] : [])
	].filter((art): art is StoryArt => !!art);
	const images = new Map<StoryArt, ImageBitmap | null>();
	const playlistImages = new Map<string, ImageBitmap | null>();
	await Promise.all([
		...arts.map(async (art) => images.set(art, art.path ? await load(art.path) : null)),
		...playlistUrls.map(async (url) => playlistImages.set(url, await load(url)))
	]);
	const cardLine = card.shareLine ?? card.line;
	const headline = card.headline.toUpperCase();
	const brand = `${STORY_NAME} · ${year}`.toUpperCase();
	const allText = [
		headline,
		cardLine ?? '',
		...list.map((row) => `${row.name} ${row.sub.toUpperCase()}`),
		...months.map((month) => `${month.label} ${month.name} ${month.minutes ?? ''} MIN`),
		...(ticket
			? [
					...ticket.lists.flatMap((l) => [l.label, ...l.items]),
					...ticket.stats.map((s) => `${s.value} ${s.label}`)
				]
			: [])
	].join(' ');
	await loadFaces([
		[BRAND, `${brand} DROPPEDNEEDLE`],
		[TAPE, card.kicker.toUpperCase()],
		[HEADLINE, headline],
		[HEADLINE_SMALL, headline],
		[LINE, cardLine ?? 'H'],
		[RANK, '12345'],
		[NAME, allText || 'H'],
		[SUB, allText.toUpperCase() || 'H'],
		[TICKET_TITLE, `${STORY_NAME} ${year}`.toUpperCase()],
		[TICKET_SMALL, `${allText.toUpperCase()} DROPPEDNEEDLE SO FAR WITH LISTENBRAINZ NO.`],
		[TICKET_ITEM, allText || 'H'],
		[TICKET_FIRST, allText || 'H'],
		[TICKET_RANK, '12345'],
		[STAT, allText || 'H'],
		[INITIALS, initialsOf(card.headline)],
		[MONTH_META, 'JANFEBMARAPRMAYJUNJULAUGSEPOCTNOVDEC0123456789 MIN'],
		[MONTH_TAG, '#1'],
		[MONTH_NAME, allText || 'H']
	]);

	const canvas = document.createElement('canvas');
	canvas.width = W;
	canvas.height = H;
	const ctx = canvas.getContext('2d');
	if (!ctx) throw new Error('This browser cannot draw on a canvas.');

	const dark = Boolean(card.dark);
	const isTopArtist = card.key === 'top-artist' && Boolean(card.art);
	const plainList = list.length > 0 && !list.some((row) => row.art);
	ctx.fillStyle = dark ? INK.page : tone(card.tone);
	ctx.fillRect(0, 0, W, H);
	if (isTopArtist && card.art) {
		drawHalftoneTop(ctx, images.get(card.art) ?? null, card.headline);
	} else {
		drawDots(ctx, dark ? alpha(INK.acid, 0.36) : alpha(COVER_INK.saturated, 0.22));
	}
	const ink = dark ? INK.text : COVER_INK.saturated;

	drawText(ctx, brand, BRAND, MARGIN, 110, { color: ink });

	const face =
		card.art || playlist || list.length > 0 || months.length > 0 ? HEADLINE_SMALL : HEADLINE;
	const headLines = ticket ? [] : wrap(ctx, headline, face, INNER, 3);
	const lineLines = cardLine && !ticket ? wrap(ctx, cardLine, LINE, INNER, 4) : [];
	const artSize = card.key === 'intro' ? 640 : 620;

	// Lays the card out from `top`, drawing only when asked, and answers where it ends,
	// so a first pass can measure the block and a second draw it centred.
	const layout = (top: number, draw: boolean): number => {
		let y = top;
		const tapeH = capHeight(ctx, TAPE) + 40;
		if (draw) drawTape(ctx, card.kicker, W / 2, y, dark ? 'acid' : 'ink');
		y += tapeH + (months.length > 0 ? 44 : 64);
		if (card.key === 'intro') {
			if (draw) drawRecord(ctx, W / 2, y + artSize / 2, artSize / 2);
			y += artSize + 88;
		} else if (playlist) {
			if (draw) drawPlaylistCover(ctx, playlist, playlistUrls, playlistImages, y, artSize);
			y += artSize + 88;
		} else if (card.art && !isTopArtist) {
			if (draw) {
				const image = images.get(card.art) ?? null;
				drawSleeve(ctx, image, card.art, y, artSize);
			}
			y += artSize + 88;
		}
		if (ticket) {
			const h = drawTicket(ctx, ticket, images, year, 60, y, draw);
			return y + h;
		}
		const lines = (texts: string[], f: Face, gap: number) => {
			const height = capHeight(ctx, f);
			texts.forEach((text, i) => {
				if (draw) {
					const at = y + i * (height + gap);
					drawText(ctx, text, f, W / 2, at, { color: ink, align: 'center', maxWidth: INNER });
				}
			});
			y += texts.length * (height + gap) - gap;
		};
		lines(headLines, face, 28);
		if (lineLines.length > 0) {
			y += months.length > 0 ? 40 : 64;
			lines(lineLines, LINE, 22);
		}
		if (months.length > 0) {
			y += 44;
			y += drawMonthsGrid(ctx, months, images, y, FOOT_GUARD, draw);
		}
		if (list.length > 0) y += 80;
		list.forEach((row, i) => {
			const rowH = plainList ? 116 : i === 0 ? 170 : 124;
			if (draw) {
				if (plainList) {
					roundRect(ctx, MARGIN, y, INNER, rowH, 14, alpha(INK.text, 0.05));
					ctx.strokeStyle = alpha(INK.text, 0.12);
					ctx.lineWidth = 2;
					ctx.beginPath();
					ctx.roundRect(MARGIN, y, INNER, rowH, 14);
					ctx.stroke();
				}
				const mid = y + rowH / 2;
				drawText(
					ctx,
					String(row.rank),
					RANK,
					MARGIN + (plainList ? 44 : 30),
					mid - capHeight(ctx, RANK) / 2,
					{
						color: plainList ? INK.acid : ink,
						align: 'center'
					}
				);
				let textX = MARGIN + (plainList ? 96 : 90);
				if (row.art) {
					drawPicture(ctx, images.get(row.art) ?? null, row.art, textX, y, rowH, 0);
					textX += rowH + 36;
				}
				const nameTop = mid - (capHeight(ctx, NAME) + 22 + capHeight(ctx, SUB)) / 2;
				const maxW = W - MARGIN - textX - (plainList ? 24 : 0);
				drawText(ctx, row.name, NAME, textX, nameTop, { color: ink, maxWidth: maxW });
				drawText(ctx, row.sub.toUpperCase(), SUB, textX, nameTop + capHeight(ctx, NAME) + 22, {
					color: plainList ? INK.muted : ink,
					maxWidth: maxW
				});
			}
			y += rowH + (i < list.length - 1 ? (plainList ? 24 : 40) : 0);
		});
		return y;
	};
	const height = layout(0, false);
	if (isTopArtist) {
		const start = Math.max(Math.round(H * 0.56), Math.round((H * 0.56 + (H - 180 - height)) / 2));
		layout(Math.min(start, H - 180 - height), true);
	} else if (months.length > 0) {
		// Keep 12-month cards safely above the footer even with a 2-line subtitle.
		const ideal = Math.round((H - 60 - height) / 2);
		const top = Math.max(196, Math.min(ideal, FOOT_GUARD - height));
		layout(top, true);
	} else {
		layout(Math.max(200, (H - 60 - height) / 2), true);
	}

	drawText(ctx, 'DROPPEDNEEDLE', BRAND, W / 2, H - 120, { color: ink, align: 'center' });
	return canvas;
}
