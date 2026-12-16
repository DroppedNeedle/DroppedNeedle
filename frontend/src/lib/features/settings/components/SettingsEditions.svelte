<script lang="ts">
	import { settingsBlock } from './settingsLanding';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import { ArrowDown, ArrowUp, Plus, X } from 'lucide-svelte';
	import {
		createSaveEditionPreferencesMutation,
		getEditionPreferencesQuery,
		type EditionPreferences
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	const section = createSettingsSection(
		getEditionPreferencesQuery(),
		createSaveEditionPreferencesMutation()
	);

	type ListKey = 'status_order' | 'format_order' | 'countries';

	const lists: { key: ListKey; title: string; hint: string; placeholder: string }[] = [
		{
			key: 'status_order',
			title: 'Release status',
			hint: 'Official releases first, then promos, then bootlegs.',
			placeholder: 'e.g. official'
		},
		{
			key: 'format_order',
			title: 'Format',
			hint: 'A format matches when its name contains the word, so "vinyl" covers 7", 10" and 12".',
			placeholder: 'e.g. digital media'
		},
		{
			key: 'countries',
			title: 'Countries',
			hint: 'Two-letter codes (XW is worldwide).',
			placeholder: 'e.g. GB'
		}
	];

	const STATUS_LABELS: Record<string, string> = {
		official: 'Official',
		promotion: 'Promotion',
		bootleg: 'Bootleg',
		'pseudo-release': 'Pseudo-release'
	};

	const FORMAT_LABELS: Record<string, string> = {
		cd: 'CD',
		vinyl: 'Vinyl',
		'digital media': 'Digital Media',
		cassette: 'Cassette',
		sacd: 'SACD',
		dvd: 'DVD',
		'blu-ray': 'Blu-ray'
	};

	function formatEntryLabel(key: ListKey, entry: string): string {
		if (key === 'countries') return entry.toUpperCase();
		const lower = entry.trim().toLowerCase();
		if (key === 'status_order') {
			return STATUS_LABELS[lower] ?? (entry ? entry.charAt(0).toUpperCase() + entry.slice(1) : '');
		}
		return FORMAT_LABELS[lower] ?? (entry ? entry.charAt(0).toUpperCase() + entry.slice(1) : '');
	}

	const avoidable: Array<{ value: string; label: string }> = [
		{ value: 'live', label: 'Live' },
		{ value: 'compilation', label: 'Compilation' },
		{ value: 'remix', label: 'Remix' },
		{ value: 'soundtrack', label: 'Soundtrack' },
		{ value: 'demo', label: 'Demo' },
		{ value: 'dj-mix', label: 'DJ-mix' }
	];

	const dateOptions: { value: EditionPreferences['date']; label: string }[] = [
		{ value: 'earliest', label: 'Earliest (usually the original)' },
		{ value: 'latest', label: 'Latest (usually the newest remaster)' },
		{ value: 'any', label: "Doesn't matter" }
	];
	const versionOptions: { value: EditionPreferences['version']; label: string }[] = [
		{ value: 'standard', label: 'The standard album' },
		{ value: 'deluxe', label: 'Deluxe and expanded editions' },
		{ value: 'any', label: "Doesn't matter" }
	];

	let adding = $state<Record<ListKey, string>>({
		status_order: '',
		format_order: '',
		countries: ''
	});

	function move(draft: EditionPreferences, key: ListKey, index: number, by: number): void {
		const list = [...draft[key]];
		const target = index + by;
		if (target < 0 || target >= list.length) return;
		[list[index], list[target]] = [list[target], list[index]];
		draft[key] = list;
	}

	function remove(draft: EditionPreferences, key: ListKey, index: number): void {
		draft[key] = draft[key].filter((_, i) => i !== index);
	}

	function add(draft: EditionPreferences, key: ListKey): void {
		const value = adding[key].trim();
		if (!value) return;
		const normalized = key === 'countries' ? value.toUpperCase() : value.toLowerCase();
		if (!draft[key].includes(normalized)) draft[key] = [...draft[key], normalized];
		adding[key] = '';
	}

	function toggleAvoid(draft: EditionPreferences, kind: string, on: boolean): void {
		const rest = draft.avoid_types.filter((entry) => entry !== kind);
		draft.avoid_types = on ? [...rest, kind] : rest;
	}
</script>

<div class="space-y-5">
	<SettingsPaneHeader
		title="Edition preferences"
		description="Most albums come in several editions: the original CD, a remaster, a deluxe set, a vinyl pressing. DroppedNeedle picks the edition that fits your files best. When two editions fit equally well, or when you request an album you don't have yet, it uses these preferences. An edition you pick yourself always wins."
	/>
	<Card {@attach settingsBlock('edition-choice')}>
		<div class="flex flex-col gap-4">
			<QueryBoundary query={section} what="the edition preferences">
				{#snippet children(draft)}
					<div class="grid gap-4 lg:grid-cols-3">
						{#each lists as list (list.key)}
							{@const refusal = section.fieldError(list.key, list.title)}
							<Card as="section" variant="bordered" padding="md">
								<h3 class="font-semibold">{list.title}</h3>
								<p class="grow-0 text-xs text-muted">{list.hint}</p>
								<ol class="mt-3 space-y-1">
									{#each draft[list.key] as entry, index (entry)}
										{@const displayLabel = formatEntryLabel(list.key, entry)}
										<li class="flex items-center gap-2 rounded-lg bg-base-200/60 px-2 py-1 text-sm">
											<span class="w-5 text-xs text-muted">{index + 1}.</span>
											<span class="min-w-0 flex-1 truncate">{displayLabel}</span>
											<IconButton
												size="xs"
												shape="square"
												icon={ArrowUp}
												label={`Move ${displayLabel} up`}
												disabled={index === 0}
												onclick={() => move(draft, list.key, index, -1)}
											/>
											<IconButton
												size="xs"
												shape="square"
												icon={ArrowDown}
												label={`Move ${displayLabel} down`}
												disabled={index === draft[list.key].length - 1}
												onclick={() => move(draft, list.key, index, 1)}
											/>
											<IconButton
												size="xs"
												shape="square"
												icon={X}
												label={`Remove ${displayLabel}`}
												onclick={() => remove(draft, list.key, index)}
											/>
										</li>
									{:else}
										<li class="text-xs text-muted">
											{list.key === 'countries'
												? 'Using store region, then worldwide.'
												: 'No preference.'}
										</li>
									{/each}
								</ol>
								<form
									class="join mt-3 w-full"
									onsubmit={(event) => {
										event.preventDefault();
										add(draft, list.key);
									}}
								>
									<Input
										size="sm"
										class="join-item w-full"
										placeholder={list.placeholder}
										label={`Add to ${list.title}`}
										bind:value={adding[list.key]}
									/>
									<IconButton
										type="submit"
										variant="neutral"
										size="sm"
										shape="square"
										class="join-item"
										icon={Plus}
										label="Add"
									/>
								</form>
								{#if refusal}
									<p class="mt-2 text-sm text-error" role="alert">{refusal}</p>
								{/if}
							</Card>
						{/each}
					</div>

					<div class="grid gap-4 md:grid-cols-2">
						<SelectField
							label="Release date"
							options={dateOptions}
							bind:value={draft.date}
							error={section.fieldError('date', 'Release date')}
						/>
						<SelectField
							label="Standard or deluxe"
							options={versionOptions}
							bind:value={draft.version}
							error={section.fieldError('version', 'Standard or deluxe')}
						/>
					</div>

					<fieldset>
						<legend class="text-sm font-medium">Avoid unless nothing else fits</legend>
						<div class="mt-2 flex flex-wrap gap-3">
							{#each avoidable as item (item.value)}
								<label class="label cursor-pointer gap-2">
									<input
										type="checkbox"
										class="checkbox checkbox-sm"
										checked={draft.avoid_types.includes(item.value)}
										onchange={(event) =>
											toggleAvoid(draft, item.value, event.currentTarget.checked)}
									/>
									<span>{item.label}</span>
								</label>
							{/each}
						</div>
						{#if section.fieldError('avoid_types', 'Avoid unless nothing else fits')}
							<p class="mt-2 text-sm text-error" role="alert">
								{section.fieldError('avoid_types', 'Avoid unless nothing else fits')}
							</p>
						{/if}
					</fieldset>

					<p class="text-xs text-muted">
						Best-guess file organization is configured in
						<a class="link link-primary" href={withBasePath('/library/management?tab=rules')}>
							Library Management &gt; Rules
						</a>.
					</p>

					<SaveBar {...section.bar} />
				{/snippet}
			</QueryBoundary>
		</div>
	</Card>
</div>
