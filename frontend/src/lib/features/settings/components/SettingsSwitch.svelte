<!--
	A settings form that is one switch, for a row that is one switch: the
	switch alone, saved with the rest of the stored record it belongs to. On
	a Settings page the page saves it; on its own it has its own Save.
-->
<script lang="ts" generics="T extends object">
	import { untrack } from 'svelte';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	interface Props {
		/** Makes the stored record's read, such as `getLyricsSettingsQuery`. */
		read: () => Parameters<typeof createSettingsSection<T>>[0];
		/** Makes its save. */
		save: () => Parameters<typeof createSettingsSection<T>>[1];
		/** The record's boolean the switch sets. */
		field: keyof T;
		/** The switch's name. */
		label: string;
	}

	let { read, save, field, label }: Props = $props();

	const section = untrack(() => createSettingsSection(read(), save()));
	const key = untrack(() => field);
</script>

<QueryBoundary query={section} what={label}>
	{#snippet loading()}
		<span class="skeleton block h-5 w-9 rounded-full" aria-label="Loading {label}"></span>
	{/snippet}
	{#snippet failed(_error, retry)}
		<Button size="xs" variant="outline" onclick={retry}>Try again</Button>
	{/snippet}
	{#snippet children(draft)}
		<ToggleRow
			bare
			{label}
			bind:checked={
				() => draft[key] as boolean, (on) => ((draft as Record<keyof T, unknown>)[key] = on)
			}
		/>
		<SaveBar {...section.bar} />
	{/snippet}
</QueryBoundary>
