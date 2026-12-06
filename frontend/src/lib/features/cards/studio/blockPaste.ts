// Paste helper for a Custom Studio block: extracts the HTML fragment from an
// agent's reply, optionally imports valid capability fields from an embedded
// `<script type="application/json" id="dn-block">` (or `id="dn-card"`), and
// strips that manifest script tag from the block HTML.
import { extractCardHtml } from '../make/paste';
import type { CardAction, CardPluginCapability, CustomBlockCode } from '../queries/cards.svelte';
import { ACTION_REGISTRY, READ_FEED_REGISTRY, isCanonicalReadId } from '../runtime/manifest';
import { routeKey } from '../state/sources';
import { VISUAL_LIMITS, allBlocks, type VisualCardDefinition } from '../visual/document';

export interface BlockPasteOptions {
	house: boolean;
	isAdmin: boolean;
}

export type BlockPasteResult =
	| {
			ok: true;
			html: string;
			patch: Partial<CustomBlockCode>;
			importedManifest: boolean;
			leftOut: number;
	  }
	| { ok: false; message: string };

const PLUGIN_NAME_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;
const PLUGIN_PATH_RE = /^[a-z0-9][a-z0-9/_-]{0,63}$/;
const FEED_SLUG_RE = /^[a-z0-9][a-z0-9-]{0,47}$/;
const VALID_METHODS = new Set(['GET', 'POST', 'DELETE']);

function isValidPluginPath(path: string): boolean {
	if (!PLUGIN_PATH_RE.test(path)) return false;
	if (path.endsWith('/') || path.includes('//')) return false;
	return path.split('/').every((seg) => seg.length > 0 && seg !== '.' && seg !== '..');
}

const MANIFEST_SCRIPT_RE =
	/<script\b([^>]*)\bid\s*=\s*["']?(?:dn-block|dn-card)["']?([^>]*)>([\s\S]*?)<\/script\s*>/i;

function isJsonScriptAttrs(attrs: string): boolean {
	return /\btype\s*=\s*["']?application\/json["']?/i.test(attrs);
}

/**
 * Extracts block HTML from raw pasted text. If a `dn-block` or `dn-card` JSON
 * script tag is present, valid capability fields (`height`, `reads`, `does`,
 * `storage`, `plugins`, `feeds`) are returned in `patch` and the script tag is
 * stripped cleanly from `html`.
 */
export function parseBlockPaste(raw: string, opts: BlockPasteOptions): BlockPasteResult {
	const found = extractCardHtml(raw);
	if (!found.ok) return found;

	let html = found.html;
	const patch: Partial<CustomBlockCode> = {};
	let importedManifest = false;

	const match = MANIFEST_SCRIPT_RE.exec(html);
	if (match) {
		const attrs = `${match[1] ?? ''} ${match[2] ?? ''}`;
		if (isJsonScriptAttrs(attrs)) {
			const jsonText = (match[3] ?? '').trim();
			try {
				const parsed = JSON.parse(jsonText) as Record<string, unknown>;
				if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
					if (
						typeof parsed.height === 'number' &&
						Number.isInteger(parsed.height) &&
						parsed.height >= VISUAL_LIMITS.customMinHeight &&
						parsed.height <= VISUAL_LIMITS.customMaxHeight
					) {
						patch.height = parsed.height;
					}
					if (Array.isArray(parsed.reads)) {
						const reads = new Set<string>();
						for (const item of parsed.reads) {
							if (typeof item !== 'string' || !isCanonicalReadId(item)) continue;
							const meta = READ_FEED_REGISTRY[item];
							if (meta.adminOnly && !opts.isAdmin) continue;
							if (meta.personalOnly && opts.house) continue;
							if (reads.size < VISUAL_LIMITS.reads) reads.add(item);
						}
						patch.reads = [...reads];
					}
					if (Array.isArray(parsed.does)) {
						const does = new Set<CardAction>();
						for (const item of parsed.does) {
							if (
								typeof item === 'string' &&
								Object.prototype.hasOwnProperty.call(ACTION_REGISTRY, item)
							) {
								does.add(item as CardAction);
							}
						}
						patch.does = [...does];
					}
					if (typeof parsed.storage === 'boolean') {
						patch.storage = parsed.storage;
					}
					if (Array.isArray(parsed.plugins)) {
						const plugins: CardPluginCapability[] = [];
						const seen = new Set<string>();
						for (const item of parsed.plugins) {
							if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
							const entry = item as Record<string, unknown>;
							if (
								typeof entry.plugin !== 'string' ||
								!PLUGIN_NAME_RE.test(entry.plugin) ||
								typeof entry.method !== 'string' ||
								!VALID_METHODS.has(entry.method) ||
								typeof entry.path !== 'string' ||
								!isValidPluginPath(entry.path)
							) {
								continue;
							}
							const key = `${entry.plugin}:${entry.method}:${entry.path}`;
							if (seen.has(key) || plugins.length >= VISUAL_LIMITS.plugins) continue;
							seen.add(key);
							plugins.push({
								plugin: entry.plugin,
								method: entry.method as CardPluginCapability['method'],
								path: entry.path
							});
						}
						patch.plugins = plugins;
					}
					if (Array.isArray(parsed.feeds)) {
						const feeds = new Set<string>();
						for (const item of parsed.feeds) {
							if (typeof item === 'string' && FEED_SLUG_RE.test(item)) {
								if (feeds.size < VISUAL_LIMITS.feeds) feeds.add(item);
							}
						}
						patch.feeds = [...feeds];
					}
					importedManifest = true;
				}
			} catch {
				// Leave invalid JSON manifest alone so the user sees it in the editor.
			}
			if (importedManifest) {
				html = `${html.slice(0, match.index)}${html.slice(match.index + match[0].length)}`.trim();
			}
		}
	}

	if (!html.trim()) {
		return { ok: false, message: 'The paste had a manifest but no block HTML.' };
	}

	return { ok: true, html, patch, importedManifest, leftOut: found.leftOut };
}

/**
 * Clamps imported reads, plugin routes, and named feeds on `patch` to the
 * card-wide caps (8 reads, 8 plugin routes, 4 feeds) while deduplicating
 * against the parent card's sources and other custom blocks.
 */
export function clampPatchToCardCaps(
	patch: Partial<CustomBlockCode>,
	definition: VisualCardDefinition,
	blockId: string
): Partial<CustomBlockCode> {
	const out: Partial<CustomBlockCode> = { ...patch };
	const otherBlocks = allBlocks(definition).filter(
		(each) => each.kind === 'custom' && each.id !== blockId
	);

	if (out.reads) {
		const otherReads = new Set<string>(definition.sources.map((s) => s.read));
		for (const each of otherBlocks) {
			for (const r of each.code?.reads ?? []) otherReads.add(r);
		}
		const kept: string[] = [];
		const addedNew = new Set<string>();
		for (const r of out.reads) {
			if (otherReads.has(r)) {
				kept.push(r);
			} else if (otherReads.size + addedNew.size < VISUAL_LIMITS.reads) {
				addedNew.add(r);
				kept.push(r);
			}
		}
		out.reads = kept;
	}

	if (out.plugins) {
		const otherPlugins = new Set<string>();
		for (const each of otherBlocks) {
			for (const p of each.code?.plugins ?? []) otherPlugins.add(routeKey(p));
		}
		const kept: CardPluginCapability[] = [];
		const addedNew = new Set<string>();
		for (const p of out.plugins) {
			const key = routeKey(p);
			if (otherPlugins.has(key)) {
				kept.push(p);
			} else if (otherPlugins.size + addedNew.size < VISUAL_LIMITS.plugins) {
				addedNew.add(key);
				kept.push(p);
			}
		}
		out.plugins = kept;
	}

	if (out.feeds) {
		const otherFeeds = new Set<string>();
		for (const each of otherBlocks) {
			for (const f of each.code?.feeds ?? []) otherFeeds.add(f);
		}
		const kept: string[] = [];
		const addedNew = new Set<string>();
		for (const f of out.feeds) {
			if (otherFeeds.has(f)) {
				kept.push(f);
			} else if (otherFeeds.size + addedNew.size < VISUAL_LIMITS.feeds) {
				addedNew.add(f);
				kept.push(f);
			}
		}
		out.feeds = kept;
	}

	return out;
}
