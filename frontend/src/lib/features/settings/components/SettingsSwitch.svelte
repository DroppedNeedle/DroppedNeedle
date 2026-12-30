<!--
	A settings form that is one switch, for a row that is one switch: the
	switch alone, saved with the rest of the stored record it belongs to. On
	a Settings page the page saves it; on its own it has its own Save. Given
	`section`, it is one field of a form the page already holds for that
	record, so two rows over one record share one draft.
-->
<script lang="ts" generics="T extends object">
	import { untrack } from 'svelte';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection, type SettingsSection } from '$lib/ui/settingsSection.svelte';

	type Props = {
		/** The record's boolean the switch sets. */
		field: keyof T;
		/** The switch's name. */
		label: string;
	} & (
		| {
				/** The page's form for the record. */
				section: SettingsSection<T>;
				read?: never;
				save?: never;
		  }
		| {
				section?: never;
				/** Makes the stored record's read, such as `getLyricsSettingsQuery`. */
				read: () => Parameters<typeof createSettingsSection<T>>[0];
				/** Makes its save. */
				save: () => Parameters<typeof createSettingsSection<T>>[1];
		  }
	);

	let { section, read, save, field, label }: Props = $props();

	const shared = untrack(() => section);
	const form = shared ?? untrack(() => createSettingsSection(read!(), save!()));
	const key = untrack(() => field);
</script>

<QueryBoundary query={form} what={label} loadingClass="inline-flex items-center">
	{#snippet loading()}
		<span class="skeleton block h-5 w-9 rounded-full" aria-hidden="true"></span>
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
		{#if !shared}<SaveBar {...form.bar} />{/if}
	{/snippet}
</QueryBoundary>
