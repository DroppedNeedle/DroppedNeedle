<!--
	Customize sheet > Tag rules > Genres card: sources, behavior, limits,
	canonicalization/rollup/casing controls, allowlist/denylist/preferred casing
	textareas, genre alias rows, and guarded link to the Genres workspace.
-->
<script lang="ts">
	import { Plus, Trash2 } from 'lucide-svelte';

	import type { GenreManagementSettings } from '$lib/features/library-management/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { lines, toggled } from './managementProfileLists';

	type GenreAliasRow = GenreManagementSettings['aliases'][number];
	type GenreSource = GenreManagementSettings['sources'][number];

	interface Props {
		genres: GenreManagementSettings;
		aliasRowKey: (alias: object) => number;
		getAliasTargetDraft: (alias: GenreAliasRow) => string;
		setAliasTargetDraft: (alias: GenreAliasRow, raw: string) => void;
		commitAliasTargetDraft: (alias: GenreAliasRow) => void;
		onRemoveAliasTargetDraft: (alias: GenreAliasRow) => void;
		onOpenGenresWorkspace: (event: MouseEvent) => void;
	}

	let {
		genres = $bindable(),
		aliasRowKey,
		getAliasTargetDraft,
		setAliasTargetDraft,
		commitAliasTargetDraft,
		onRemoveAliasTargetDraft,
		onOpenGenresWorkspace
	}: Props = $props();

	const genreSources: Array<{ value: GenreSource; label: string }> = [
		{ value: 'musicbrainz', label: 'MusicBrainz' },
		{ value: 'listenbrainz', label: 'ListenBrainz' },
		{ value: 'existing_local', label: 'Existing local tags' }
	];
</script>

<Card as="section" variant="bordered" padding="md">
	<div class="flex flex-wrap items-center justify-between gap-2">
		<h3 class="text-sm font-semibold">Genres</h3>
		<a
			href={withBasePath('/library/management?tab=genres')}
			onclick={onOpenGenresWorkspace}
			class="text-xs font-medium text-muted underline-offset-2 transition-colors hover:text-title hover:underline"
		>
			Open Genres workspace
		</a>
	</div>
	<div class="mt-3 grid gap-3 sm:grid-cols-2">
		<div class="grid gap-2 sm:col-span-2 sm:grid-cols-3">
			{#each genreSources as source (source.value)}
				<div class="rounded-field border border-line px-3 py-2">
					<ToggleRow
						label={source.label}
						bind:checked={
							() => genres.sources.includes(source.value),
							(on) => {
								genres.sources = toggled(genres.sources, source.value, on);
							}
						}
					/>
				</div>
			{/each}
		</div>
		<SelectField
			label="Genre behavior"
			options={[
				{ value: 'fill_missing', label: 'Fill missing' },
				{ value: 'merge', label: 'Merge' },
				{ value: 'replace', label: 'Replace' }
			]}
			bind:value={genres.mode}
		/>
		<NumberField label="Maximum genres" min={1} max={50} bind:value={genres.maximum_count} />
		<NumberField
			label="MusicBrainz minimum votes"
			min={0}
			bind:value={genres.musicbrainz_minimum_count}
		/>
		<NumberField
			label="ListenBrainz minimum votes"
			min={0}
			bind:value={genres.listenbrainz_minimum_count}
		/>
		<ToggleRow
			label="Curated ListenBrainz tags only"
			bind:checked={genres.listenbrainz_curated_only}
		/>
		<ToggleRow label="Canonicalize genre names" bind:checked={genres.canonicalize} />
		<ToggleRow
			label="Collapse subgenres into broad parents"
			bind:checked={
				() => Boolean(genres.collapse_subgenres),
				(on) => {
					genres.collapse_subgenres = on;
				}
			}
		/>
		<SelectField
			label="Genre casing"
			options={[
				{ value: 'vocabulary', label: 'MusicBrainz' },
				{ value: 'title_case', label: 'Title Case' },
				{ value: 'preserve_input', label: 'As typed' }
			]}
			bind:value={
				() => genres.casing ?? 'vocabulary',
				(next) => {
					genres.casing = next;
				}
			}
		/>
		<div class="sm:col-span-2">
			<ToggleRow
				label="Primary genre only on constrained formats"
				bind:checked={genres.write_primary_only_for_constrained_formats}
			/>
		</div>
		<TextAreaField
			label="Genre allowlist (one per line)"
			rows={3}
			value={genres.allowlist.join('\n')}
			oninput={(text) => {
				genres.allowlist = lines(text);
			}}
		/>
		<TextAreaField
			label="Genre denylist (one per line)"
			rows={3}
			value={genres.denylist.join('\n')}
			oninput={(text) => {
				genres.denylist = lines(text);
			}}
		/>
		<div class="sm:col-span-2">
			<TextAreaField
				label="Preferred genre casing (one per line)"
				rows={2}
				value={genres.preferred_casing.join('\n')}
				oninput={(text) => {
					genres.preferred_casing = lines(text);
				}}
			/>
		</div>
		<div class="space-y-2 sm:col-span-2">
			<div class="flex items-center justify-between">
				<strong class="text-xs font-semibold text-title">Genre aliases</strong>
				<Button
					variant="ghost"
					size="xs"
					icon={Plus}
					onclick={() => {
						genres.aliases = [...genres.aliases, { source: '', target: '', targets: [] }];
					}}
				>
					Add alias
				</Button>
			</div>
			{#each genres.aliases as alias, index (aliasRowKey(alias))}
				<div class="grid grid-cols-[1fr_auto_1fr_auto] items-center gap-2">
					<Input size="sm" label={`Genre alias source ${index + 1}`} bind:value={alias.source} />
					<span class="text-xs text-muted" aria-hidden="true">-&gt;</span>
					<Input
						size="sm"
						label={`Genre alias target ${index + 1}`}
						placeholder="Target, or comma-separated targets"
						onblur={() => commitAliasTargetDraft(alias)}
						bind:value={
							() => getAliasTargetDraft(alias), (next) => setAliasTargetDraft(alias, next)
						}
					/>
					<IconButton
						variant="danger-ghost"
						size="xs"
						shape="square"
						icon={Trash2}
						label={`Remove genre alias ${index + 1}`}
						onclick={() => {
							onRemoveAliasTargetDraft(alias);
							genres.aliases = genres.aliases.filter((_, valueIndex) => valueIndex !== index);
						}}
					/>
				</div>
			{/each}
		</div>
	</div>
</Card>
