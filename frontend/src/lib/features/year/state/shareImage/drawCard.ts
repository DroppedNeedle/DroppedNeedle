import { STORY_NAME, type StoryArt, type StoryCard, type StoryTicket } from '../storyCards';
import type { LoadImage } from './loadImage';
import { COVER, COVER_INK, INK } from './palette';
import { capHeight, drawCover, drawText, loadFaces, textWidth, type Face } from './paint';

type Ctx = CanvasRenderingContext2D;

const W = 1080;
const H = 1920;
const MARGIN = 96;
const INNER = W - MARGIN * 2;
const DEG = Math.PI / 180;

const BRAND: Face = { family: 'mono', weight: 600, size: 28, spacing: 6 };
const TAPE: Face = { family: 'mono', weight: 700, size: 32, spacing: 5 };
const HEADLINE: Face = { family: 'display', weight: 400, size: 150, spacing: 2 };
const HEADLINE_SMALL: Face = { family: 'display', weight: 400, size: 104, spacing: 2 };
const LINE: Face = { family: 'sans', weight: 700, size: 44 };
const RANK: Face = { family: 'display', weight: 400, size: 76 };
const NAME: Face = { family: 'sans', weight: 700, size: 46 };
const SUB: Face = { family: 'mono', weight: 600, size: 28, spacing: 3 };
const TICKET_TITLE: Face = { family: 'display', weight: 400, size: 92, spacing: 1 };
const TICKET_SMALL: Face = { family: 'mono', weight: 700, size: 22, spacing: 4 };
const TICKET_ITEM: Face = { family: 'sans', weight: 700, size: 32 };
const TICKET_FIRST: Face = { family: 'sans', weight: 700, size: 38 };
const TICKET_RANK: Face = { family: 'display', weight: 400, size: 32 };
const STAT: Face = { family: 'display', weight: 400, size: 64 };
const MONTH: Face = { family: 'display', weight: 400, size: 44, spacing: 2 };
const MONTH_NAME: Face = { family: 'sans', weight: 700, size: 38 };

const tone = (n: number) => COVER[String(n)] ?? COVER['1'];

/** The words of `text` broken into at most `max` lines of `width`; the last is cut by drawText. */
function wrap(ctx: Ctx, text: string, face: Face, width: number, max: number): string[] {
	const lines: string[] = [];
	let line = '';
	for (const word of text.split(/\s+/).filter(Boolean)) {
		const next = line ? `${line} ${word}` : word;
		if (line && textWidth(ctx, next, face) > width) {
			lines.push(line);
			line = word;
		} else {
			line = next;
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

/** The card's own art, blurred behind the card, then darkened toward the foot. */
function drawBackdrop(ctx: Ctx, image: ImageBitmap) {
	const scale = Math.max(W / image.width, H / image.height) * 1.15;
	const w = image.width * scale;
	const h = image.height * scale;
	ctx.save();
	if (typeof ctx.filter === 'string') {
		ctx.filter = 'blur(90px) saturate(1.7)';
		ctx.drawImage(image, (W - w) / 2, (H - h) / 2, w, h);
	} else {
		// Without canvas filters, drawing it tiny and stretching it twice blurs it.
		const tiny = document.createElement('canvas');
		tiny.width = 10;
		tiny.height = 18;
		const step = document.createElement('canvas');
		step.width = 60;
		step.height = 107;
		tiny.getContext('2d')?.drawImage(image, 0, 0, tiny.width, tiny.height);
		step.getContext('2d')?.drawImage(tiny, 0, 0, step.width, step.height);
		ctx.imageSmoothingQuality = 'high';
		ctx.drawImage(step, 0, 0, W, H);
	}
	ctx.restore();
	const shade = ctx.createLinearGradient(0, 0, 0, H);
	shade.addColorStop(0, 'rgb(0 0 0 / 0.25)');
	shade.addColorStop(0.55, 'rgb(0 0 0 / 0.55)');
	shade.addColorStop(1, 'rgb(0 0 0 / 0.85)');
	ctx.fillStyle = shade;
	ctx.fillRect(0, 0, W, H);
}

/** Halftone dots fading from the top left corner. */
function drawDots(ctx: Ctx, colour: string) {
	const cell = 26;
	ctx.fillStyle = colour;
	for (let y = cell / 2; y < H * 0.6; y += cell) {
		for (let x = cell / 2; x < W; x += cell) {
			const fade = 1 - (x / W) * 0.45 - (y / (H * 0.6)) * 0.75;
			if (fade <= 0.05) continue;
			ctx.globalAlpha = fade;
			ctx.beginPath();
			ctx.arc(x, y, 3.6, 0, Math.PI * 2);
			ctx.fill();
		}
	}
	ctx.globalAlpha = 1;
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
	edge: number
) {
	ctx.save();
	ctx.shadowColor = 'rgb(0 0 0 / 0.45)';
	ctx.shadowBlur = size * 0.08;
	ctx.shadowOffsetY = size * 0.03;
	if (art.round) circle(ctx, x + size / 2, y + size / 2, size / 2, COVER_INK.pale);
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

/** The year's playlist cover: four covers, a dark fade, the year on tape and the name. */
function drawMosaic(
	ctx: Ctx,
	arts: StoryArt[],
	images: Map<StoryArt, ImageBitmap | null>,
	year: number,
	top: number,
	size: number
) {
	const left = (W - size) / 2;
	const half = size / 2;
	ctx.save();
	ctx.shadowColor = 'rgb(0 0 0 / 0.55)';
	ctx.shadowBlur = 60;
	ctx.shadowOffsetY = 24;
	roundRect(ctx, left, top, size, size, 8, INK.vinyl);
	ctx.restore();
	ctx.save();
	ctx.beginPath();
	ctx.roundRect(left, top, size, size, 8);
	ctx.clip();
	arts.slice(0, 4).forEach((art, i) => {
		const x = left + (i % 2) * half;
		const y = top + Math.floor(i / 2) * half;
		drawCover(ctx, images.get(art) ?? null, art.seed, x, y, half, half);
	});
	const fade = ctx.createLinearGradient(0, top + size * 0.35, 0, top + size);
	fade.addColorStop(0, 'rgb(0 0 0 / 0)');
	fade.addColorStop(1, 'rgb(0 0 0 / 0.85)');
	ctx.fillStyle = fade;
	ctx.fillRect(left, top, size, size);
	ctx.restore();
	const nameTop = top + size - 40 - capHeight(ctx, HEADLINE_SMALL);
	drawText(ctx, STORY_NAME.toUpperCase(), HEADLINE_SMALL, left + 40, nameTop, {
		color: COVER_INK.pale,
		maxWidth: size - 80
	});
	const tapeH = capHeight(ctx, TAPE) + 40;
	const tapeW = textWidth(ctx, String(year), TAPE) + 68;
	drawTape(ctx, String(year), left + 40 + tapeW / 2, nameTop - tapeH - 24, 'acid');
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
	const paper = COVER_INK.pale;

	// The head: the covers, the name and the No. 1 artist's photo on acid.
	const headH = 270;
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
	const statH = capHeight(ctx, STAT) + capHeight(ctx, TICKET_SMALL) + 54;
	const statRows = Math.ceil(ticket.stats.length / 3);
	const footH = 110;
	const height =
		headH + pad + rowH.reduce((sum, h) => sum + h + 18, 0) + statRows * (statH + 12) + pad + footH;
	if (!draw) return height;

	ctx.save();
	ctx.translate(W / 2, top + height / 2);
	ctx.rotate(-0.8 * DEG);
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
		const m = 200;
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
	const photo = 150;
	const titleW = left + width - pad - photo - pad - x;
	const titleLines = wrap(ctx, `${STORY_NAME} ${year}`.toUpperCase(), TICKET_TITLE, titleW, 2);
	const titleLineH = capHeight(ctx, TICKET_TITLE) + 14;
	const block = titleLines.length * titleLineH + 16 + capHeight(ctx, TICKET_SMALL);
	let ty = top + (headH - block) / 2;
	for (const line of titleLines) {
		drawText(ctx, line, TICKET_TITLE, x, ty, { color: ink, maxWidth: titleW });
		ty += titleLineH;
	}
	drawText(
		ctx,
		`DROPPEDNEEDLE${ticket.listens ? ' · WITH LISTENBRAINZ' : ''}${ticket.soFar ? ' · SO FAR' : ''}`,
		TICKET_SMALL,
		x,
		ty + 2,
		{
			color: ink
		}
	);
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
			roundRect(ctx, lx, y, columnW, h, 14, alpha(tone(list.tone), 0.3));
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
					{
						color: ink
					}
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

	// The counts, three to a row, on their colours.
	const statW = (width - pad * 2 - 24) / 3;
	ticket.stats.forEach((stat, i) => {
		const sx = left + pad + (i % 3) * (statW + 12);
		const sy = y + Math.floor(i / 3) * (statH + 12);
		roundRect(ctx, sx, sy, statW, statH, 12, tone(stat.tone));
		drawText(ctx, stat.value, STAT, sx + 18, sy + 20, { color: ink, maxWidth: statW - 36 });
		drawText(ctx, stat.label.toUpperCase(), TICKET_SMALL, sx + 18, sy + 34 + capHeight(ctx, STAT), {
			color: ink,
			maxWidth: statW - 36
		});
	});
	y += statRows * (statH + 12) + pad - 12;

	// The tear-off foot: a dashed line, the barcode and the number.
	ctx.strokeStyle = alpha(ink, 0.3);
	ctx.lineWidth = 4;
	ctx.setLineDash([14, 10]);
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
		if (i % 2 === 0) ctx.fillRect(bx, y + 26, w, footH - 52);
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
 * One story card as a 1080 by 1920 image, in the card's own look: lit by its
 * art, on the black stock or in its colour, with its tape, sleeve, record,
 * list or ticket. It never shows a name or the server's address. Art that
 * cannot be had is drawn as its placeholder.
 */
export async function drawCard(
	card: StoryCard,
	year: number,
	load: LoadImage
): Promise<HTMLCanvasElement> {
	const list = card.list ?? [];
	const months = card.months ?? [];
	const ticket = card.ticket;
	const arts = [
		card.backdrop,
		card.art,
		...list.map((row) => row.art),
		...months.map((month) => month.art),
		...(card.mosaic ?? []),
		...(ticket ? [...ticket.covers, ticket.photo] : [])
	].filter((art): art is StoryArt => !!art);
	const images = new Map<StoryArt, ImageBitmap | null>();
	await Promise.all(
		arts.map(async (art) => images.set(art, art.path ? await load(art.path) : null))
	);
	const headline = card.headline.toUpperCase();
	const brand = `${STORY_NAME} · ${year}`.toUpperCase();
	const allText = [
		headline,
		card.line ?? '',
		...list.map((row) => `${row.name} ${row.sub.toUpperCase()}`),
		...months.map((month) => `${month.label} ${month.name} ${month.minutes} MIN`),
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
		[LINE, card.line ?? 'H'],
		[RANK, '12345'],
		[NAME, allText || 'H'],
		[SUB, allText.toUpperCase() || 'H'],
		[TICKET_TITLE, `${STORY_NAME} ${year}`.toUpperCase()],
		[TICKET_SMALL, allText.toUpperCase() || 'H'],
		[TICKET_ITEM, allText || 'H'],
		[TICKET_FIRST, allText || 'H'],
		[STAT, allText || 'H'],
		[MONTH, 'JANFEBMARAPRMAYJUNJULAUGSEPOCTNOVDEC'],
		[MONTH_NAME, allText || 'H']
	]);

	const canvas = document.createElement('canvas');
	canvas.width = W;
	canvas.height = H;
	const ctx = canvas.getContext('2d');
	if (!ctx) throw new Error('This browser cannot draw on a canvas.');

	const backdrop = card.backdrop ? (images.get(card.backdrop) ?? null) : null;
	const dark = !!(card.dark || card.backdrop);
	ctx.fillStyle = dark ? INK.vinyl : tone(card.tone);
	ctx.fillRect(0, 0, W, H);
	if (backdrop) drawBackdrop(ctx, backdrop);
	drawDots(ctx, dark ? alpha(INK.acid, 0.22) : alpha(COVER_INK.saturated, 0.16));
	const ink = dark ? COVER_INK.pale : COVER_INK.saturated;

	drawText(ctx, brand, BRAND, MARGIN, 110, { color: ink });

	const face =
		card.art || card.mosaic || list.length > 0 || months.length > 0 ? HEADLINE_SMALL : HEADLINE;
	const headLines = ticket ? [] : wrap(ctx, headline, face, INNER, 3);
	const lineLines = card.line && !ticket ? wrap(ctx, card.line, LINE, INNER, 4) : [];
	const artSize = card.key === 'intro' ? 640 : card.art?.round ? 600 : 620;

	// Lays the card out from `top`, drawing only when asked, and answers where it ends,
	// so a first pass can measure the block and a second draw it centred.
	const layout = (top: number, draw: boolean): number => {
		let y = top;
		const tapeH = capHeight(ctx, TAPE) + 40;
		if (draw) drawTape(ctx, card.kicker, W / 2, y, dark ? 'acid' : 'ink');
		y += tapeH + 64;
		if (card.key === 'intro') {
			if (draw) drawRecord(ctx, W / 2, y + artSize / 2, artSize / 2);
			y += artSize + 88;
		} else if (card.mosaic) {
			if (draw) drawMosaic(ctx, card.mosaic, images, year, y, artSize);
			y += artSize + 88;
		} else if (card.art) {
			if (draw) {
				const image = images.get(card.art) ?? null;
				if (card.art.round) drawPicture(ctx, image, card.art, (W - artSize) / 2, y, artSize, 16);
				else drawSleeve(ctx, image, card.art, y, artSize);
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
			y += 64;
			lines(lineLines, LINE, 22);
		}
		if (months.length > 0) y += 56;
		const rowH = 92;
		months.forEach((month) => {
			if (draw) {
				const x = MARGIN - 30;
				const w = W - x * 2;
				ctx.save();
				ctx.beginPath();
				ctx.roundRect(x, y, w, rowH - 10, 14);
				ctx.clip();
				ctx.fillStyle = 'rgb(0 0 0 / 0.45)';
				ctx.fillRect(x, y, w, rowH - 10);
				ctx.fillStyle = 'rgb(255 255 255 / 0.1)';
				ctx.fillRect(x, y, w * month.share, rowH - 10);
				ctx.restore();
				const mid = y + (rowH - 10) / 2;
				roundRect(ctx, x + 8, y + 8, 110, rowH - 26, 10, tone(month.tone));
				drawText(ctx, month.label, MONTH, x + 63, mid - capHeight(ctx, MONTH) / 2, {
					color: COVER_INK.saturated,
					align: 'center'
				});
				drawPicture(ctx, images.get(month.art) ?? null, month.art, x + 136, y + 9, rowH - 28, 0);
				const minutes = `${month.minutes.toLocaleString()} MIN`;
				const minutesW = drawText(ctx, minutes, SUB, x + w - 22, mid - capHeight(ctx, SUB) / 2, {
					color: ink,
					align: 'right'
				});
				drawText(
					ctx,
					month.name,
					MONTH_NAME,
					x + 136 + rowH - 28 + 24,
					mid - capHeight(ctx, MONTH_NAME) / 2,
					{
						color: month.top ? INK.acid : ink,
						maxWidth: w - (136 + rowH - 28 + 24) - minutesW - 50
					}
				);
			}
			y += rowH;
		});
		if (list.length > 0) y += 80;
		list.forEach((row, i) => {
			const thumb = i === 0 ? 170 : 124;
			if (draw) {
				const mid = y + thumb / 2;
				drawText(ctx, String(row.rank), RANK, MARGIN + 30, mid - capHeight(ctx, RANK) / 2, {
					color: ink,
					align: 'center'
				});
				let textX = MARGIN + 90;
				if (row.art) {
					drawPicture(ctx, images.get(row.art) ?? null, row.art, textX, y, thumb, 0);
					textX += thumb + 36;
				}
				const nameTop = mid - (capHeight(ctx, NAME) + 22 + capHeight(ctx, SUB)) / 2;
				drawText(ctx, row.name, NAME, textX, nameTop, { color: ink, maxWidth: W - MARGIN - textX });
				drawText(ctx, row.sub.toUpperCase(), SUB, textX, nameTop + capHeight(ctx, NAME) + 22, {
					color: ink,
					maxWidth: W - MARGIN - textX
				});
			}
			y += thumb + (i < list.length - 1 ? 40 : 0);
		});
		return y;
	};
	const height = layout(0, false);
	layout(Math.max(200, (H - 60 - height) / 2), true);

	drawText(ctx, 'DROPPEDNEEDLE', BRAND, W / 2, H - 120, { color: ink, align: 'center' });
	return canvas;
}
