// The outside sources a Code card may call on this server, as this viewer
// sees them: the plugin routes offered to cards (each with whether an admin
// allowed it, and who may call it) and the named feeds they may read. The
// receipt, the agent skill, the board's tape and the Place view all read
// a card's manifest against them the same way.
import { READ_FEED_REGISTRY, isCanonicalReadId } from '../runtime/manifest';
import type { CardCapabilities } from '../queries/cards.svelte';
import type { SkillNamedFeed, SkillPluginRoute } from '../make/agentSkill';

/** One plugin route offered to cards. */
export interface CardRouteState extends SkillPluginRoute {
	/** An admin allowed it for cards in Settings. */
	allowed: boolean;
	/** Who may call it: everyone, or admins only. */
	auth: 'admin' | 'user';
}

export type PluginRouteStatus = 'ok' | 'off' | 'not_allowed' | 'admins_only' | 'unavailable';

/** Everything outside the card it may call here. */
export interface CardSources {
	routes: CardRouteState[];
	feeds: SkillNamedFeed[];
}

type RouteRef = Pick<SkillPluginRoute, 'plugin' | 'method' | 'path'>;

export const routeKey = (route: RouteRef) => `${route.plugin}:${route.method}:${route.path}`;

/** The routes the agent skill teaches: allowed, and callable by this viewer. */
export function skillRoutes(
	routes: readonly CardRouteState[],
	isAdmin: boolean
): SkillPluginRoute[] {
	return routes
		.filter((route) => route.allowed && (route.auth === 'user' || isAdmin))
		.map(({ plugin, method, path, description }) => ({ plugin, method, path, description }));
}

/**
 * Whether a declared route answers this viewer. A route an admin cannot
 * find is off (its plugin is off, gone, or offers it to no card); a member
 * is only ever shown the routes they can call, so for them it is unavailable.
 */
export function pluginStatus(
	route: RouteRef,
	routes: readonly CardRouteState[],
	isAdmin: boolean
): PluginRouteStatus {
	const found = routes.find((each) => routeKey(each) === routeKey(route));
	if (!found) return isAdmin ? 'off' : 'unavailable';
	if (!found.allowed) return 'not_allowed';
	if (found.auth === 'admin' && !isAdmin) return 'admins_only';
	return 'ok';
}

/** "1 plugin off · 2 feeds off" for a card's tape, or nothing when it has all it declares. */
export function offNote(
	caps: CardCapabilities | null | undefined,
	routes: readonly CardRouteState[],
	feeds: readonly SkillNamedFeed[],
	isAdmin: boolean
): string {
	if (!caps) return '';
	const plugins = (caps.plugins ?? []).filter(
		(route) => pluginStatus(route, routes, isAdmin) !== 'ok'
	).length;
	const readable = new Set(feeds.map((feed) => feed.slug));
	const missing = (caps.feeds ?? []).filter((slug) => !readable.has(slug)).length;
	return [
		plugins ? `${plugins} ${plugins === 1 ? 'plugin' : 'plugins'} off` : '',
		missing ? `${missing} ${missing === 1 ? 'feed' : 'feeds'} off` : ''
	]
		.filter(Boolean)
		.join(' · ');
}

/**
 * What a house card can give an admin but not the members who see it: its
 * admin-only reads, plugin routes only admins may call, and feeds kept
 * from members.
 */
export function membersMiss(
	caps: CardCapabilities,
	routes: readonly CardRouteState[],
	adminFeeds: readonly { slug: string; allow_members: boolean }[]
): string[] {
	const reads = (caps.reads ?? []).flatMap((id) =>
		isCanonicalReadId(id) && READ_FEED_REGISTRY[id].adminOnly ? [READ_FEED_REGISTRY[id].label] : []
	);
	const plugins = (caps.plugins ?? []).flatMap((route) => {
		const found = routes.find((each) => routeKey(each) === routeKey(route));
		return found?.auth === 'admin' ? [`${route.plugin} ${route.path}`] : [];
	});
	const feeds = (caps.feeds ?? []).filter(
		(slug) => adminFeeds.find((feed) => feed.slug === slug)?.allow_members === false
	);
	return [...reads, ...plugins, ...feeds];
}

/** A plugin route as the server lists it for cards. */
interface ListedRoute {
	plugin: string;
	method: 'GET' | 'POST' | 'DELETE';
	path: string;
	description?: string;
	allowed: boolean;
	auth: 'admin' | 'user';
}

export function routeStates(listed: readonly ListedRoute[]): CardRouteState[] {
	return listed.map(({ plugin, method, path, description, allowed, auth }) => ({
		plugin,
		method,
		path,
		description: description ?? '',
		allowed,
		auth
	}));
}

/** The named feeds this viewer may read, as the agent skill and the receipt name them. */
export function feedStates(
	listed: readonly { slug: string; format: 'json' | 'rss'; description: string }[]
): SkillNamedFeed[] {
	return listed.map(({ slug, format, description }) => ({ slug, format, description }));
}
