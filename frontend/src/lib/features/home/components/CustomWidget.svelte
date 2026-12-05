<!--
	One custom widget, loaded by its kind the first time a board holds one,
	so a Home with no custom widgets loads none of their code. While its code
	loads it holds its place; if the code cannot load it says so with Retry.
	The widget itself reads its own data and draws its own states.
-->
<script lang="ts" module>
	import type { Component } from 'svelte';
	import type { CustomWidgetKind } from '../queries/layouts.svelte';
	import type { CustomWidgetProps } from './widgets/types';

	type Loaded = { default: Component<CustomWidgetProps> };

	const LOADERS: Record<CustomWidgetKind, () => Promise<unknown>> = {
		playlist_shelf: () => import('./widgets/PlaylistShelfWidget.svelte'),
		smart_playlist_shelf: () => import('./widgets/SmartPlaylistShelfWidget.svelte'),
		library_shelf: () => import('./widgets/LibraryShelfWidget.svelte'),
		artist_spotlight: () => import('./widgets/ArtistSpotlightWidget.svelte'),
		genre_spotlight: () => import('./widgets/GenreSpotlightWidget.svelte'),
		shortcuts: () => import('./widgets/ShortcutsWidget.svelte'),
		stat_ticket: () => import('./widgets/StatTicketWidget.svelte'),
		my_requests: () => import('./widgets/MyRequestsWidget.svelte'),
		admin_downloads: () => import('./widgets/AdminDownloadsWidget.svelte')
	};

	// Each kind's code, once loaded, for every widget of that kind; read
	// only when a widget mounts or changes kind, never by the markup.
	const loaded = new Map<CustomWidgetKind, Component<CustomWidgetProps>>(); // eslint-disable-line svelte/prefer-svelte-reactivity

	export function loadCustomWidget(kind: CustomWidgetKind): Promise<Component<CustomWidgetProps>> {
		const known = loaded.get(kind);
		if (known) return Promise.resolve(known);
		return LOADERS[kind]().then((module) => {
			const widget = (module as Loaded).default;
			loaded.set(kind, widget);
			return widget;
		});
	}
</script>

<script lang="ts">
	import Button from '$lib/ui/Button.svelte';

	let { config, look, rows, perRow }: CustomWidgetProps = $props();

	const kind = $derived(config.widget);
	let Widget = $state<Component<CustomWidgetProps> | null>(null);
	let failed = $state(false);
	let attempt = $state(0);

	$effect(() => {
		void attempt;
		const wanted = kind;
		const ready = loaded.get(wanted) ?? null;
		Widget = ready;
		if (ready) return;
		let gone = false;
		failed = false;
		loadCustomWidget(wanted)
			.then((widget) => {
				if (!gone) Widget = widget;
			})
			.catch(() => {
				if (!gone) failed = true;
			});
		return () => {
			gone = true;
		};
	});
</script>

{#if Widget}
	<Widget {config} {look} {rows} {perRow} />
{:else if failed}
	<p class="flex flex-wrap items-center gap-2 text-sm" role="alert">
		Couldn't load this widget.
		<Button variant="caps-link" size="xs" onclick={() => (attempt += 1)}>Retry</Button>
	</p>
{:else}
	<div class="skeleton skeleton-shimmer h-32 w-full" aria-hidden="true"></div>
{/if}
