<script module lang="ts">
	/** Hand-edited URLs can contain a valid empty group. Preserve invalid
	 * links so the user can still inspect and replace them in the dialog. */
	export function activeRules(raw: string | null): string {
		if (!raw) return '';
		try {
			const group = JSON.parse(raw);
			if (
				(group?.match === 'all' || group?.match === 'any') &&
				Array.isArray(group.rules) &&
				group.rules.length === 0
			)
				return '';
		} catch {
			return raw;
		}
		return raw;
	}
</script>

<script lang="ts">
	import { untrack } from 'svelte';
	import { Plus, Trash2 } from 'lucide-svelte';
	import type { components } from '$lib/api/v3/openapi';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import TrackRuleArtistPicker from './TrackRuleArtistPicker.svelte';

	type Group = components['schemas']['TrackRuleGroup'];
	type Rule = Group['rules'][number];
	type NumberRule = Extract<Rule, { value: number }>;
	const numberBounds = {
		rating: [1, 5],
		year: [1, 9999],
		plays: [0, 1_000_000],
		lastPlayed: [1, 36500]
	} satisfies Record<NumberRule['field'], [number, number]>;

	function validNumber(field: NumberRule['field'], value: unknown): boolean {
		const [min, max] = numberBounds[field];
		return typeof value === 'number' && Number.isInteger(value) && value >= min && value <= max;
	}

	let {
		open = $bindable(false),
		title = 'Smart filters',
		description = 'Combine rules to narrow your track list.',
		availableFields,
		rules,
		onApply,
		onSave
	}: {
		open: boolean;
		title?: string;
		description?: string;
		availableFields?: readonly Rule['field'][];
		rules: string;
		onApply: (rules: string | null, group: Group) => void;
		onSave?: (rules: Group) => void;
	} = $props();

	const MAX_RULES = 8;
	const fields = {
		rating: 'My rating',
		year: 'Release year',
		plays: 'My plays',
		lastPlayed: 'Last played',
		favorite: 'Favourite',
		artist: 'Artist',
		genre: 'Genre'
	} satisfies Record<Rule['field'], string>;
	const shownFields = $derived(availableFields ?? (Object.keys(fields) as Rule['field'][]));
	const seedRules: Record<Rule['field'], Rule> = {
		rating: { field: 'rating', op: 'atLeast', value: 4 },
		year: { field: 'year', op: 'is', value: new Date().getFullYear() },
		plays: { field: 'plays', op: 'atLeast', value: 1 },
		lastPlayed: { field: 'lastPlayed', op: 'olderThan', value: 90 },
		favorite: { field: 'favorite', op: 'is', value: true },
		artist: { field: 'artist', op: 'is', value: '' },
		genre: { field: 'genre', op: 'is', value: '' }
	};

	function isRule(rule: unknown): rule is Rule {
		if (!rule || typeof rule !== 'object' || !('field' in rule && 'op' in rule && 'value' in rule))
			return false;
		const { field, op, value } = rule;
		switch (field) {
			case 'rating':
			case 'year':
			case 'plays':
				return (op === 'is' || op === 'atLeast' || op === 'atMost') && validNumber(field, value);
			case 'lastPlayed':
				return (op === 'within' || op === 'olderThan') && validNumber(field, value);
			case 'favorite':
				return op === 'is' && typeof value === 'boolean';
			case 'artist':
				return op === 'is' && typeof value === 'string';
			case 'genre':
				return (op === 'is' || op === 'isNot') && typeof value === 'string';
			default:
				return false;
		}
	}

	function readGroup(raw: string): Group | null {
		try {
			const group = JSON.parse(raw || '{"match":"all","rules":[]}');
			if (
				(group?.match === 'all' || group?.match === 'any') &&
				Array.isArray(group.rules) &&
				group.rules.length <= MAX_RULES &&
				group.rules.every(
					(rule: unknown) =>
						isRule(rule) && (!availableFields || availableFields.includes(rule.field))
				)
			) {
				return { match: group.match, rules: group.rules };
			}
		} catch {
			// The dialog can replace an invalid link with a new rule group.
		}
		return null;
	}

	const group = readGroup(untrack(() => rules));
	let mode = $state<Group['match']>(group?.match ?? 'all');
	let nextId = 0;
	let rows = $state((group?.rules ?? []).map((rule) => ({ id: nextId++, rule })));
	const draft = $derived<Group>({
		match: mode,
		rules: rows.map(({ rule }) =>
			rule.field === 'artist' || rule.field === 'genre'
				? { ...rule, value: rule.value.trim() }
				: { ...rule }
		)
	});
	const serialized = $derived(JSON.stringify(draft));
	const tooLong = $derived(new TextEncoder().encode(serialized).length > 4096);
	const ready = $derived(
		!tooLong &&
			rows.every(({ rule }) =>
				rule.field === 'artist' || rule.field === 'genre'
					? rule.value.trim() &&
						!/\p{Cc}/u.test(rule.value.trim()) &&
						rule.value.trim().length <= (rule.field === 'artist' ? 128 : 160)
					: rule.field === 'favorite' || validNumber(rule.field, rule.value)
			)
	);
</script>

<Modal bind:open {title} {description} size="lg" bottomSheet>
	<div class="grid gap-4 p-4">
		{#if !group}
			<p class="text-sm text-warning" role="status">
				The current rules could not be opened. Apply to replace them.
			</p>
		{/if}
		<label class="grid gap-1 text-sm font-semibold">
			Match
			<select class="select w-full sm:w-48" bind:value={mode}>
				<option value="all">All rules</option>
				<option value="any">Any rule</option>
			</select>
		</label>
		{#each rows as row, index (row.id)}
			<fieldset class="min-w-0 rounded-lg border border-line p-3">
				<legend class="sr-only">Rule {index + 1}</legend>
				<div class="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] items-end gap-2">
					<label class="grid gap-1 text-sm">
						Field
						<select
							class="select select-sm w-full"
							value={row.rule.field}
							onchange={(e) => {
								const field = e.currentTarget.value as Rule['field'];
								row.rule = { ...seedRules[field] };
							}}
						>
							{#each shownFields as value (value)}
								<option {value}>{fields[value]}</option>
							{/each}
						</select>
					</label>
					<label class="grid gap-1 text-sm">
						Condition
						<select
							class="select select-sm w-full"
							value={row.rule.op}
							onchange={(e) => {
								const op = e.currentTarget.value;
								if (
									(row.rule.field === 'rating' ||
										row.rule.field === 'year' ||
										row.rule.field === 'plays') &&
									(op === 'is' || op === 'atLeast' || op === 'atMost')
								)
									row.rule.op = op;
								if (row.rule.field === 'genre' && (op === 'is' || op === 'isNot')) row.rule.op = op;
								if (row.rule.field === 'lastPlayed' && (op === 'within' || op === 'olderThan')) {
									row.rule.op = op;
								}
							}}
						>
							{#if row.rule.field === 'lastPlayed'}
								<option value="within">In the last</option>
								<option value="olderThan">Not in the last</option>
							{:else}
								<option value="is">Is</option>
								{#if row.rule.field === 'rating' || row.rule.field === 'year' || row.rule.field === 'plays'}
									<option value="atLeast">At least</option>
									<option value="atMost">At most</option>
								{:else if row.rule.field === 'genre'}
									<option value="isNot">Is not</option>
								{/if}
							{/if}
						</select>
					</label>
					<IconButton
						label="Remove rule {index + 1}"
						icon={Trash2}
						size="sm"
						onclick={() => (rows = rows.filter(({ id }) => id !== row.id))}
					/>
				</div>
				<div class="mt-2">
					{#if row.rule.field === 'artist'}
						<TrackRuleArtistPicker
							value={row.rule.value}
							onSelect={(value) => (row.rule = { field: 'artist', op: 'is', value })}
						/>
					{:else if row.rule.field === 'genre'}
						<Input
							bind:value={
								() => (row.rule.field === 'genre' ? row.rule.value : ''),
								(value) => {
									if (row.rule.field === 'genre') row.rule.value = String(value ?? '');
								}
							}
							label="Genre name"
							placeholder="Genre name"
							maxlength={160}
							size="sm"
							class="w-full"
						/>
					{:else if row.rule.field === 'year' || row.rule.field === 'plays' || row.rule.field === 'lastPlayed'}
						<label class="grid gap-1 text-sm">
							{row.rule.field === 'lastPlayed' ? 'Days' : fields[row.rule.field]}
							<Input
								label={row.rule.field === 'lastPlayed' ? 'Days' : fields[row.rule.field]}
								size="sm"
								type="number"
								min={numberBounds[row.rule.field][0]}
								max={numberBounds[row.rule.field][1]}
								step="1"
								value={row.rule.value}
								oninput={(event) => {
									if (
										row.rule.field === 'year' ||
										row.rule.field === 'plays' ||
										row.rule.field === 'lastPlayed'
									) {
										row.rule.value = event.currentTarget.valueAsNumber;
									}
								}}
							/>
						</label>
					{:else if row.rule.field === 'rating'}
						<select
							class="select select-sm w-full"
							aria-label="Stars"
							value={row.rule.value}
							onchange={(e) => {
								if (row.rule.field === 'rating') row.rule.value = Number(e.currentTarget.value);
							}}
						>
							{#each [1, 2, 3, 4, 5] as stars (stars)}
								<option value={stars}>{stars} {stars === 1 ? 'star' : 'stars'}</option>
							{/each}
						</select>
					{:else}
						<select
							class="select select-sm w-full"
							aria-label="Favourite value"
							value={String(row.rule.value)}
							onchange={(e) => {
								if (row.rule.field === 'favorite')
									row.rule.value = e.currentTarget.value === 'true';
							}}
						>
							<option value="true">Yes</option>
							<option value="false">No</option>
						</select>
					{/if}
				</div>
			</fieldset>
		{/each}
		{#if tooLong}<p class="text-sm text-error" role="status">
				Shorten the rule values to apply these filters.
			</p>{/if}
		<Button
			variant="outline"
			icon={Plus}
			size="sm"
			class="justify-self-start"
			disabled={rows.length >= MAX_RULES}
			onclick={() =>
				rows.push({ id: nextId++, rule: { ...seedRules[shownFields[0] ?? 'rating'] } })}
		>
			Add rule
		</Button>
	</div>
	{#snippet actions()}
		<Button variant="ghost" onclick={() => (open = false)}>Cancel</Button>
		{#if onSave}
			<Button
				variant="outline"
				disabled={!ready || rows.length === 0}
				onclick={() => {
					open = false;
					onSave?.(draft);
				}}
			>
				Save rules as playlist
			</Button>
		{/if}
		<Button
			variant="primary"
			disabled={!ready}
			onclick={() => {
				onApply(rows.length ? serialized : null, draft);
				open = false;
			}}
		>
			Apply
		</Button>
	{/snippet}
</Modal>
