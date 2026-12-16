<!--
	One typed account value in its Profile row, the username or the email:
	the field and its own Save. Until it is saved the row says "Unsaved" when
	folded, and leaving asks first. A refused save keeps the text and says why.
-->
<script lang="ts">
	import type { FullAutoFill } from 'svelte/elements';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	interface Props {
		label: string;
		/** The value as stored. */
		value: string;
		type?: 'text' | 'email';
		placeholder?: string;
		autocomplete: FullAutoFill;
		/** Stores the typed value; throws when the server refuses it. */
		onsave: (value: string) => Promise<unknown>;
		pending: boolean;
	}

	let { label, value, type = 'text', placeholder, autocomplete, onsave, pending }: Props = $props();

	const form = createSettingsSection<{ value: string }>(
		{
			get data() {
				return { value };
			},
			isPending: false,
			isError: false,
			error: null,
			refetch: () => undefined
		},
		{
			mutateAsync: async (draft) => {
				await onsave(draft.value);
				return draft;
			},
			get isPending() {
				return pending;
			}
		},
		{ normalize: (draft) => ({ value: draft.value.trim() }) }
	);
</script>

<QueryBoundary query={form} what={label.toLowerCase()}>
	{#snippet children(draft)}
		<div class="flex max-w-md flex-col gap-3">
			<TextField {label} {type} {placeholder} {autocomplete} bind:value={draft.value} />
			<SaveBar {...form.bar} sticky={false} />
		</div>
	{/snippet}
</QueryBoundary>
