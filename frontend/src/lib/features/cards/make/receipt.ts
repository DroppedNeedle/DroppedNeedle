// The trust receipt: what a Code card says it reads and does, in plain
// words, with what this viewer and this server cannot give it marked on
// its row. Built from the manifest only, so it reads the same before a
// card is saved as after.
import type { ReceiptSection } from '$lib/ui/Receipt.svelte';
import type { CardAction, CardCapabilities } from '../queries/cards.svelte';
import { ACTION_REGISTRY, READ_FEED_REGISTRY, isCanonicalReadId } from '../runtime/manifest';
import type { SkillNamedFeed, SkillPluginRoute } from './agentSkill';

export interface ReceiptContext {
	isAdmin: boolean;
	/** A house card: personal reads answer nothing on it. */
	house: boolean;
	/** Plugin routes an admin allowed for cards; none until they are listed. */
	pluginRoutes?: readonly SkillPluginRoute[];
	/** Named feeds this viewer may read; none until they are listed. */
	namedFeeds?: readonly SkillNamedFeed[];
}

export const CANT_LINES = [
	'Reach the internet itself',
	'See your session',
	'Request or download music',
	'Touch library files',
	'Change settings'
] as const;

const PLUGIN_VERBS = { GET: 'reads', POST: 'sends', DELETE: 'removes' } as const;

function readRow(id: string, ctx: ReceiptContext) {
	if (!isCanonicalReadId(id)) return { label: id, values: ['UNKNOWN'] };
	const entry = READ_FEED_REGISTRY[id];
	if (entry.adminOnly && !ctx.isAdmin) return { label: entry.label, values: ['ADMINS ONLY'] };
	if (entry.personalOnly && ctx.house)
		return { label: entry.label, values: ['NOT ON HOUSE CARDS'] };
	return { label: entry.label, values: [] };
}

/** The receipt's sections, in the order a person reads them; a section is there only when declared. */
export function receiptSections(caps: CardCapabilities, ctx: ReceiptContext): ReceiptSection[] {
	const sections: ReceiptSection[] = [];
	const reads = caps.reads ?? [];
	if (reads.length) sections.push({ head: 'Reads', rows: reads.map((id) => readRow(id, ctx)) });

	const does = (caps.does ?? []) as CardAction[];
	if (does.length) {
		sections.push({
			head: 'Does',
			rows: does.map((action) => ({ label: ACTION_REGISTRY[action]?.label ?? action, values: [] }))
		});
	}

	if (caps.storage) {
		sections.push({
			head: 'Storage',
			rows: [{ label: 'Keeps its own notes for you (up to 64 KB)', values: [] }]
		});
	}

	const plugins = caps.plugins ?? [];
	if (plugins.length) {
		const allowed = new Set(
			(ctx.pluginRoutes ?? []).map((route) => `${route.plugin}:${route.method}:${route.path}`)
		);
		sections.push({
			head: 'Plugin',
			rows: plugins.map((route) => {
				const verb = PLUGIN_VERBS[route.method as keyof typeof PLUGIN_VERBS] ?? 'calls';
				const ok = allowed.has(`${route.plugin}:${route.method}:${route.path}`);
				return {
					label: `${route.plugin}: ${verb} ${route.path}`,
					values: ok ? [] : ['NOT ALLOWED']
				};
			})
		});
	}

	const feeds = caps.feeds ?? [];
	if (feeds.length) {
		const known = new Map((ctx.namedFeeds ?? []).map((feed) => [feed.slug, feed]));
		sections.push({
			head: 'Feed',
			rows: feeds.map((slug) => {
				const feed = known.get(slug);
				return feed
					? { label: `${slug} (${feed.format.toUpperCase()}, set up by an admin)`, values: [] }
					: { label: slug, values: ['UNAVAILABLE'] };
			})
		});
	}

	sections.push({ head: "Can't", rows: CANT_LINES.map((label) => ({ label, values: [] })) });
	return sections;
}

/** True when a row says this viewer or server cannot give the card something it asks for. */
export function receiptHasGaps(sections: readonly ReceiptSection[]): boolean {
	return sections.some((section) => (section.rows ?? []).some((row) => row.values.length > 0));
}

/** The receipt as plain lines, for Copy for agent: "READS: Now playing, Library albums". */
export function receiptLines(sections: readonly ReceiptSection[]): string[] {
	return sections.map((section) => {
		const rows = (section.rows ?? []).map((row) =>
			row.values.length ? `${row.label} (${row.values.join(' ').toLowerCase()})` : row.label
		);
		return `${section.head.toUpperCase()}: ${rows.join(', ')}`;
	});
}
