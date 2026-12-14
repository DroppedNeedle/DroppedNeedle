<script lang="ts">
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createSaveEventsSettingsMutation,
		createTestEventsSourceMutation,
		getEventsSettingsQuery,
		type EventSource,
		type EventsSettings
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { ChevronDown, ChevronUp, ExternalLink } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Field from '$lib/ui/Field.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const section = createSettingsSection(
		getEventsSettingsQuery(),
		createSaveEventsSettingsMutation()
	);

	const testSource = createTestEventsSourceMutation();

	type SourceMeta = {
		label: string;
		blurb: string;
		enabled: 'ticketmaster_enabled' | 'jambase_enabled' | 'skiddle_enabled';
		key: 'ticketmaster_api_key' | 'jambase_api_key' | 'skiddle_api_key';
		keyLabel: string;
		placeholder: string;
		signup: string;
	};

	const SOURCES: Record<EventSource, SourceMeta> = {
		ticketmaster: {
			label: 'Ticketmaster',
			blurb: 'Worldwide coverage (USA + most of Europe). Free key, 5,000 calls/day.',
			enabled: 'ticketmaster_enabled',
			key: 'ticketmaster_api_key',
			keyLabel: 'Consumer key',
			placeholder: 'Consumer Key from developer.ticketmaster.com',
			signup: 'https://developer.ticketmaster.com/'
		},
		jambase: {
			label: 'JamBase',
			blurb:
				'Worldwide, matched by MusicBrainz ID. Free personal key with 1,000 calls a month, so each artist is checked about once a month.',
			enabled: 'jambase_enabled',
			key: 'jambase_api_key',
			keyLabel: 'API key',
			placeholder: 'API key from data.jambase.com',
			signup: 'https://data.jambase.com/'
		},
		skiddle: {
			label: 'Skiddle',
			blurb: 'Covers the UK & Ireland: small venues, club nights, festivals.',
			enabled: 'skiddle_enabled',
			key: 'skiddle_api_key',
			keyLabel: 'API key',
			placeholder: 'API key from skiddle.com/api',
			signup: 'https://www.skiddle.com/api/join.php'
		}
	};

	// Each source has its own test, beside its key.
	type TestState = { testing: boolean; message: string; valid: boolean };
	const tests = $state<Record<EventSource, TestState>>({
		ticketmaster: { testing: false, message: '', valid: false },
		jambase: { testing: false, message: '', valid: false },
		skiddle: { testing: false, message: '', valid: false }
	});

	async function runTest(source: EventSource, draft: EventsSettings) {
		const state = tests[source];
		state.testing = true;
		state.message = '';
		try {
			const result = await testSource.mutateAsync({ source, body: $state.snapshot(draft) });
			state.valid = result.valid;
			state.message = result.message;
		} catch {
			state.valid = false;
			state.message = "The test couldn't run. Check your connection and try again.";
		} finally {
			state.testing = false;
		}
	}

	function move(draft: EventsSettings, index: number, delta: number) {
		const target = index + delta;
		const order = [...draft.source_order];
		if (target < 0 || target >= order.length) return;
		[order[index], order[target]] = [order[target], order[index]];
		draft.source_order = order;
	}
</script>

<div class="space-y-5">
	<SettingsPaneHeader
		title="Live Events"
		description="Concert listings for followed artists, shown on the Following page."
	/>
	<Card variant="bordered">
		<QueryBoundary query={section} what="the live events settings">
			{#snippet children(draft)}
				<div class="mt-2 flex flex-col gap-4">
					<ToggleRow label="Enable live events" bind:checked={draft.enabled} />

					<Card variant="bordered" padding="md">
						<fieldset>
							<legend class="mb-1 text-xs font-semibold uppercase tracking-wider text-muted">
								Search for concerts by
							</legend>
							<label class="flex cursor-pointer items-center gap-3 py-1">
								<input
									type="radio"
									name="events-sweep-scope"
									class="radio radio-sm"
									checked={draft.sweep_scope === 'followed'}
									onchange={() => (draft.sweep_scope = 'followed')}
								/>
								<span class="text-sm">
									Followed artists only
									<span class="block text-xs text-muted">
										Checks the artists people follow. Light on API usage.
									</span>
								</span>
							</label>
							<label class="flex cursor-pointer items-center gap-3 py-1">
								<input
									type="radio"
									name="events-sweep-scope"
									class="radio radio-sm"
									checked={draft.sweep_scope === 'library'}
									onchange={() => (draft.sweep_scope = 'library')}
								/>
								<span class="text-sm">
									Every artist in the library
									<span class="block text-xs text-muted">
										Also checks the whole library and shows those gigs to everyone. Very large
										libraries are spread across several days to respect API limits.
									</span>
								</span>
							</label>
						</fieldset>
					</Card>

					<div class="space-y-2">
						<p class="text-sm text-muted">
							When two sources list the same gig, the listing matched to the artist's MusicBrainz ID
							is shown, then the one from the source higher in this list.
						</p>
						{#each draft.source_order as source, index (source)}
							{@const meta = SOURCES[source]}
							{@const test = tests[source]}
							<Card variant="bordered" padding="md">
								<div class="space-y-3">
									<div class="flex items-center justify-between gap-3">
										<div>
											<p class="font-medium">{meta.label}</p>
											<p class="text-xs text-muted">{meta.blurb}</p>
										</div>
										<div class="flex shrink-0 items-center gap-1">
											<IconButton
												label={`Move ${meta.label} up`}
												icon={ChevronUp}
												size="xs"
												shape="square"
												disabled={index === 0}
												onclick={() => move(draft, index, -1)}
											/>
											<IconButton
												label={`Move ${meta.label} down`}
												icon={ChevronDown}
												size="xs"
												shape="square"
												disabled={index === draft.source_order.length - 1}
												onclick={() => move(draft, index, 1)}
											/>
											<input
												type="checkbox"
												class="toggle toggle-sm toggle-primary ml-2"
												bind:checked={draft[meta.enabled]}
												aria-label={`Enable ${meta.label}`}
											/>
										</div>
									</div>
									<SecretField
										label={meta.keyLabel}
										mask={SECRET_MASK}
										placeholder={meta.placeholder}
										bind:value={draft[meta.key]}
										error={section.fieldError(meta.key, meta.keyLabel)}
									/>
									<div class="flex flex-wrap items-center gap-3">
										<Button
											variant="outline"
											size="sm"
											pill
											loading={test.testing}
											onclick={() => runTest(source, draft)}
										>
											Test
										</Button>
										{#if test.message}
											<p
												class="text-sm"
												class:text-success={test.valid}
												class:text-error={!test.valid}
											>
												{test.message}
											</p>
										{/if}
									</div>
									<a
										href={meta.signup}
										target="_blank"
										rel="noopener noreferrer"
										class="flex w-fit items-center gap-1 text-xs text-muted transition-colors hover:text-primary"
									>
										<ExternalLink class="h-3 w-3" aria-hidden="true" /> Get a free {meta.label} key
									</a>
								</div>
							</Card>
						{/each}
					</div>

					<Field
						label="Check for new events daily at"
						error={section.fieldError('poll_time', 'Check for new events daily at')}
					>
						{#snippet children(control)}
							<div class="flex items-center gap-2">
								<Input
									{...control}
									label="Check for new events daily at"
									type="time"
									class="w-32"
									bind:value={draft.poll_time}
								/>
								<span class="text-sm text-muted">UTC</span>
							</div>
						{/snippet}
					</Field>

					<SaveBar {...section.bar} />
				</div>
			{/snippet}
		</QueryBoundary>
	</Card>
</div>
