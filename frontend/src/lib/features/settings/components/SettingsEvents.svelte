<!--
	Concert listings for followed artists, shown on the Following page: the
	Live events row on Settings > Services. Off hides the rest; its values
	stay in the draft. Each source tests its own key, beside it.
-->
<script lang="ts">
	import { tick } from 'svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createSaveEventsSettingsMutation,
		createTestEventsSourceMutation,
		getEventsSettingsQuery,
		type EventSource,
		type EventsSettings
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { ChevronDown, ChevronUp, CircleAlert, CircleCheck, ExternalLink } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Field from '$lib/ui/Field.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { flip } from '$lib/ui/motion';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const section = createSettingsSection(
		getEventsSettingsQuery(),
		createSaveEventsSettingsMutation()
	);

	const testSource = createTestEventsSourceMutation();

	type SourceMeta = {
		label: string;
		blurb: string;
		enabled: 'jambase_enabled' | 'ticketmaster_enabled' | 'skiddle_enabled';
		key: 'jambase_api_key' | 'ticketmaster_api_key' | 'skiddle_api_key';
		keyLabel: string;
		placeholder: string;
		signup: string;
	};

	// The draft's source_order draws the list, so this map's order does not matter.
	const SOURCES: Record<EventSource, SourceMeta> = {
		jambase: {
			label: 'JamBase',
			blurb: 'Worldwide, matched by MusicBrainz ID. Free personal key, 1,000 calls a month.',
			enabled: 'jambase_enabled',
			key: 'jambase_api_key',
			keyLabel: 'JamBase API key',
			placeholder: 'From data.jambase.com',
			signup: 'https://data.jambase.com/'
		},
		ticketmaster: {
			label: 'Ticketmaster',
			blurb: 'USA and most of Europe. Free key, but new personal apps are often declined.',
			enabled: 'ticketmaster_enabled',
			key: 'ticketmaster_api_key',
			keyLabel: 'Ticketmaster consumer key',
			placeholder: 'From developer.ticketmaster.com',
			signup: 'https://developer.ticketmaster.com/'
		},
		skiddle: {
			label: 'Skiddle',
			blurb: 'UK and Ireland: small venues, club nights and festivals.',
			enabled: 'skiddle_enabled',
			key: 'skiddle_api_key',
			keyLabel: 'Skiddle API key',
			placeholder: 'From skiddle.com/api',
			signup: 'https://www.skiddle.com/api/join.php'
		}
	};

	// Each source tests its own key, beside it. A verdict shows only while the
	// draft holds the key that was tested and the stored settings are the ones
	// it was tested over: a save turns a new key back into the mask, which is
	// not what was tested. The stored copies stay out of state so they keep
	// their identity (state would wrap them in a proxy).
	type TestState = { testing: boolean; message: string; valid: boolean; key: string };
	const idle = (): TestState => ({ testing: false, message: '', valid: false, key: '' });
	const testedOver: Partial<Record<EventSource, EventsSettings>> = {};
	const tests = $state<Record<EventSource, TestState>>({
		jambase: idle(),
		ticketmaster: idle(),
		skiddle: idle()
	});

	const listId = $props.id();
	let moved = $state('');

	async function runTest(source: EventSource, draft: EventsSettings) {
		const state = tests[source];
		state.testing = true;
		state.message = '';
		state.key = draft[SOURCES[source].key];
		testedOver[source] = section.saved;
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

	// A keyed each may move the focused card's node, which drops focus, and the
	// pressed button turns disabled at either end. Put focus back on the moved
	// card: same direction, or the other button once it reached an end.
	async function move(draft: EventsSettings, source: EventSource, delta: -1 | 1) {
		const order = [...draft.source_order];
		const from = order.indexOf(source);
		const to = from + delta;
		if (from < 0 || to < 0 || to >= order.length) return;
		[order[from], order[to]] = [order[to], order[from]];
		draft.source_order = order;
		moved = `${SOURCES[source].label} is now ${to + 1} of ${order.length}.`;
		await tick();
		const atEnd = delta < 0 ? to === 0 : to === order.length - 1;
		const same = delta < 0 ? 'up' : 'down';
		const other = delta < 0 ? 'down' : 'up';
		document.getElementById(`${listId}-${source}-${atEnd ? other : same}`)?.focus();
	}
</script>

<QueryBoundary query={section} what="the live events settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<ToggleRow label="Show live events" bind:checked={draft.enabled} />
			{#if draft.enabled}
				<RadioCards
					label="Search for concerts by"
					class="sm:grid-cols-2"
					bind:value={draft.sweep_scope}
					options={[
						{
							value: 'followed',
							label: 'Followed artists',
							description: 'Light on calls to the sources.'
						},
						{
							value: 'library',
							label: 'Every artist in the library',
							description: 'Shown to everyone. A big library is spread over several days.'
						}
					]}
				/>

				<div class="space-y-3">
					<p id="{listId}-intro" class="text-sm text-muted">
						When two sources list the same gig, the one matched by MusicBrainz ID wins, then the
						higher one. Off hides a source's gigs at once.
					</p>
					<ol class="space-y-3" aria-label="Event sources" aria-describedby="{listId}-intro">
						{#each draft.source_order as source, index (source)}
							{@const meta = SOURCES[source]}
							{@const test = tests[source]}
							{@const verdict =
								test.message && test.key === draft[meta.key] && testedOver[source] === section.saved
									? test
									: null}
							<li animate:flip={{ duration: 180 }}>
								<Card variant="bordered" padding="md">
									<div class="space-y-3">
										<div class="space-y-1">
											<div class="flex flex-wrap items-center gap-x-3 gap-y-2">
												<h4 class="min-w-0 flex-1 text-base font-semibold text-base-content">
													<span class="font-mono tabular-nums text-muted" aria-hidden="true">
														{index + 1}.
													</span>
													{meta.label}
												</h4>
												<div class="flex items-center gap-3 max-sm:w-full max-sm:justify-between">
													<div class="flex items-center gap-1">
														<IconButton
															id="{listId}-{source}-up"
															label="Move {meta.label} up"
															icon={ChevronUp}
															size="sm"
															shape="square"
															class="max-sm:size-11 pointer-coarse:size-11"
															disabled={index === 0}
															onclick={() => move(draft, source, -1)}
														/>
														<IconButton
															id="{listId}-{source}-down"
															label="Move {meta.label} down"
															icon={ChevronDown}
															size="sm"
															shape="square"
															class="max-sm:size-11 pointer-coarse:size-11"
															disabled={index === draft.source_order.length - 1}
															onclick={() => move(draft, source, 1)}
														/>
													</div>
													<ToggleRow
														bare
														label="Enable {meta.label}"
														bind:checked={draft[meta.enabled]}
													/>
												</div>
											</div>
											<p class="text-sm text-muted">{meta.blurb}</p>
										</div>

										<SecretField
											label={meta.keyLabel}
											mask={SECRET_MASK}
											placeholder={meta.placeholder}
											bind:value={draft[meta.key]}
											error={section.fieldError(meta.key, meta.keyLabel)}
										/>

										<div class="flex flex-wrap items-center gap-x-3 gap-y-1">
											<Button
												variant="outline"
												size="sm"
												class="max-sm:min-h-11 pointer-coarse:min-h-11"
												aria-label="Test {meta.label} key"
												loading={test.testing}
												locked={draft[meta.key] ? null : 'Add a key first.'}
												onclick={() => runTest(source, draft)}
											>
												Test
											</Button>
											<p
												role="status"
												class="flex min-w-0 flex-1 items-center gap-1.5 text-sm"
												class:text-success={verdict?.valid}
												class:text-error={verdict && !verdict.valid}
											>
												{#if verdict}
													{@const Icon = verdict.valid ? CircleCheck : CircleAlert}
													<Icon class="size-4 shrink-0" aria-hidden="true" />
													<span class="min-w-0">{verdict.message}</span>
												{/if}
											</p>
										</div>

										<a
											href={outsideLink(meta.signup)}
											target="_blank"
											rel="noopener noreferrer"
											class="inline-flex min-h-6 w-fit items-center gap-1 text-xs text-muted transition-colors hover:text-title max-sm:min-h-11 pointer-coarse:min-h-11"
										>
											<ExternalLink class="size-3" aria-hidden="true" />
											Get a free {meta.label} key
										</a>
									</div>
								</Card>
							</li>
						{/each}
					</ol>
					<p class="sr-only" role="status">{moved}</p>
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
			{/if}
			<SaveBar {...section.bar} />
		</div>
	{/snippet}
</QueryBoundary>
