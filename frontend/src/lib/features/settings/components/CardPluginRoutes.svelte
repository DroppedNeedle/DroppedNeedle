<!--
	Plugin routes for cards, inside Custom cards: each route an enabled
	plugin offers to cards, under its plugin's name, with its method, its
	path and the plugin's own line on what it does, and a switch that lets
	Code cards call it. Off by default. The switches change the section's
	draft; its SaveBar saves them with the rest.
-->
<script lang="ts">
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import {
		getPluginCardRoutesQuery,
		type PluginCardRouteView
	} from '$lib/features/settings/queries/cardFeeds.svelte';
	import { routeGroups } from './customCards';

	interface Props {
		/** The route keys allowed in the draft. */
		allowed: readonly string[];
		onchange: (allowed: string[]) => void;
	}

	let { allowed, onchange }: Props = $props();

	const routes = getPluginCardRoutesQuery();

	function toggle(key: string, on: boolean) {
		const rest = allowed.filter((each) => each !== key);
		// kept in order, so a switch turned off and on again leaves the draft as saved
		onchange(on ? [...rest, key].sort() : rest);
	}

	const writes = (route: PluginCardRouteView) => route.method !== 'GET';
</script>

<Card variant="bordered" padding="md">
	<p class="dn-set-kicker">Plugin routes for cards</p>
	<QueryBoundary query={routes} what="the plugin routes">
		{#snippet children(answer)}
			{@const offered = new Set(answer.routes.map((route) => route.key))}
			{@const kept = allowed.filter((key) => !offered.has(key)).length}
			{#if answer.routes.length === 0}
				<p class="mt-2 text-sm text-muted">No enabled plugin offers a card route.</p>
			{:else}
				<div class="dn-card-routes">
					{#each routeGroups(answer.routes) as group (group.plugin)}
						<p class="dn-card-routes__plugin">{group.name}</p>
						{#each group.routes as route (route.key)}
							<label class="dn-card-routes__row">
								<span class="dn-card-routes__what">
									<span class="dn-card-routes__line">
										<span class="dn-card-routes__method">{route.method}</span>
										<span class="dn-card-routes__path">{route.path}</span>
										{#if route.auth === 'admin'}
											<StatusChip size="xs">Admins only</StatusChip>
										{/if}
									</span>
									<span class="dn-card-routes__note">
										{writes(route) ? 'Writes, on a click in the card. ' : ''}{route.description ??
											''}
									</span>
								</span>
								<ToggleRow
									bare
									label="Let cards call {group.name} {route.method} {route.path}"
									bind:checked={
										() => allowed.includes(route.key), (on: boolean) => toggle(route.key, on)
									}
								/>
							</label>
						{/each}
					{/each}
				</div>
			{/if}
			{#if kept}
				<p class="mt-2 text-sm text-muted">
					{kept} allowed {kept === 1 ? 'route is' : 'routes are'} kept for a plugin that is off.
				</p>
			{/if}
		{/snippet}
	</QueryBoundary>
</Card>

<style>
	.dn-card-routes {
		display: grid;
		margin-top: 0.5rem;
	}
	.dn-card-routes__plugin {
		margin: 0.75rem 0 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-card-routes__row {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-height: 2.75rem;
		padding: 0.375rem 0;
		border-bottom: 1px solid var(--dn-line);
		cursor: pointer;
	}
	.dn-card-routes__what {
		display: grid;
		flex: 1 1 auto;
		gap: 0.125rem;
		min-width: 0;
	}
	.dn-card-routes__line {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
	.dn-card-routes__method {
		padding: 0 0.3125rem;
		border: 1px solid var(--dn-line);
		border-radius: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 700;
		letter-spacing: 0.1em;
	}
	.dn-card-routes__path {
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
		overflow-wrap: anywhere;
	}
	.dn-card-routes__note {
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
</style>
