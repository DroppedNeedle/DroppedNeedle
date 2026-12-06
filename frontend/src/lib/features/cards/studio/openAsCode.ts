// Open as code: a Studio card written out as one Code card file. The
// layout and the fixed words become markup, each source a `dn.read` call
// and each block a few lines that fill it in. It is a copy to keep
// working on by hand or with an agent; the Studio card stays as it was.
import type { BoardWidth } from '$lib/ui/board/layout';
import type { CardAction, CardPluginCapability, CardStock } from '../queries/cards.svelte';
import { buttonsOf, hidesWhenEmpty } from '../visual/blockData';
import {
	BREAKPOINTS,
	RATIO_COLUMNS,
	VISUAL_LIMITS,
	allBlocks,
	allowsFull,
	type VisualBlock,
	type VisualCardDefinition
} from '../visual/document';

export interface EjectInput {
	title: string;
	stock: CardStock;
	width: BoardWidth;
	rows: number;
	definition: VisualCardDefinition;
}

const TITLE_MAX = 60;

function escapeHtml(text: string): string {
	return text
		.replace(/&/g, '&amp;')
		.replace(/</g, '&lt;')
		.replace(/>/g, '&gt;')
		.replace(/"/g, '&quot;')
		.replace(/'/g, '&#39;');
}

const RATIO_CLASS: Record<string, string> = {
	'1': 'r1',
	'1:1': 'r11',
	'2:1': 'r21',
	'1:2': 'r12',
	'1:1:1': 'r111'
};

const COVER_SIZES = new Set(['sm', 'md', 'lg']);

/** A cover's size class: one of the three, never text from the file. */
function coverSize(block: VisualBlock): string {
	const size = block.options?.size;
	return typeof size === 'string' && COVER_SIZES.has(size) ? size : 'md';
}

/** The fixed words a block prints, or null when it reads them from a source. */
function fixedText(block: VisualBlock): string | null {
	const text = block.text?.trim();
	if (block.kind === 'note') return text ?? '';
	if ((block.kind === 'kicker' || block.kind === 'headline') && text) return text;
	return null;
}

interface ExtractedCustomBlock {
	styles: string[];
	scripts: string[];
	markup: string;
}

const STYLE_TAG_RE = /<style\b[^>]*>([\s\S]*?)<\/style\s*>/gi;
const SCRIPT_TAG_RE = /<script\b([^>]*)>([\s\S]*?)<\/script\s*>/gi;
const SCRIPT_TYPE_ATTR_RE = /\btype\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/i;
const JS_SCRIPT_TYPES = new Set(['', 'module', 'text/javascript', 'application/javascript']);

function isJsScriptTag(attrs: string): boolean {
	const match = SCRIPT_TYPE_ATTR_RE.exec(attrs);
	if (!match) return true;
	const raw = (match[1] ?? match[2] ?? match[3] ?? '').trim().toLowerCase();
	return JS_SCRIPT_TYPES.has(raw);
}

function extractCustomBlockParts(rawHtml: string): ExtractedCustomBlock {
	const styles: string[] = [];
	const scripts: string[] = [];
	const keptDataScripts: string[] = [];
	let markup = rawHtml.replace(STYLE_TAG_RE, (_m, body: string) => {
		const trimmed = body.trim();
		if (trimmed) styles.push(trimmed);
		return '';
	});
	markup = markup.replace(SCRIPT_TAG_RE, (full, attrs: string, body: string) => {
		if (!isJsScriptTag(attrs)) {
			const token = `__DN_DATA_SCRIPT_${keptDataScripts.length}__`;
			keptDataScripts.push(full);
			return token;
		}
		const trimmed = body.trim();
		if (trimmed) scripts.push(trimmed);
		return '';
	});
	// Guard against stray closing script tags in markup that could break the outer file.
	markup = markup.replace(/<\/script/gi, '&lt;/script').trim();
	for (let i = 0; i < keptDataScripts.length; i++) {
		const token = `__DN_DATA_SCRIPT_${i}__`;
		const preserved = keptDataScripts[i]!;
		markup = markup.replace(token, () => preserved);
	}
	return { styles, scripts, markup };
}

function customHeightOf(block: VisualBlock): number {
	const raw = block.code?.height ?? VISUAL_LIMITS.customDefaultHeight;
	return Math.min(
		VISUAL_LIMITS.customMaxHeight,
		Math.max(VISUAL_LIMITS.customMinHeight, Math.round(raw))
	);
}

function blockMarkup(
	block: VisualBlock,
	customParts: ReadonlyMap<string, ExtractedCustomBlock>
): string {
	// only known words reach the markup, whatever a hand-edited file holds
	const sizes = (block.show_at ?? []).filter((each) => BREAKPOINTS.includes(each));
	const at = sizes.length ? ` data-at="${sizes.join(' ')}"` : '';
	const fixed = fixedText(block);
	const id = ` data-block="${escapeHtml(block.id)}"`;
	switch (block.kind) {
		case 'kicker':
			return `<p class="dn-kicker blk"${id}${at}>${escapeHtml(fixed ?? '')}</p>`;
		case 'headline':
			return `<h2 class="dn-title blk head"${id}${at}>${escapeHtml(fixed ?? '')}</h2>`;
		case 'note':
			return `<p class="blk note"${id}${at}>${escapeHtml(fixed ?? '')}</p>`;
		case 'rule':
			return `<hr class="blk rule${block.options?.look === 'dotted' ? ' dotted' : ''}"${id}${at}>`;
		case 'cover':
			return `<img class="dn-cover blk cover ${coverSize(block)}"${id}${at} alt="" data-empty="yes">`;
		case 'custom': {
			const h = customHeightOf(block);
			const body = customParts.get(block.id)?.markup ?? '';
			return `<div class="blk custom"${id}${at} style="height: ${h}px">${body}</div>`;
		}
		default:
			return `<div class="blk ${block.kind.replace('_', '-')}"${id}${at}></div>`;
	}
}

function markup(
	def: VisualCardDefinition,
	customParts: ReadonlyMap<string, ExtractedCustomBlock>
): string {
	return def.bands
		.map((band) => {
			const columns = band.columns
				.map((column) => {
					const blocks = column.blocks
						.map((block) => `      ${blockMarkup(block, customParts)}`)
						.join('\n');
					return `    <div class="col">\n${blocks}\n    </div>`;
				})
				.join('\n');
			const count = RATIO_COLUMNS[band.ratio];
			return `  <section class="band ${RATIO_CLASS[band.ratio]} c${count}">\n${columns}\n  </section>`;
		})
		.join('\n');
}

const STYLE = `<style>
  .card { display: flex; flex-direction: column; gap: 12px; height: 100%; overflow: hidden; }
  html[data-surface='bordered'] .card, html[data-surface='paper'] .card { padding: 16px 18px; }
  .band { display: grid; gap: 12px 16px; align-items: start; }
  .r11 { grid-template-columns: 1fr 1fr; }
  .r21 { grid-template-columns: 2fr 1fr; }
  .r12 { grid-template-columns: 1fr 2fr; }
  .r111 { grid-template-columns: 1fr 1fr 1fr; }
  .card[data-look='narrow'] .c2, .card[data-look='narrow'] .c3, .card[data-look='medium'] .c3 {
    grid-template-columns: 1fr;
  }
  .col { display: flex; flex-direction: column; gap: 8px; min-width: 0; }
  .blk[hidden] { display: none; }
  .head { font-size: 2.25rem; line-height: 0.95; overflow-wrap: anywhere; }
  .card[data-look='medium'] .head { font-size: 1.875rem; }
  .card[data-look='narrow'] .head { font-size: 1.5rem; }
  .note { margin: 0; font-size: 0.875rem; line-height: 1.4; white-space: pre-line; }
  .rule { width: 100%; margin: 4px 0; border: 0; border-top: 1px solid var(--dn-line); }
  .rule.dotted { border-top: 2px dotted var(--dn-line); }
  .cover { width: min(100%, 7.5rem); aspect-ratio: 1; object-fit: cover; }
  .cover.sm { width: min(100%, 4.5rem); }
  .cover.lg { width: min(100%, 11rem); }
  .tags, .buttons { display: flex; flex-wrap: wrap; gap: 6px; }
  .figure b { font-family: var(--font-display); font-size: 2.5rem; font-weight: 400; line-height: 1; }
  .figure span { margin-left: 6px; }
  .meter i { display: block; height: 8px; border: 1px solid var(--dn-line); border-radius: 999px; overflow: hidden; }
  .meter i b { display: block; height: 100%; background: var(--dn-title, var(--color-base-content)); }
  .shelf ol { display: grid; gap: 4px; margin: 0; padding: 0; list-style: none; }
  .shelf li { display: flex; gap: 10px; align-items: baseline; min-width: 0; }
  .shelf li b { font-family: var(--font-display); font-weight: 400; font-size: 1.25rem; }
  .shelf li span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .gig { display: flex; gap: 12px; padding: 8px 12px; border: 1px solid var(--dn-line); border-radius: 12px; }
  .gig b { font-family: var(--font-display); font-weight: 400; font-size: 2rem; line-height: 1; }
  .custom { overflow: hidden; }
</style>`;

/** How each read's answer turns into the items blocks show. */
const ITEMS: Record<string, string> = {
	'library.albums': `album`,
	'library.artist_albums': `album`,
	'library.tracks': `track`,
	'smart_playlists.tracks': `track`,
	'library.artists': `artist`,
	'library.artist_gap': `gap`,
	'listening.recent': `shelf`,
	'listening.top_albums': `shelf`,
	'discover.pick': `pick`,
	'requests.mine': `request`,
	'following.concerts': `gig`,
	'player.now': `now`
};

const READERS: Record<string, string> = {
	album: `  album: (data) => (data.items || []).map((a) => ({
    title: a.title, artist: a.artist_name, year: a.year, format: a.format,
    tracks: a.track_count + ' tracks',
    cover: { kind: 'album', id: a.id, art_missing: a.art_missing, release_group_mbid: a.release_group_mbid },
    play: { kind: 'album', id: a.id },
    path: '/album/' + (a.release_group_mbid && !a.guess_contradicted ? a.release_group_mbid : a.id)
  })),`,
	track: `  track: (data) => (data.items || []).map((t) => ({
    title: t.title, artist: t.artist_name, album: t.album_title, year: t.year, format: t.format, genre: t.genre,
    cover: { kind: 'album', id: t.album_id, art_missing: t.art_missing },
    play: { kind: 'track', id: t.id, album_id: t.album_id },
    path: '/album/' + t.album_id
  })),`,
	artist: `  artist: (data) => (data.items || []).map((a) => ({
    title: a.name, albums: a.album_count + ' albums', tracks: a.track_count + ' songs',
    cover: { kind: 'artist', id: a.id, art_missing: a.art_missing, mbid: a.artist_mbid },
    path: '/artist/' + (a.artist_mbid || a.id)
  })),`,
	gap: `  gap: (data) => (data.missing || []).map((g) => ({
    title: g.title, artist: g.artist_name, year: g.year,
    cover: { kind: 'release_group', id: g.release_group_mbid },
    path: '/album/' + g.release_group_mbid
  })),`,
	shelf: `  shelf: (data) => (data.items || []).map((s) => ({
    title: s.title || s.name, artist: s.artist_name || s.name, year: s.year,
    plays: s.listen_count ? s.listen_count + ' plays' : '',
    cover: s.local_id ? { kind: 'album', id: s.local_id } : null,
    play: s.kind === 'album' && s.local_id ? { kind: 'album', id: s.local_id } : null,
    path: s.local_id ? '/album/' + s.local_id : null
  })),`,
	pick: `  pick: (data) => (data && data.next ? [data.next] : []).map((p) => ({
    title: p.album.title, artist: p.album.artist_name, year: p.album.year, reason: p.reason,
    cover: p.album.local_id ? { kind: 'album', id: p.album.local_id } : null,
    play: p.album.local_id ? { kind: 'album', id: p.album.local_id } : null,
    path: p.album.local_id ? '/album/' + p.album.local_id : '/discover'
  })),`,
	request: `  request: (data) => (data.items || []).map((r) => ({
    title: r.track_title || r.album_title, artist: r.artist_name, status: r.status.replace('_', ' '),
    path: '/requests'
  })),`,
	gig: `  gig: (data) => (data.items || []).map((g) => ({
    title: g.artist_name, artist: g.artist_name, event: g.event_name, venue: g.venue_name || '',
    city: g.city || g.matched_city, date: g.local_date
  })),`,
	now: `  now: (data) => (data.track ? [data.track] : []).map((t) => ({
    title: t.title, artist: t.artist, album: t.album, cover: t.cover_ref,
    place: data.queue_length ? 'Track ' + (data.queue_index + 1) + ' of ' + data.queue_length : ''
  })),`
};

const RUNTIME = `const pad = (n) => String(n).padStart(2, '0');
const dayKey = (d) => d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate());
function weekKey(date) {
  const d = new Date(date.getFullYear(), date.getMonth(), date.getDate());
  d.setDate(d.getDate() - ((d.getDay() + 6) % 7) + 3);
  const first = new Date(d.getFullYear(), 0, 4);
  const week = 1 + Math.round(((d - first) / 86400000 - 3 + ((first.getDay() + 6) % 7)) / 7);
  return d.getFullYear() + '-W' + pad(week);
}
function hash(text) {
  let h = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(text)) {
    h ^= byte;
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h >>> 0;
}
const visit = Math.floor(Math.random() * 0xffffffff);

// a shuffle that changes each day or week reads with a seed made from the date
function readParams(params) {
  const out = Object.assign({}, params);
  const changes = out.changes;
  delete out.changes;
  if (out.sort === 'random') {
    if (changes === 'day') out.seed = hash(dayKey(new Date()));
    else if (changes === 'week') out.seed = hash(weekKey(new Date()));
    else if (changes === 'visit') out.seed = visit;
  }
  return out;
}

const answers = {};
const items = (id) => (answers[id] ? answers[id].items : []);
const el = (id) => document.querySelector('[data-block="' + id + '"]');
const report = (error) => dn.log(error.message);

async function load() {
  await Promise.all(Object.entries(sources).map(async ([id, source]) => {
    try {
      const data = source.read === 'player.now' ? dn.player.state : await dn.read(source.read, readParams(source.params));
      answers[id] = { data, items: (readers[source.kind] || (() => []))(data || {}) };
    } catch (error) {
      answers[id] = { data: null, items: [] };
      report(error);
    }
  }));
}

function make(tag, cls, text) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text != null) node.textContent = text;
  return node;
}

function chip(text) {
  return make('span', 'dn-chip', text);
}

const draw = {
  text(node, block) {
    const first = items(block.source)[0];
    const text = first ? first[block.field || 'title'] : '';
    node.textContent = text == null ? '' : String(text);
  },
  async cover(node, block) {
    const first = items(block.source)[0];
    const url = first && first.cover ? await dn.cover(first.cover, { size: 250 }).catch(() => null) : null;
    if (url) node.src = url;
    node.dataset.empty = url ? '' : 'yes';
  },
  tags(node, block) {
    const first = items(block.source)[0];
    node.replaceChildren(...(first ? [first.format, first.genre, first.year] : [])
      .filter(Boolean).map((text) => chip(String(text).toUpperCase())));
  },
  figure(node, block) {
    const answer = answers[block.source];
    const data = (answer && answer.data) || {};
    let value = String(items(block.source).length);
    let unit = block.text || 'Items';
    if (block.field === 'lossless') { value = Math.round(100 * (data.lossless_tracks || 0) / (data.total_tracks || 1)) + '%'; unit = block.text || 'Lossless'; }
    else if (block.field === 'albums') { value = String(data.total_albums || 0); unit = block.text || 'Albums'; }
    else if (block.field === 'artists') { value = String(data.total_artists || 0); unit = block.text || 'Artists'; }
    else if (block.field === 'tracks') { value = String(data.total_tracks || 0); unit = block.text || 'Songs'; }
    else if (block.field === 'plays') { value = String(data.your_plays || 0); unit = block.text || 'Plays'; }
    else if (block.field === 'favourites') { value = String(data.favorite_albums || 0); unit = block.text || 'Favourites'; }
    const p = make('p');
    p.append(make('b', '', value), make('span', 'dn-kicker', unit));
    node.replaceChildren(p);
  },
  meter(node, block) {
    const answer = answers[block.source];
    const data = (answer && answer.data) || {};
    let share = 0;
    let line = items(block.source).length + ' on your shelves';
    if (block.field === 'lossless') { share = (data.lossless_tracks || 0) / (data.total_tracks || 1); line = Math.round(share * 100) + '% of songs lossless'; }
    else if (block.field === 'favourites') { share = (data.favorite_albums || 0) / (data.total_albums || 1); line = Math.round(share * 100) + '% of albums are favourites'; }
    const track = make('i');
    const bar = make('b');
    bar.style.width = Math.round(share * 100) + '%';
    track.append(bar);
    track.hidden = !block.field || block.field === 'gap';
    node.replaceChildren(track, make('p', 'dn-kicker', line));
  },
  shelf(node, block) {
    const list = document.createElement('ol');
    items(block.source).forEach((item, i) => {
      const row = document.createElement('li');
      row.append(
        make('b', '', String(i + 1)),
        make('span', '', item.title + (item.artist && item.artist !== item.title ? ' · ' + item.artist : ''))
      );
      list.append(row);
    });
    node.replaceChildren(list);
  },
  now(node, block) {
    const first = items(block.source)[0];
    if (!first) {
      if (block.hideEmpty) node.replaceChildren();
      else node.replaceChildren(make('p', 'dn-kicker', 'Now playing'), make('p', '', 'Nothing playing'));
      return;
    }
    node.replaceChildren(
      make('p', 'dn-kicker', first.place || 'Now playing'),
      make('p', '', first.title + ' · ' + first.artist)
    );
  },
  gig(node, block) {
    const first = items(block.source)[0];
    if (!first) {
      if (block.hideEmpty) {
        node.replaceChildren();
        return;
      }
      const box = make('div');
      box.append(make('p', '', 'No upcoming gigs'), make('p', 'dn-kicker', 'Next show from artists you follow'));
      node.replaceChildren(make('b', '', '--'), box);
      return;
    }
    const box = make('div');
    box.append(
      make('p', '', first.title),
      make('p', 'dn-kicker', [first.venue, first.city].filter(Boolean).join(' · '))
    );
    node.replaceChildren(make('b', '', first.date.slice(8)), box);
  },
  buttons(node, block) {
    const first = items(block.source)[0];
    node.replaceChildren();
    if (!first) return;
    for (const kind of block.buttons) {
      if (kind !== 'open' && !first.play) continue;
      if (kind === 'open' && !first.path) continue;
      const button = document.createElement('button');
      button.className = kind === block.primary ? 'dn-btn dn-btn--play' : 'dn-btn';
      button.textContent = kind === 'play' ? 'Play' : kind === 'shuffle' ? 'Shuffle' : 'Open';
      button.onclick = () =>
        (kind === 'open' ? dn.open(first.path) : dn.player.play(first.play, { shuffle: kind === 'shuffle' })).catch(report);
      node.append(button);
    }
  }
};

// draws every block, or only those reading one of the sources named
function fill(only) {
  for (const block of blocks) {
    if (only && !only.has(block.source)) continue;
    const node = el(block.id);
    if (node && draw[block.draw]) Promise.resolve(draw[block.draw](node, block)).then(fit).catch(report);
  }
  fit();
}

// blocks show only at their sizes, and whole blocks drop from the end while the card overflows
function fit() {
  const card = document.getElementById('card');
  const at = dn.size.phone ? 'phone' : dn.size.width;
  card.dataset.look = dn.size.look;
  const nodes = Array.from(card.querySelectorAll('.blk'));
  for (const node of nodes) {
    const sizes = node.dataset.at ? node.dataset.at.split(' ') : null;
    const empty = node.dataset.empty === 'yes' || (node.tagName !== 'IMG' && node.tagName !== 'HR' && !node.classList.contains('custom') && !node.textContent.trim());
    node.hidden = (sizes && !sizes.includes(at)) || empty;
  }
  const shown = nodes.filter((node) => !node.hidden);
  while (card.scrollHeight > card.clientHeight + 1 && shown.length) shown.pop().hidden = true;
}

dn.on('size', fit);
// the player moves often: redraw only what reads it, so covers and buttons elsewhere stay put
const playing = new Set(Object.keys(sources).filter((id) => sources[id].read === 'player.now'));
dn.on('player', () => {
  if (!playing.size) return;
  for (const id of playing) answers[id] = { data: dn.player.state, items: readers.now(dn.player.state) };
  fill(playing);
});
await load();
fill();`;

/** The data each filled block needs in the script. */
function blockPlan(def: VisualCardDefinition) {
	let primaryTaken = false;
	return allBlocks(def).flatMap((block) => {
		const fixed = fixedText(block);
		if (fixed !== null || block.kind === 'rule' || block.kind === 'custom') return [];
		const plan: Record<string, unknown> = { id: block.id, source: block.source ?? null };
		if (hidesWhenEmpty(block)) plan.hideEmpty = true;
		switch (block.kind) {
			case 'kicker':
			case 'headline':
				plan.draw = 'text';
				plan.field = block.field ?? 'title';
				break;
			case 'now_playing':
				plan.draw = 'now';
				break;
			case 'buttons': {
				plan.draw = 'buttons';
				const buttons = buttonsOf(block);
				plan.buttons = buttons;
				const acid = primaryTaken ? undefined : buttons.find((each) => each !== 'open');
				if (acid) primaryTaken = true;
				plan.primary = acid ?? null;
				break;
			}
			default:
				plan.draw = block.kind;
				plan.field = block.field ?? null;
				if (block.text?.trim()) plan.text = block.text.trim();
		}
		return [plan];
	});
}

export function openAsCode(card: EjectInput): string {
	const def = card.definition;
	const stock = card.stock === 'torn' ? 'paper' : card.stock;
	const sizes: BoardWidth[] = allowsFull(stock)
		? ['quarter', 'half', 'three_quarter', 'full']
		: ['quarter', 'half', 'three_quarter'];
	const customBlocks = allBlocks(def).filter((block) => block.kind === 'custom' && block.code);
	const customParts = new Map<string, ExtractedCustomBlock>();
	const extraStyles: string[] = [];
	const extraScripts: { id: string; code: string }[] = [];

	const readSet = new Set<string>(def.sources.map((source) => source.read));
	const buttons = allBlocks(def)
		.filter((block) => block.kind === 'buttons')
		.flatMap((block) => buttonsOf(block));
	const doesSet = new Set<CardAction>([
		...(buttons.some((each) => each !== 'open') ? (['play'] as const) : []),
		...(buttons.includes('open') ? (['open'] as const) : [])
	]);
	let storage = false;
	const pluginMap = new Map<string, CardPluginCapability>();
	const feedSet = new Set<string>();

	for (const block of customBlocks) {
		const code = block.code;
		if (!code) continue;
		for (const read of code.reads ?? []) readSet.add(read);
		for (const action of code.does ?? []) doesSet.add(action);
		if (code.storage) storage = true;
		for (const plugin of code.plugins ?? []) {
			pluginMap.set(`${plugin.plugin}:${plugin.method}:${plugin.path}`, { ...plugin });
		}
		for (const feed of code.feeds ?? []) feedSet.add(feed);
		const parts = extractCustomBlockParts(code.html);
		customParts.set(block.id, parts);
		for (const css of parts.styles) extraStyles.push(`/* Custom block ${block.id} */\n${css}`);
		for (const js of parts.scripts) extraScripts.push({ id: block.id, code: js });
	}

	const reads = [...readSet].sort();
	const does = [...doesSet];
	const plugins = [...pluginMap.values()];
	const feeds = [...feedSet].sort();
	const name = Array.from(card.title.trim() || 'Studio card')
		.slice(0, TITLE_MAX)
		.join('');
	const manifest: Record<string, unknown> = {
		api: 1,
		name,
		description: `Made from the Studio card ${name}.`,
		stock,
		sizes,
		default_width: sizes.includes(card.width) ? card.width : 'half',
		rows: [1, 2, 3],
		default_rows: Math.min(Math.max(card.rows, 1), 3),
		reads,
		does
	};
	if (storage) manifest.storage = true;
	if (plugins.length > 0) manifest.plugins = plugins;
	if (feeds.length > 0) manifest.feeds = feeds;

	const sources = Object.fromEntries(
		def.sources.map((source) => [
			source.id,
			{ read: source.read, kind: ITEMS[source.read] ?? null, params: source.params ?? {} }
		])
	);
	const kinds = [...new Set(Object.values(sources).map((source) => source.kind))].filter(
		(kind): kind is string => kind !== null
	);
	const readers = kinds.map((kind) => READERS[kind]).join('\n');
	const json = (value: unknown) => JSON.stringify(value, null, 2).replace(/</g, '\\u003c');
	const styleBlock = extraStyles.length
		? STYLE.replace('</style>', () => `${extraStyles.join('\n')}\n</style>`)
		: STYLE;
	const customScriptSection = extraScripts.length
		? `\n\n// Custom blocks from Card Studio\n${extraScripts
				.map(
					(entry) =>
						`// Custom block: ${entry.id}\nawait (async () => {\n${entry.code.replace(/<\/script/gi, '<\\/script')}\n})().catch(report);`
				)
				.join('\n\n')}`
		: '';

	return `<script type="application/json" id="dn-card">
${json(manifest)}
</script>
${styleBlock}
<div class="card" id="card">
${markup(def, customParts)}
</div>
<script type="module">
const sources = ${json(sources)};
const blocks = ${json(blockPlan(def))};
const readers = {
${readers}
};
${RUNTIME}${customScriptSection}
</script>
`;
}
