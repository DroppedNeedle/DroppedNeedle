<!--
	People picked by name from the server's users: who is chosen, each with a
	button to take them off, then a box that finds more, so it reads the same
	with three users or three hundred. Replaces the list and the search box
	that sat in the Share playlist dialog.
	`chosen` and `typed` (the box's text) are the caller's, to bind.
	`people` is the directory query; when it fails, who is chosen still shows.
	`loading` and `failed` replace its stock looks, as on QueryBoundary.
	Without a `legend` who is chosen is a plain list that scrolls, for a sheet
	whose title says it already, and nothing shows while there are none.
	The signed-in person is never offered, nor anyone in `exclude`.
	With `max` chosen nobody can be added, and `maxText` says why.
	`make` turns a person into the caller's own kind of entry, and `extra`
	draws what that adds to a chosen row, before its button.
-->
<script lang="ts" generics="Chosen extends { id: string; display_name: string }">
	import type { Snippet } from 'svelte';
	import { Plus, Search, X } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';

	type Person = { id: string; display_name: string };

	interface Props {
		chosen: Chosen[];
		typed?: string;
		people: {
			data: Person[] | undefined;
			isPending: boolean;
			isError: boolean;
			error: unknown;
			refetch: () => unknown;
		};
		/** Over the people chosen. */
		legend?: string;
		/** In their place while there are none. */
		emptyText?: string;
		/** The box's words. */
		placeholder?: string;
		/** When nobody matches. */
		noneText?: string;
		exclude?: ReadonlySet<string>;
		max?: number;
		maxText?: string;
		make?: (person: Person) => Chosen;
		extra?: Snippet<[Chosen]>;
		loading?: Snippet;
		failed?: Snippet<[unknown, () => void]>;
	}

	let {
		chosen = $bindable(),
		typed = $bindable(''),
		people,
		legend,
		emptyText,
		placeholder = 'Add people by name',
		noneText = 'No one else by that name. People show up here once they save a display name under Profile.',
		exclude,
		max = Infinity,
		maxText,
		make = (person) => person as Chosen,
		extra,
		loading,
		failed
	}: Props = $props();

	/** Matches shown at once; more letters narrow the rest. */
	const MATCHES = 6;

	const full = $derived(chosen.length >= max);

	function matches(users: Person[]): Person[] {
		const wanted = typed.trim().toLowerCase();
		if (!wanted) return [];
		return users
			.filter(
				(user) =>
					user.id !== authStore.user?.id &&
					!exclude?.has(user.id) &&
					!chosen.some((person) => person.id === user.id) &&
					user.display_name.toLowerCase().includes(wanted)
			)
			.slice(0, MATCHES);
	}

	function add(user: Person) {
		chosen = [...chosen, make(user)];
		typed = '';
	}
</script>

<div class="flex flex-col {legend ? 'gap-4' : 'gap-2'}">
	<fieldset
		class={legend ? 'flex flex-col gap-3 max-md:gap-0' : '-mb-1 max-h-48 overflow-y-auto'}
		aria-label={legend ? undefined : 'People chosen'}
		hidden={!legend && chosen.length === 0}
	>
		{#if legend}
			<legend class="mb-3 font-mono text-xs font-semibold tracking-[0.16em] text-muted uppercase">
				{legend}
			</legend>
		{/if}
		{#each chosen as person (person.id)}
			<div
				class="flex items-center gap-3 text-sm font-medium max-md:min-h-11 {legend
					? ''
					: 'min-h-9'}"
			>
				<span class="min-w-0 flex-1 truncate">{person.display_name}</span>
				{@render extra?.(person)}
				<IconButton
					size="xs"
					icon={X}
					label="Remove {person.display_name}"
					class="max-md:size-11"
					onclick={() => (chosen = chosen.filter((other) => other.id !== person.id))}
				/>
			</div>
		{:else}
			{#if emptyText}<p class="text-sm text-muted">{emptyText}</p>{/if}
		{/each}
	</fieldset>
	<QueryBoundary query={people} what="this server's users" {loading} {failed}>
		{#snippet children(users)}
			{@const found = matches(users)}
			<div class="flex flex-col gap-2">
				<Input label="Add people" {placeholder} icon={Search} class="w-full" bind:value={typed} />
				{#if found.length > 0}
					<div class="flex flex-col gap-2 max-md:gap-0">
						{#each found as user (user.id)}
							<div class="flex items-center justify-between gap-3 px-1 text-sm max-md:min-h-11">
								<span class="truncate">{user.display_name}</span>
								<IconButton
									size="xs"
									icon={Plus}
									label="Add {user.display_name}"
									class="max-md:size-11"
									disabled={full}
									onclick={() => add(user)}
								/>
							</div>
						{/each}
					</div>
				{:else if typed.trim()}
					<p class="px-1 text-sm text-muted">{noneText}</p>
				{/if}
				{#if full && maxText}
					<p class="px-1 text-sm font-medium" role="status">{maxText}</p>
				{/if}
			</div>
		{/snippet}
	</QueryBoundary>
</div>
