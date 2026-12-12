import type { jamHost } from './jamHost.svelte';

/** The host's half, and the panel it has the player show. No page loads them as it opens, but a host's. */
export async function loadHost(): Promise<typeof jamHost> {
	const [{ jamHost }, { default: panel }] = await Promise.all([
		import('./jamHost.svelte'),
		import('../components/JamTab.svelte')
	]);
	jamHost.use(panel);
	return jamHost;
}
