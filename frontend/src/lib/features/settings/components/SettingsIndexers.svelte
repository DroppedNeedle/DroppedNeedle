<!--
	Where Usenet searches go: the Usenet search row on Settings > Sources.
	The choice between your own Newznab indexers and one Prowlarr connection,
	and the indexer list, are one form that waits for Save like every other
	edit on the page: adding, removing, switching off and reordering
	indexers included. A Save sends only what changed: deletes first, then
	new and edited indexers, then the order. Prowlarr's connection is its own
	form. Test acts at once and saves nothing.
-->
<script lang="ts">
	import {
		ChevronDown,
		ChevronUp,
		CircleCheck,
		CircleX,
		GripVertical,
		Pencil,
		Plus,
		Search,
		Trash2
	} from 'lucide-svelte';
	import ProwlarrIcon from '$lib/media/icons/ProwlarrIcon.svelte';

	import { ApiError } from '$lib/api/errors';
	import {
		createDeleteIndexerMutation,
		createReorderIndexersMutation,
		createSaveIndexerMutation,
		createSaveSearchBackendMutation,
		createTestIndexerMutation,
		getIndexersQuery,
		getSearchBackendQuery,
		type IndexerSettings,
		type IndexerTestResult,
		type UsenetSearchBackendName
	} from '$lib/features/downloads/queries/IndexerQueries.svelte';
	import { getPluginSourcesQuery } from '$lib/features/settings/queries/plugins/PluginSourceQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection, same } from '$lib/ui/settingsSection.svelte';
	import { createUuid } from '$lib/utils/uuid';

	import PluginHealthBadge from './PluginHealthBadge.svelte';
	import SettingsProwlarr from './SettingsProwlarr.svelte';

	// The common audio categories; 3000 (Audio) expands to all subcats on most indexers.
	const AUDIO_CATEGORIES = [
		{ id: 3000, label: 'Audio' },
		{ id: 3010, label: 'MP3' },
		{ id: 3040, label: 'Lossless' }
	];

	/** An indexer in the form; `key` follows it while a new one has no id yet. */
	type IndexerDraft = IndexerSettings & { key: string };

	interface SearchForm {
		backend: UsenetSearchBackendName;
		indexers: IndexerDraft[];
	}

	// A Prowlarr address the setup guide found: its form opens with it filled in.
	let { prowlarrSuggested }: { prowlarrSuggested?: string } = $props();

	const indexersQuery = getIndexersQuery();
	const backendQuery = getSearchBackendQuery();
	const pluginSourcesQuery = getPluginSourcesQuery();
	const saveIndexer = createSaveIndexerMutation();
	const removeIndexer = createDeleteIndexerMutation();
	const reorder = createReorderIndexersMutation();
	const test = createTestIndexerMutation();
	const saveBackend = createSaveSearchBackendMutation();

	const toForm = (backend: UsenetSearchBackendName, list: IndexerSettings[]): SearchForm => ({
		backend,
		indexers: list.map((indexer) => ({ ...indexer, key: indexer.id }))
	});
	const plain = ({ key: _key, ...indexer }: IndexerDraft): IndexerSettings => indexer;

	async function store(form: SearchForm): Promise<SearchForm> {
		const before = section.saved;
		if (form.backend !== before?.backend) await saveBackend.mutateAsync(form.backend);
		const kept = new Set(form.indexers.map((entry) => entry.id).filter(Boolean));
		for (const old of before?.indexers ?? []) {
			if (!kept.has(old.id)) await removeIndexer.mutateAsync(old.id);
		}
		const ids: string[] = [];
		for (const [index, entry] of form.indexers.entries()) {
			const was = before?.indexers.find((old) => old.id === entry.id);
			if (!entry.id) {
				const { id } = await saveIndexer.mutateAsync({ ...plain(entry), priority: index + 1 });
				// A later step may fail: the next Save then updates this one, not adds it twice.
				const live = section.draft?.indexers.find((other) => other.key === entry.key);
				if (live) live.id = id;
				ids.push(id);
				continue;
			}
			if (!was || !same(plain(was), plain(entry))) await saveIndexer.mutateAsync(plain(entry));
			ids.push(entry.id);
		}
		const order = (before?.indexers ?? []).map((old) => old.id).filter((id) => kept.has(id));
		if (ids.some((id, index) => id !== order[index])) await reorder.mutateAsync(ids);
		const [backend, list] = await Promise.all([backendQuery.refetch(), indexersQuery.refetch()]);
		return toForm(backend.data?.backend ?? form.backend, list.data ?? []);
	}

	const section = createSettingsSection<SearchForm>(
		{
			get data() {
				const backend = backendQuery.data?.backend;
				const list = indexersQuery.data;
				return backend && list ? toForm(backend, list) : undefined;
			},
			get isPending() {
				return backendQuery.isPending || indexersQuery.isPending;
			},
			get isError() {
				return backendQuery.isError || indexersQuery.isError;
			},
			get error() {
				return backendQuery.error ?? indexersQuery.error;
			},
			refetch: () => Promise.all([backendQuery.refetch(), indexersQuery.refetch()])
		},
		{
			mutateAsync: store,
			get isPending() {
				return (
					saveBackend.isPending ||
					saveIndexer.isPending ||
					removeIndexer.isPending ||
					reorder.isPending
				);
			}
		},
		{
			blocked: (form) =>
				form.indexers.some((entry) => !entry.url.trim())
					? { field: 'indexers', reason: 'Add a URL to every indexer.' }
					: null
		}
	);

	const pluginIndexers = $derived(
		(pluginSourcesQuery.data?.sources ?? []).filter((source) => source.has_indexer)
	);
	let editing = $state<string | null>(null);
	let testResults = $state<Record<string, IndexerTestResult>>({});
	let dragKey = $state<string | null>(null);

	function add(form: SearchForm): void {
		const key = createUuid();
		form.indexers.push({
			key,
			id: '',
			name: '',
			url: '',
			api_key: '',
			categories: [3000, 3010, 3040],
			enabled: true,
			priority: form.indexers.length + 1
		});
		editing = key;
	}

	function remove(form: SearchForm, key: string): void {
		form.indexers = form.indexers.filter((entry) => entry.key !== key);
		if (editing === key) editing = null;
	}

	function move(form: SearchForm, index: number, delta: number): void {
		const target = index + delta;
		if (target < 0 || target >= form.indexers.length) return;
		const list = form.indexers;
		[list[index], list[target]] = [list[target], list[index]];
	}

	function onDrop(form: SearchForm, targetIndex: number): void {
		const from = form.indexers.findIndex((entry) => entry.key === dragKey);
		dragKey = null;
		if (from === -1 || from === targetIndex) return;
		form.indexers.splice(targetIndex, 0, form.indexers.splice(from, 1)[0]);
	}

	function toggleCategory(entry: IndexerDraft, id: number): void {
		entry.categories = entry.categories.includes(id)
			? entry.categories.filter((c) => c !== id)
			: [...entry.categories, id].sort((a, b) => a - b);
	}

	async function runTest(entry: IndexerDraft): Promise<void> {
		try {
			testResults[entry.key] = await test.mutateAsync(plain(entry));
		} catch (error) {
			const message =
				error instanceof ApiError && error.status >= 400 && error.status < 500 && error.message
					? error.message
					: "Couldn't reach the indexer";
			testResults[entry.key] = {
				valid: false,
				message,
				supports_audio_search: false,
				category_count: 0
			};
		}
	}

	function host(url: string): string {
		try {
			return new URL(url).host;
		} catch {
			return url;
		}
	}
</script>

<QueryBoundary query={section} what="the Usenet search settings">
	{#snippet children(form)}
		<RadioCards
			label="Search via"
			class="sm:grid-cols-2"
			bind:value={form.backend}
			options={[
				{
					value: 'indexers',
					label: 'Your own indexers',
					description: 'Newznab indexers, searched in your order.',
					icon: Search
				},
				{
					value: 'prowlarr',
					label: 'Prowlarr',
					description: 'One connection that searches all of its indexers.',
					icon: ProwlarrIcon
				}
			]}
		/>
		{#if section.fieldError('backend')}
			<p class="text-sm text-error" role="alert">{section.fieldError('backend')}</p>
		{/if}

		{#if form.backend === 'indexers'}
			{#if form.indexers.length === 0}
				<p class="text-sm text-muted">
					No indexers yet. Add one with its URL and your API key; none come built in.
				</p>
			{:else}
				<ul class="flex flex-col gap-2">
					{#each form.indexers as entry, index (entry.key)}
						{@const open = editing === entry.key}
						{@const name = entry.name || host(entry.url) || 'New indexer'}
						{@const result = testResults[entry.key]}
						<li
							class="rounded-box border border-line bg-base-100"
							ondragover={(e) => e.preventDefault()}
							ondrop={() => onDrop(form, index)}
						>
							<div class="flex items-center gap-2 p-2.5 sm:gap-3">
								<button
									type="button"
									class="cursor-grab text-muted hover:text-base-content"
									aria-label="Reorder {name}"
									draggable="true"
									ondragstart={() => (dragKey = entry.key)}
									ondragend={() => (dragKey = null)}
									onkeydown={(e) => {
										if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
											e.preventDefault();
											move(form, index, e.key === 'ArrowUp' ? -1 : 1);
										}
									}}
								>
									<GripVertical class="size-4" aria-hidden="true" />
								</button>
								<span class="badge badge-ghost badge-sm tabular-nums">{index + 1}</span>
								<span class="min-w-0 flex-1">
									<span class="block truncate font-medium">{name}</span>
									{#if entry.url}
										<span class="block truncate font-mono text-xs text-muted">
											{host(entry.url)}
										</span>
									{/if}
								</span>
								<ToggleRow bare label="Use {name}" bind:checked={entry.enabled} />
								<div class="flex items-center gap-1">
									<IconButton
										label="Move {name} up"
										icon={ChevronUp}
										size="xs"
										shape="square"
										disabled={index === 0}
										onclick={() => move(form, index, -1)}
									/>
									<IconButton
										label="Move {name} down"
										icon={ChevronDown}
										size="xs"
										shape="square"
										disabled={index === form.indexers.length - 1}
										onclick={() => move(form, index, 1)}
									/>
									<IconButton
										label="Edit {name}"
										icon={Pencil}
										size="xs"
										shape="square"
										active={open}
										aria-expanded={open}
										onclick={() => (editing = open ? null : entry.key)}
									/>
								</div>
							</div>
							{#if open}
								<div class="flex flex-col gap-3 border-t border-line p-4">
									<TextField label="Name" placeholder="My indexer" bind:value={entry.name} />
									<TextField
										label="URL"
										mono
										placeholder="https://indexer.example/api"
										bind:value={entry.url}
									/>
									<SecretField
										label="API key"
										mask={entry.id ? SECRET_MASK : undefined}
										placeholder="Your indexer API key"
										bind:value={entry.api_key}
									/>
									<fieldset>
										<legend class="mb-2 text-sm font-semibold">Audio categories</legend>
										<div class="flex flex-wrap gap-2">
											{#each AUDIO_CATEGORIES as category (category.id)}
												<label
													class="flex min-h-11 cursor-pointer items-center gap-2 rounded-field border border-line px-3"
												>
													<input
														type="checkbox"
														class="checkbox checkbox-sm"
														checked={entry.categories.includes(category.id)}
														onchange={() => toggleCategory(entry, category.id)}
													/>
													<span class="text-sm">{category.label}</span>
												</label>
											{/each}
										</div>
									</fieldset>
									<div class="flex flex-wrap items-center gap-3">
										<Button
											size="sm"
											loading={test.isPending}
											disabled={!entry.url.trim()}
											onclick={() => runTest(entry)}
										>
											Test
										</Button>
										{#if result}
											<span
												class="flex min-w-0 items-center gap-1.5 text-sm"
												class:text-success={result.valid}
												class:text-error={!result.valid}
												role="status"
											>
												{#if result.valid}
													<CircleCheck class="size-4 shrink-0" aria-hidden="true" />
												{:else}
													<CircleX class="size-4 shrink-0" aria-hidden="true" />
												{/if}
												{result.message}
												{#if result.valid}
													· {result.supports_audio_search ? 'music search' : 'text search'}
												{/if}
											</span>
										{/if}
										{#if result?.suggested_url}
											<Button
												variant="outline"
												size="sm"
												onclick={() => {
													entry.url = result.suggested_url!;
													void runTest(entry);
												}}
											>
												Use <span class="font-mono">{result.suggested_url}</span>
											</Button>
										{/if}
										<div class="flex-1"></div>
										<Button
											variant="danger-ghost"
											size="sm"
											icon={Trash2}
											onclick={() => remove(form, entry.key)}
										>
											Remove
										</Button>
									</div>
								</div>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
			<div>
				<Button size="sm" icon={Plus} onclick={() => add(form)}>Add indexer</Button>
			</div>
			{#if pluginIndexers.length > 0}
				<div class="flex flex-col gap-2 rounded-field border border-line p-3">
					<p class="dn-set-kicker">Plugin indexers</p>
					<p class="text-xs text-muted">Set up under Plugins. Searched with the rest.</p>
					<ul class="flex flex-col gap-1.5">
						{#each pluginIndexers as source (source.key)}
							<li class="flex flex-wrap items-center gap-1.5 text-sm">
								<span class="font-medium">{source.display_name || source.key}</span>
								<span class="badge badge-ghost badge-sm">
									for {source.target_source || source.key}
								</span>
								{#if !source.configured && source.health !== 'unknown'}
									<span class="badge badge-ghost badge-sm">Not set up</span>
								{/if}
								<PluginHealthBadge health={source.health} />
								{#if source.health_message}
									<span class="basis-full text-xs text-muted">{source.health_message}</span>
								{/if}
							</li>
						{/each}
					</ul>
				</div>
			{/if}
		{/if}
		<SaveBar {...section.bar} />

		{#if form.backend === 'prowlarr'}
			<SettingsProwlarr suggested={prowlarrSuggested} />
		{/if}
	{/snippet}
</QueryBoundary>
