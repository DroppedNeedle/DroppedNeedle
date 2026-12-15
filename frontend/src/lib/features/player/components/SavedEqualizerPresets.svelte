<script lang="ts">
	import { createUuid } from '$lib/utils/uuid';
	import { createQuery } from '@tanstack/svelte-query';
	import {
		getEqualizerGenresQuery,
		resolveEqualizer,
		resolveEqualizerKey,
		assignPreset,
		targetKey,
		genreKey,
		useEqualizerPresets,
		type EqualizerTarget,
		type Preset
	} from '../queries/equalizer.svelte';
	import { playerStore } from '../state/player.svelte';
	import { eqStore } from '../state/eq.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';

	let { locked }: { locked: boolean } = $props();
	const priorityHelp = $props.id();
	const { query, save } = useEqualizerPresets();
	const presets = $derived(query.data?.presets ?? []);
	let name = $state('');
	let selected = $state('');
	let pending = $state(false);
	let error = $state('');

	type Target = EqualizerTarget;
	let assigning = $state(false);
	let choice = $state('default');
	let genreSearch = $state('');
	let genreName = $state('');
	let genrePriority = $state<number>();
	const now = $derived(playerStore.nowPlaying);
	const localId = $derived(now?.sourceType === 'local' ? now.trackSourceId : undefined);
	const playlistId = $derived(now?.playedFrom?.kind === 'playlist' ? now.playedFrom.id : undefined);
	const info = createQuery(() => ({
		queryKey: [...resolveEqualizerKey(authStore.user?.id), playlistId, localId ? [localId] : []],
		enabled: Boolean(authStore.user?.id && assigning && localId),
		queryFn: ({ signal }) => resolveEqualizer(localId ? [localId] : [], playlistId, signal)
	}));
	const genres = getEqualizerGenresQuery(() => assigning && choice === 'genre');
	const shownGenres = $derived(
		(genres.data ?? []).filter(
			({ name }) => genreKey(name).includes(genreKey(genreSearch)) || name === genreName
		)
	);
	const choices = $derived.by(() => {
		const track = info.data?.[0];
		const list: { label: string; target: Target }[] = [
			{ label: 'Account default', target: { scope: 'default' } }
		];
		if (track) {
			list.push(
				{ label: 'Current song', target: { scope: 'track', value: track.track_id } },
				{ label: 'Current album', target: { scope: 'album', value: track.album_id } }
			);
			if (playlistId)
				list.push({ label: 'Current playlist', target: { scope: 'playlist', value: playlistId } });
		}
		return list;
	});
	const presetOptions = $derived([
		{ value: '', label: 'Saved presets' },
		...presets.map(({ id, name }) => ({ value: id, label: name }))
	]);
	const assignmentOptions = $derived([
		...choices.map(({ target, label }) => ({ value: target.scope, label })),
		{ value: 'genre', label: 'Library genre' }
	]);
	const genreOptions = $derived([
		{ value: '', label: 'Choose a genre' },
		...shownGenres.map(({ name, track_count }) => ({
			value: name,
			label: `${name} · ${track_count} ${track_count === 1 ? 'track' : 'tracks'}`
		}))
	]);
	const scopeLabels = { track: 'Song', album: 'Album', playlist: 'Playlist' };
	const chosen = $derived.by<Target | undefined>(() => {
		if (choice !== 'genre') return choices.find(({ target }) => target.scope === choice)?.target;
		if (!genreName) return;
		if (genrePriority === undefined) return { scope: 'genre', value: genreName };
		if (Number.isInteger(genrePriority) && genrePriority >= 1 && genrePriority <= 256) {
			return { scope: 'genre', value: { name: genreName, priority: genrePriority } };
		}
	});
	const selectedPreset = $derived(presets.find((preset) => preset.id === selected));

	function assignmentLabel(target: Target): string {
		if (target.scope === 'genre')
			return typeof target.value === 'string' ? target.value : target.value.name;
		if (target.scope === 'default') return 'Account default';
		const current = choices.find((choice) => targetKey(choice.target) === targetKey(target));
		if (!current) return `${scopeLabels[target.scope]} · ${target.value.slice(0, 8)}`;
		if (target.scope === 'track') return now?.trackName ?? current.label;
		return target.scope === 'album' ? (now?.albumName ?? current.label) : current.label;
	}

	function selectGenre(name: string) {
		genreName = name;
		const target = presets
			.flatMap((preset) => preset.targets ?? [])
			.find(
				(rule) =>
					rule.scope === 'genre' && targetKey(rule) === targetKey({ scope: 'genre', value: name })
			);
		genrePriority =
			target?.scope === 'genre' && typeof target.value === 'object'
				? target.value.priority
				: undefined;
	}

	function setAssignment(target: Target, remove = false) {
		const id = selectedPreset?.id;
		if (!id) return;
		void write(assignPreset(presets, target, remove ? '' : id), id);
	}

	async function write(curves: Preset[], id: string, addedName?: string) {
		const user = authStore.user?.id;
		pending = true;
		error = '';
		try {
			await save(curves);
			if (authStore.user?.id === user) {
				selected = id;
				if (name === addedName) name = '';
			}
		} catch (cause) {
			if (authStore.user?.id === user)
				error = cause instanceof Error ? cause.message : 'Could not save equalizer presets.';
		} finally {
			pending = false;
		}
	}

	function add() {
		if (locked || pending || !name.trim() || presets.length >= 32) return;
		const id = createUuid();
		void write([...presets, { id, name: name.trim(), gains_db: [...eqStore.gains] }], id, name);
	}
</script>

{#if authStore.user && query.isError}
	<Button size="sm" onclick={() => void query.refetch()}>Retry saved presets</Button>
{:else if authStore.user && query.data}
	<div class="space-y-2">
		{#if presets.length}
			<div class="flex flex-wrap items-center gap-2">
				<SelectField
					bare
					label="Saved equalizer preset"
					size="sm"
					class="min-w-0 flex-1"
					options={presetOptions}
					bind:value={selected}
				/>
				<Button
					size="sm"
					disabled={locked || !presets.some((preset) => preset.id === selected)}
					onclick={() => {
						const curve = presets.find((preset) => preset.id === selected);
						if (curve) eqStore.applyGains(curve.gains_db);
					}}
				>
					Apply
				</Button>
				<Button
					size="sm"
					disabled={pending || !presets.some((preset) => preset.id === selected)}
					onclick={() =>
						void write(
							presets.filter((preset) => preset.id !== selected),
							''
						)}
				>
					Remove
				</Button>
			</div>
			{#if selectedPreset}
				<Button size="sm" variant="ghost" onclick={() => (assigning = !assigning)}>
					{assigning ? 'Hide assignments' : 'Adaptive assignments'}
				</Button>
				{#if assigning}
					<div class="flex flex-wrap items-center gap-2">
						<SelectField
							bare
							label="Apply preset to"
							size="sm"
							class="min-w-0 flex-1"
							options={assignmentOptions}
							bind:value={choice}
						/>
						<Button
							size="sm"
							disabled={pending || !chosen}
							onclick={() => chosen && setAssignment(chosen)}
						>
							Assign
						</Button>
					</div>
					{#if choice === 'genre'}
						<div class="grid gap-2">
							<Input label="Search library genres" type="search" bind:value={genreSearch} />
							<SelectField
								label="Genre"
								size="sm"
								options={genreOptions}
								bind:value={() => genreName, selectGenre}
							/>
							<div class="grid gap-1 text-sm">
								<span>Genre priority</span>
								<Input
									label="Genre priority"
									type="number"
									min={1}
									max={256}
									step={1}
									aria-describedby={priorityHelp}
									bind:value={
										() => genrePriority,
										(value) => (genrePriority = typeof value === 'number' ? value : undefined)
									}
								/>
								<span id={priorityHelp} class="text-xs text-muted">
									Lower numbers win when a song has several assigned genres.
								</span>
							</div>
							{#if genres.isError}
								<p class="text-xs text-error" role="alert">Couldn't load library genres.</p>
							{/if}
						</div>
					{/if}
					<ul class="space-y-1">
						{#each selectedPreset.targets ?? [] as target (targetKey(target))}
							<li class="flex items-center gap-2 text-sm">
								<span class="min-w-0 flex-1 truncate">
									{assignmentLabel(target)}
									{#if target.scope === 'genre' && typeof target.value === 'object'}
										· Priority {target.value.priority}
									{/if}
								</span>
								<Button
									size="sm"
									variant="ghost"
									disabled={pending}
									onclick={() => setAssignment(target, true)}
								>
									Remove rule
								</Button>
							</li>
						{/each}
					</ul>
				{/if}
			{/if}
		{/if}
		<form
			class="flex flex-wrap items-center gap-2"
			onsubmit={(event) => {
				event.preventDefault();
				add();
			}}
		>
			<Input
				label="New equalizer preset name"
				placeholder="Preset name"
				class="min-w-0 flex-1"
				maxlength={64}
				bind:value={name}
			/>
			<Button
				type="submit"
				size="sm"
				disabled={locked || pending || !name.trim() || presets.length >= 32}
			>
				Save current curve
			</Button>
		</form>
		{#if error}<p class="text-sm text-error" role="alert">{error}</p>{/if}
	</div>
{/if}
